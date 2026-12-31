//! Ratchet derivation: syntactic summary derivation, body analysis, and
//! code generation for the CL modeling library.
//!
//! This crate is deliberately **not** a proc-macro crate. It is pure
//! analysis over `syn` syntax trees: given a component struct, an impl
//! block, or a `#[cl_pure]` module/impl, it derives action summaries
//! (spec §4), checks the call restriction and purity rules (§2), and
//! emits the registration/guard code the runtime elaborator consumes.
//!
//! The split exists for a future compiler integration (see
//! `compiler/README.md` in the workspace): a `rustc_private` driver or
//! rustc fork would depend on this crate directly, replacing syntactic
//! derivation with typed derivation while reusing the summary model,
//! the checks, and the code generation. `ratchet-macros` is only the
//! thin proc-macro shell that feeds token streams in and out.

pub mod elab;

use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote, ToTokens};
use syn::parse::Parser as _;
use std::collections::HashMap;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    Attribute, Error, Expr, Generics, Ident, ImplItem, ItemImpl, Lit, Token, Type, Visibility,
    WhereClause,
};

thread_local! {
    /// Canonical-layout mode (frontend stub emission, batch
    /// 4c): caller argument tuples are encoded as
    /// `::ratchet::ClTupleN` instead of std tuples, matching
    /// the canonical typed layout of the emitted stub. Off
    /// for ordinary rustc model compilation.
    static CANONICAL_LAYOUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Enable/disable canonical-layout expansion (frontend stub
/// emission). Process-wide per thread; the frontend sets it
/// once before expanding a model.
pub fn set_canonical_layout(on: bool) {
    CANONICAL_LAYOUT.with(|c| c.set(on));
}

fn canonical_layout() -> bool {
    CANONICAL_LAYOUT.with(|c| c.get())
}

/// Caller argument type encoding: unit / single / tuple
/// (ClTupleN in canonical-layout mode).
fn caller_arg_ty(tys: &[Type]) -> TokenStream2 {
    match tys.len() {
        0 => quote!(()),
        1 => {
            let t = &tys[0];
            quote!(#t)
        }
        n if canonical_layout() && n <= 8 => {
            let name = format_ident!("ClTuple{n}");
            quote!(::ratchet::#name<#(#tys),*>)
        }
        _ => quote!((#(#tys),*)),
    }
}

// ============================ shared helpers ============================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VisKind {
    Bypass,
    Pipe,
}

impl VisKind {
    fn tokens(&self) -> TokenStream2 {
        match self {
            VisKind::Bypass => quote!(::ratchet::Vis::Bypass),
            VisKind::Pipe => quote!(::ratchet::Vis::Pipe),
        }
    }
}

fn parse_vis_value(expr: &Expr) -> syn::Result<VisKind> {
    if let Expr::Path(p) = expr {
        if let Some(ident) = p.path.get_ident() {
            return match ident.to_string().as_str() {
                "bypass" => Ok(VisKind::Bypass),
                "pipe" => Ok(VisKind::Pipe),
                _ => Err(Error::new_spanned(expr, "vis must be `bypass` or `pipe`")),
            };
        }
    }
    Err(Error::new_spanned(expr, "vis must be `bypass` or `pipe`"))
}

/// Parse `key = expr, flag, ...` attribute arguments.
fn parse_attr_args(
    attr: &Attribute,
) -> syn::Result<Vec<(Ident, Option<Expr>)>> {
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    attr.parse_args_with(|input: ParseStream| {
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            let value = if input.peek(Token![=]) {
                input.parse::<Token![=]>()?;
                // Parse an expression but stop at a top-level comma that
                // begins the next key. syn's Expr parser stops before a
                // comma it cannot consume; struct literals in guards are
                // not supported.
                let expr: Expr = input.parse()?;
                Some(expr)
            } else {
                None
            };
            out.push((key, value));
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(())
    })?;
    Ok(out)
}

/// Attributes allowed on checked items (§2): inert compiler
/// attributes only. An unknown attribute could be a proc-macro that
/// rewrites the item after Ratchet's expansion, replacing a checked
/// body with unchecked code; `cfg_attr` is excluded for the same
/// reason (it can inject such an attribute conditionally).
const ATTR_WHITELIST: &[&str] = &[
    "doc", "cfg", "allow", "derive", "inline", "cold", "must_use",
    "deprecated", "non_exhaustive", "repr",
];

fn check_attrs(attrs: &[Attribute]) -> syn::Result<()> {
    for attr in attrs {
        match attr_ident(attr).as_deref() {
            Some(name) if ATTR_WHITELIST.contains(&name) => {}
            other => {
                return Err(Error::new_spanned(
                    attr,
                    format!(
                        "purity (§2): attribute `#[{}]` on a checked item is not                          whitelisted; an attribute macro could rewrite the item                          after checking. Allowed: {}",
                        other.unwrap_or("?"),
                        ATTR_WHITELIST.join(", ")
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn attr_ident(attr: &Attribute) -> Option<String> {
    // Last segment, so #[ratchet::pending] and #[pending] both work.
    attr.path().segments.last().map(|seg| seg.ident.to_string())
}

// ============================ summary derivation ============================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ElemKind {
    Whole,
    Index(usize),
    Family,
}

impl ElemKind {
    fn tokens(&self) -> TokenStream2 {
        match self {
            ElemKind::Whole => quote!(::ratchet::Elem::Whole),
            ElemKind::Index(i) => quote!(::ratchet::Elem::Index(#i)),
            ElemKind::Family => quote!(::ratchet::Elem::Family),
        }
    }
}

#[derive(Default)]
struct Derived {
    valid_tests: Vec<(String, ElemKind)>,
    peeks: Vec<(String, ElemKind)>,
    consumed_tests: Vec<(String, ElemKind)>,
    // Batch occupancy reads (§1 ruling A): control reads.
    control_tests: Vec<(String, ElemKind)>,
    // One entry per push() site (not deduplicated).
    batch_pushes: Vec<(String, ElemKind)>,
    // Derived-rdy batch checks from finalize: (field, elem,
    // pushes before the first dominating drain, max pushes in any
    // later drain-separated segment).
    batch_checks: Vec<(String, ElemKind, usize, usize)>,
    set_writes: Vec<(String, ElemKind)>,
    consume_writes: Vec<(String, ElemKind)>,
    payload_writes: Vec<(String, ElemKind)>,
    takes: Vec<(String, ElemKind)>,
    gets: Vec<(String, ElemKind)>,
    field_reads: Vec<String>,
    // Tier 2 ghost updates: ghost!(self.<field> = ..) targets.
    // Not summary touches; recorded for the class assertion.
    ghost_updates: Vec<String>,
    // Stateful probe updates: probe!(self.<field> += ..) targets.
    // Not summary touches (sink, like ghost); recorded for the
    // class assertion.
    probe_updates: Vec<String>,
    // Fields read inside a probe!(..) RHS (other than the
    // update target itself, whose current value the RHS may
    // spell): recorded for the class assertion that the RHS
    // reads no probe/ghost/caller/handle field. The reads
    // themselves charge no summary touch (sink).
    probe_rhs_reads: Vec<String>,
    // `self.cfg_<field>()` const reads (§1 Const<T>): non-touching.
    const_reads: Vec<String>,
    field_writes: Vec<String>,
    helper_mut: Vec<String>,
    helper_ref: Vec<String>,
    calls: Vec<(String, ElemKind, &'static str)>, // field, elem, form
    // Checked-helper calls naming a field (§2 single-field form):
    // (field, elem, summary-descriptor path). Generated summary code
    // invokes the descriptor to charge the helper's derived ops.
    helper_calls: Vec<(String, ElemKind, TokenStream2)>,
    // Summary-descriptor paths of every checked-helper call in the
    // body, value-returning included. Generated code references each
    // descriptor as a function pointer, so a call into an unannotated
    // `mod pure` fails to compile for every form, not only `&mut`.
    descriptor_refs: Vec<TokenStream2>,
    consume_before_set: Vec<(String, ElemKind)>,
    // (field, elem, op, top_level, order) for dominance approximation
    op_seq: Vec<(String, ElemKind, &'static str, bool, usize)>,
    order: usize,
}

impl Derived {
    fn push_unique<T: PartialEq>(v: &mut Vec<T>, x: T) {
        if !v.contains(&x) {
            v.push(x);
        }
    }

    fn summary_tokens(&self) -> TokenStream2 {
        self.to_public().summary_tokens()
    }

    fn to_public(&self) -> DerivedSummary {
        let slot = |v: &[(String, ElemKind)]| -> Vec<SummarySlotRef> {
            v.iter()
                .map(|(f, e)| SummarySlotRef { field: f.clone(), elem: (*e).into() })
                .collect()
        };
        DerivedSummary {
            valid_tests: slot(&self.valid_tests),
            peeks: slot(&self.peeks),
            consumed_tests: slot(&self.consumed_tests),
            control_tests: slot(&self.control_tests),
            batch_pushes: slot(&self.batch_pushes),
            batch_checks: self
                .batch_checks
                .iter()
                .map(|(f, e, i, m)| SummaryBatchCheck {
                    field: f.clone(),
                    elem: (*e).into(),
                    initial: *i,
                    segment_max: *m,
                })
                .collect(),
            set_writes: slot(&self.set_writes),
            consume_writes: slot(&self.consume_writes),
            payload_writes: slot(&self.payload_writes),
            takes: slot(&self.takes),
            gets: slot(&self.gets),
            field_reads: self.field_reads.clone(),
            const_reads: self.const_reads.clone(),
            field_writes: self.field_writes.clone(),
            helper_mut: self.helper_mut.clone(),
            helper_ref: self.helper_ref.clone(),
            helper_mut_fields: Vec::new(),
            helper_writes: Vec::new(),
            helper_calls: self
                .helper_calls
                .iter()
                .map(|(f, e, d)| SummaryHelperCall {
                    field: f.clone(),
                    elem: (*e).into(),
                    descriptor: d.to_string(),
                })
                .collect(),
            calls: self
                .calls
                .iter()
                .map(|(f, e, form)| SummaryCallSite {
                    caller_field: f.clone(),
                    elem: (*e).into(),
                    form: form.to_string(),
                })
                .collect(),
            consume_before_set: slot(&self.consume_before_set),
            ghost_updates: self.ghost_updates.clone(),
            probe_updates: self.probe_updates.clone(),
        }
    }

    /// Statements referencing every checked-helper descriptor the
    /// body called, as function pointers. Prepended to the emitted
    /// method/guard body so an unannotated `mod pure` fails to
    /// compile for value-returning helpers too (§2).
    fn descriptor_ref_stmts(&self) -> Vec<TokenStream2> {
        self.descriptor_refs
            .iter()
            .map(|desc| {
                quote!(let _ = #desc
                    as fn(&mut ::ratchet::Summary, &str, ::ratchet::Elem);)
            })
            .collect()
    }

    fn has_slot_ops(&self) -> bool {
        !self.valid_tests.is_empty()
            || !self.peeks.is_empty()
            || !self.consumed_tests.is_empty()
            || !self.control_tests.is_empty()
            || !self.batch_pushes.is_empty()
            || !self.set_writes.is_empty()
            || !self.consume_writes.is_empty()
            || !self.payload_writes.is_empty()
            || !self.takes.is_empty()
            || !self.calls.is_empty()
            || !self.helper_calls.is_empty()
    }
}

/// Structured derived summary (§4), the public form of the
/// macro-internal `Derived`: what registration code builds a
/// `::ratchet::Summary` from, exposed so the frontend can own
/// summary derivation + derived-`rdy` compilation and, later,
/// Sim elaborate/schedule/tick emission without rustc
/// (docs/FRONTEND_RUNTIME_EMIT.md batch 5b/5c). Helper calls
/// stay unresolved here (descriptor path as written); the
/// consumer resolves them through `derive_pure_fn_ops`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SummaryElem {
    Whole,
    Index(usize),
    Family,
}

impl From<ElemKind> for SummaryElem {
    fn from(e: ElemKind) -> Self {
        match e {
            ElemKind::Whole => SummaryElem::Whole,
            ElemKind::Index(i) => SummaryElem::Index(i),
            ElemKind::Family => SummaryElem::Family,
        }
    }
}

impl SummaryElem {
    fn tokens(&self) -> TokenStream2 {
        match self {
            SummaryElem::Whole => quote!(::ratchet::Elem::Whole),
            SummaryElem::Index(i) => quote!(::ratchet::Elem::Index(#i)),
            SummaryElem::Family => quote!(::ratchet::Elem::Family),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SummarySlotRef {
    pub field: String,
    pub elem: SummaryElem,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SummaryBatchCheck {
    pub field: String,
    pub elem: SummaryElem,
    /// Pushes before the first dominating drain (room needed).
    pub initial: usize,
    /// Max pushes in any later drain-separated segment
    /// (capacity needed).
    pub segment_max: usize,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SummaryHelperCall {
    pub field: String,
    pub elem: SummaryElem,
    /// Summary-descriptor path tokens, e.g.
    /// `pure :: __cl_summary_fl_commit_step`.
    pub descriptor: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SummaryCallSite {
    pub caller_field: String,
    pub elem: SummaryElem,
    /// `Call` / `TryCall` / `Rdy` / `RespValid` / `Resp`.
    pub form: String,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct DerivedSummary {
    pub valid_tests: Vec<SummarySlotRef>,
    pub peeks: Vec<SummarySlotRef>,
    pub consumed_tests: Vec<SummarySlotRef>,
    pub control_tests: Vec<SummarySlotRef>,
    pub batch_pushes: Vec<SummarySlotRef>,
    pub batch_checks: Vec<SummaryBatchCheck>,
    pub set_writes: Vec<SummarySlotRef>,
    pub consume_writes: Vec<SummarySlotRef>,
    pub payload_writes: Vec<SummarySlotRef>,
    pub takes: Vec<SummarySlotRef>,
    pub gets: Vec<SummarySlotRef>,
    pub field_reads: Vec<String>,
    pub const_reads: Vec<String>,
    pub field_writes: Vec<String>,
    pub helper_mut: Vec<String>,
    pub helper_ref: Vec<String>,
    /// Fields named by a checked-helper call, charged at
    /// registration (empty in a freshly derived summary,
    /// where `helper_calls` is unresolved instead).
    pub helper_mut_fields: Vec<SummarySlotRef>,
    /// Whole-value writes through a helper's `&mut`
    /// parameter, charged at registration.
    pub helper_writes: Vec<SummarySlotRef>,
    pub helper_calls: Vec<SummaryHelperCall>,
    pub calls: Vec<SummaryCallSite>,
    pub consume_before_set: Vec<SummarySlotRef>,
    pub ghost_updates: Vec<String>,
    /// Stateful probe update targets (`probe!(self.<field>
    /// += ..)`): sink writes, no schedule touch; carried for
    /// the frontend/differential like `ghost_updates`.
    pub probe_updates: Vec<String>,
}

impl DerivedSummary {
    /// The registration token block building a
    /// `::ratchet::Summary` from this summary — byte-identical
    /// to what `expand_impl` emits, so a differential can
    /// compare frontend summaries against derive output.
    pub fn summary_tokens(&self) -> TokenStream2 {
        let mut parts: Vec<TokenStream2> = Vec::new();
        let slot_vec = |name: &str, v: &[SummarySlotRef]| -> Vec<TokenStream2> {
            let field = format_ident!("{}", name);
            v.iter()
                .map(|r| {
                    let f = &r.field;
                    let elem = r.elem.tokens();
                    quote!(s.#field.push(::ratchet::SlotRef::new(#f, #elem));)
                })
                .collect()
        };
        parts.extend(slot_vec("valid_tests", &self.valid_tests));
        parts.extend(slot_vec("peeks", &self.peeks));
        parts.extend(slot_vec("consumed_tests", &self.consumed_tests));
        parts.extend(slot_vec("control_tests", &self.control_tests));
        parts.extend(slot_vec("batch_pushes", &self.batch_pushes));
        parts.extend(slot_vec("set_writes", &self.set_writes));
        parts.extend(slot_vec("consume_writes", &self.consume_writes));
        parts.extend(slot_vec("payload_writes", &self.payload_writes));
        parts.extend(slot_vec("takes", &self.takes));
        parts.extend(slot_vec("gets", &self.gets));
        parts.extend(slot_vec("consume_before_set", &self.consume_before_set));
        parts.extend(slot_vec("helper_mut_fields", &self.helper_mut_fields));
        parts.extend(slot_vec("helper_writes", &self.helper_writes));
        for (name, v) in [
            ("const_reads", &self.const_reads),
            ("field_reads", &self.field_reads),
            ("field_writes", &self.field_writes),
            ("helper_mut", &self.helper_mut),
            ("helper_ref", &self.helper_ref),
        ] {
            let field = format_ident!("{}", name);
            for f in v {
                parts.push(quote!(s.#field.push(#f.to_string());));
            }
        }
        for hc in &self.helper_calls {
            let f = &hc.field;
            let elem = hc.elem.tokens();
            let desc: TokenStream2 = hc
                .descriptor
                .parse()
                .unwrap_or_else(|_| quote!(::ratchet::__cl_missing_descriptor));
            parts.push(quote!(#desc(&mut s, #f, #elem);));
        }
        for c in &self.calls {
            let f = &c.caller_field;
            let elem = c.elem.tokens();
            let form_ident = format_ident!("{}", c.form);
            parts.push(quote!(
                s.calls.push(::ratchet::CallSite {
                    caller_field: #f.to_string(),
                    elem: #elem,
                    form: ::ratchet::CallForm::#form_ident,
                });
            ));
        }
        quote!({
            let mut s = ::ratchet::Summary::new();
            #(#parts)*
            s
        })
    }
}

impl DerivedSummary {
    /// Charge a checked helper's derived ops to this summary
    /// for the field named at the call site — the structured
    /// form of registration-time `Summary::charge_helper`
    /// (ops are `HelperOp` variant names; `push_count` is
    /// the number of `push()` sites, charged as that many
    /// `Push` ops). After charging every `helper_calls`
    /// entry and clearing the list, the summary is the
    /// charged summary elaboration consumes.
    pub fn charge_helper(
        &mut self,
        field: &str,
        elem: SummaryElem,
        ops: &[String],
        push_count: usize,
    ) {
        let r = SummarySlotRef {
            field: field.to_string(),
            elem,
        };
        if !self.helper_mut_fields.contains(&r) {
            self.helper_mut_fields.push(r.clone());
        }
        let mut all: Vec<&str> = ops.iter().map(|o| o.as_str()).collect();
        for _ in 0..push_count {
            all.push("Push");
        }
        for op in all {
            match op {
                "ValidTest" => self.valid_tests.push(r.clone()),
                "Peek" => self.peeks.push(r.clone()),
                "ConsumedTest" => self.consumed_tests.push(r.clone()),
                "Set" => self.set_writes.push(r.clone()),
                "Consume" => self.consume_writes.push(r.clone()),
                "PayloadWrite" => self.payload_writes.push(r.clone()),
                "Take" => self.takes.push(r.clone()),
                "Get" => self.gets.push(r.clone()),
                "Read" => self.field_reads.push(field.to_string()),
                "Write" => self.helper_writes.push(r.clone()),
                "ConsumeBeforeSet" => self.consume_before_set.push(r.clone()),
                "Push" => {
                    if !self.set_writes.contains(&r) {
                        self.set_writes.push(r.clone());
                    }
                    self.batch_pushes.push(r.clone());
                }
                "Drain" => {
                    if !self.consume_writes.contains(&r) {
                        self.consume_writes.push(r.clone());
                    }
                }
                "ControlTest" => {
                    if !self.control_tests.contains(&r) {
                        self.control_tests.push(r.clone());
                    }
                }
                "All" => self.helper_mut.push(field.to_string()),
                _ => {}
            }
        }
    }
}

/// One method's derived registration data: body summary,
/// guard expression + guard summary, visibility, family and
/// latency contract. Latency summaries carry the synthetic
/// `__latency_<name>` state-field write/read exactly as
/// registration builds them.
#[derive(Clone)]
pub struct ActionSummary {
    pub name: String,
    /// `callee` / `once` / `commit` / `latency` / `pure`.
    pub kind: String,
    pub guard: Option<Expr>,
    pub summary: DerivedSummary,
    pub guard_summary: DerivedSummary,
    /// `bypass` / `pipe` when declared (latency: `pipe`).
    pub vis: Option<String>,
    pub family: bool,
    pub latency: Option<(u32, String)>,
}

fn method_kind_of(kind: &str) -> MethodKind {
    match kind {
        "callee" => MethodKind::Callee,
        "once" => MethodKind::Once,
        "commit" => MethodKind::Commit,
        "latency" => MethodKind::Latency,
        _ => MethodKind::Pure,
    }
}

/// Derive one action's (summary, guard_summary) from its body
/// and guard expression. `method_kinds` names every method in
/// the impl with its kind string, for `self.<pure>()` and
/// call-restriction resolution. This is the same Deriver
/// `expand_impl` runs; errors are the derive errors.
pub fn derive_action_summary(
    name: &str,
    kind: &str,
    guard: Option<&Expr>,
    family_param: Option<&str>,
    body: &syn::Block,
    method_kinds: &[(String, String)],
) -> syn::Result<(DerivedSummary, DerivedSummary)> {
    let kinds: HashMap<String, MethodKind> = method_kinds
        .iter()
        .map(|(n, k)| (n.clone(), method_kind_of(k)))
        .collect();
    let mut guard_derived: Option<Derived> = None;
    if let Some(guard_expr) = guard {
        let mut deriver = Deriver {
            d: Derived::default(),
            family_param: family_param.map(|s| s.to_string()),
            method_kinds: kinds.clone(),
            errors: Vec::new(),
        };
        deriver.walk_expr(guard_expr, false);
        if let Some(e) = deriver.errors.into_iter().next() {
            return Err(e);
        }
        guard_derived = Some(deriver.d);
    }
    let mut deriver = Deriver {
        d: Derived::default(),
        family_param: family_param.map(|s| s.to_string()),
        method_kinds: kinds,
        errors: Vec::new(),
    };
    deriver.walk_block(body, true);
    deriver.finalize(guard_derived.as_ref());
    if let Some(e) = deriver.errors.into_iter().next() {
        return Err(e);
    }
    let mut summary = deriver.d.to_public();
    let mut guard_summary = guard_derived
        .as_ref()
        .map(|g| g.to_public())
        .unwrap_or_default();
    if kind == "latency" {
        let state = format!("__latency_{name}");
        summary.field_writes.push(state.clone());
        guard_summary.field_reads.push(state);
    }
    Ok((summary, guard_summary))
}

/// Derive every method's `ActionSummary` from a `#[cl_impl]`
/// block, in declaration order.
pub fn derive_impl_summaries(item_impl: &ItemImpl) -> syn::Result<Vec<ActionSummary>> {
    let mut method_kinds: Vec<(String, String)> = Vec::new();
    for item in &item_impl.items {
        if let ImplItem::Fn(m) = item {
            let mut kind = "pure";
            for attr in &m.attrs {
                match attr_ident(attr).as_deref() {
                    Some("callee") => kind = "callee",
                    Some("once") => kind = "once",
                    Some("commit") => kind = "commit",
                    Some("latency") => kind = "latency",
                    _ => {}
                }
            }
            method_kinds.push((m.sig.ident.to_string(), kind.to_string()));
        }
    }
    let mut out = Vec::new();
    for item in &item_impl.items {
        let ImplItem::Fn(m) = item else { continue };
        let name = m.sig.ident.to_string();
        let kind = method_kinds
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, k)| k.clone())
            .unwrap_or_else(|| "pure".to_string());
        let mut guard: Option<Expr> = None;
        let mut vis: Option<String> = None;
        let mut family = false;
        let mut latency: Option<(u32, String)> = None;
        for attr in &m.attrs {
            match attr_ident(attr).as_deref() {
                Some("callee") => {
                    for (key, value) in parse_attr_args(attr)? {
                        match key.to_string().as_str() {
                            "rdy" => {
                                guard = Some(value.ok_or_else(|| {
                                    Error::new_spanned(&key, "rdy requires an expression")
                                })?);
                            }
                            "vis" => {
                                let v = value.ok_or_else(|| {
                                    Error::new_spanned(&key, "vis requires a value")
                                })?;
                                vis = Some(match parse_vis_value(&v)? {
                                    VisKind::Bypass => "bypass".to_string(),
                                    VisKind::Pipe => "pipe".to_string(),
                                });
                            }
                            "family" => family = true,
                            other => {
                                return Err(Error::new_spanned(
                                    &key,
                                    format!(
                                        "unknown #[callee] argument `{other}` (expected rdy = expr, vis = bypass|pipe, family)"
                                    ),
                                ));
                            }
                        }
                    }
                }
                Some("latency") => latency = Some(parse_latency_attr(attr)?),
                _ => {}
            }
        }
        if kind == "latency" && vis.is_none() {
            vis = Some("pipe".to_string());
        }
        let family_param: Option<String> = if family {
            match m.sig.inputs.iter().nth(1) {
                Some(syn::FnArg::Typed(t)) => match &*t.pat {
                    syn::Pat::Ident(p) => Some(p.ident.to_string()),
                    _ => None,
                },
                _ => None,
            }
        } else {
            None
        };
        let (summary, guard_summary) = derive_action_summary(
            &name,
            &kind,
            guard.as_ref(),
            family_param.as_deref(),
            &m.block,
            &method_kinds,
        )?;
        out.push(ActionSummary {
            name,
            kind,
            guard,
            summary,
            guard_summary,
            vis,
            family,
            latency,
        });
    }
    Ok(out)
}

/// What a checked `#[cl_pure]` helper does through its tracked
/// parameter: `HelperOp` names (as `::ratchet::HelperOp`
/// variants), push-site count, and nested descriptor paths —
/// the structured form of the emitted `__cl_summary_<name>`
/// descriptor, for resolving `SummaryHelperCall`s.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PureHelperOps {
    pub name: String,
    pub ops: Vec<String>,
    pub push_count: usize,
    pub nested: Vec<String>,
}

pub fn derive_pure_fn_ops(
    f: &syn::ItemFn,
    siblings: &[String],
    impl_types: &[String],
    impl_methods: &[String],
) -> syn::Result<PureHelperOps> {
    let ctx = PureCtx {
        siblings: siblings.to_vec(),
        impl_types: impl_types.to_vec(),
        impl_methods: impl_methods.to_vec(),
    };
    let info = check_pure_fn(f, &ctx)?;
    Ok(PureHelperOps {
        name: f.sig.ident.to_string(),
        ops: info
            .ops
            .iter()
            .filter(|op| **op != "TryConsume" && **op != "Push")
            .map(|op| op.to_string())
            .collect(),
        push_count: info.push_count,
        nested: info.nested.iter().map(|t| t.to_string()).collect(),
    })
}

/// Structured component registration metadata (batch 5b/5c):
/// everything `expand_component` registers with the
/// `Registrar` — field table (class/vis/shape/pairing/batch/
/// probe layer+target), caller fields, probes, reset /
/// auto-commit / clear hook operations, synth class and
/// declared interfaces — as data, so the frontend can own
/// Sim registration/elaborate/tick emission without rustc
/// (docs/FRONTEND_RUNTIME_EMIT.md). Derived through the same
/// decision helpers the expansion renders from (next pairing,
/// probe-target validation, shape/batch/caller-kind
/// classification); the registration differential compares it
/// against the expansion tokens. This is metadata
/// derivation, not validation: `expand_component` remains the
/// validator for the full component rules.
#[derive(Clone)]
pub struct FieldRegistration {
    pub name: String,
    /// `state` / `pending` / `next` / `caller` / `plain` /
    /// `probe` / `ghost`.
    pub class: String,
    /// Declared field visibility (`bypass` / `pipe`).
    pub vis: Option<String>,
    /// `single` / `array` / `vec` (length is a
    /// registration-time value for array/vec).
    pub shape: String,
    /// For a paired `#[next]` field `x_next`, the state
    /// field `x`.
    pub paired_state: Option<String>,
    /// `#[pending]` field holding `PendingBatch` storage.
    pub batch: bool,
    pub probe_layer: Option<String>,
    /// rw-probe storage target as written (`pc`, `regs[3]`).
    pub probe_target: Option<String>,
    /// `#[state(default = ..)]` / `#[ghost(default = ..)]`
    /// expression (the reset value).
    pub default: Option<Expr>,
    pub uninit: bool,
    pub const_cfg: bool,
    /// Field type tokens as written.
    pub ty: String,
    /// For `#[caller]` fields: `caller` / `latency` /
    /// `contract`.
    pub caller_kind: Option<String>,
    /// Contributes waveform-trace metadata at registration
    /// (caller/probe/ghost and plain CompHandle fields do
    /// not).
    pub trace: bool,
    /// Wiring type names spelled in the field type
    /// (`CompHandle` / `MethodRef` / `Caller` / ...).
    pub handle_types: Vec<String>,
}

#[derive(Clone)]
pub struct ProbeRegistration {
    pub name: String,
    pub layer: String,
    pub rw: bool,
    /// Read-probe computed expression.
    pub expr: Option<Expr>,
    /// rw-probe target display (`pc`, `regs[3]`), field,
    /// literal index and target kind (`state` / `poison` /
    /// `pending` / `next`).
    pub target: Option<String>,
    pub target_field: Option<String>,
    pub target_index: Option<usize>,
    pub target_kind: Option<String>,
    /// Force-apply point: end of ONCE for `#[next]`
    /// targets, after COMMIT before ONCE otherwise.
    pub apply_at_end: bool,
    /// `Probe<T>` / `ProbeState<T>` inner type tokens.
    pub inner_ty: String,
    /// Stateful accumulator probe (`#[probe(state, ..)]`):
    /// no expr/target; `default` is the init/reset value.
    pub state: bool,
    pub default: Option<Expr>,
}

/// One reset / auto-commit / clear hook operation, in
/// registration (field declaration) order.
#[derive(Clone)]
pub struct HookOp {
    /// `reset_default` / `reset_uninit_clear` /
    /// `invalidate` / `ghost_default` / `probe_state_default`
    /// (reset hook);
    /// `auto_commit` (auto-commit hook, `paired` = state
    /// field); `clear_consumed` / `clear_next` (clear hook).
    pub op: String,
    pub field: String,
    pub shape: String,
    pub paired: Option<String>,
    pub default: Option<Expr>,
}

#[derive(Clone)]
pub struct ComponentRegistration {
    pub name: String,
    /// `none` / `synth` / `blackbox`.
    pub synth: String,
    /// `#[cl_component(implements = ..)]` interface type
    /// tokens, in declaration order.
    pub implements: Vec<String>,
    pub fields: Vec<FieldRegistration>,
    /// `#[caller]` field names in registration order (one
    /// registrar entry per element for array/vec shapes).
    pub caller_fields: Vec<String>,
    pub probes: Vec<ProbeRegistration>,
    pub reset: Vec<HookOp>,
    pub auto_commit: Vec<HookOp>,
    pub clear: Vec<HookOp>,
    /// Plain (construct-parameter) field names in order.
    pub plain_fields: Vec<String>,
}

/// One interface contract as data: the structured form of
/// the `ContractInfo::new(..)` entries `#[cl_interface]`
/// registers. `bound` is (key, value-tokens) in declaration
/// order (`vis` value is `bypass` / `pipe`); omitted parts
/// are unbounded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractRegistration {
    pub interface: String,
    pub method: String,
    pub bound: Vec<(String, String)>,
}

fn field_class_name(class: FieldClassKind) -> &'static str {
    match class {
        FieldClassKind::State => "state",
        FieldClassKind::Pending => "pending",
        FieldClassKind::Next => "next",
        FieldClassKind::Caller => "caller",
        FieldClassKind::Plain => "plain",
        FieldClassKind::Probe => "probe",
        FieldClassKind::Ghost => "ghost",
    }
}

fn shape_name(shape: ShapeKind) -> &'static str {
    match shape {
        ShapeKind::Single => "single",
        ShapeKind::Array => "array",
        ShapeKind::Vec => "vec",
    }
}

/// Caller-field kind from the spelled type: `latency` /
/// `contract` wrappers carry their inner caller one level
/// deeper than a plain signature `Caller`.
fn caller_kind_of(ty: &Type, shape: ShapeKind) -> &'static str {
    let toks = ty.to_token_stream().to_string();
    if type_head_name(ty) == "LatencyCaller"
        || (shape != ShapeKind::Single && toks.contains("LatencyCaller"))
    {
        "latency"
    } else if type_head_name(ty) == "ContractCaller"
        || (shape != ShapeKind::Single && toks.contains("ContractCaller"))
    {
        "contract"
    } else {
        "caller"
    }
}

/// Next pairing (§1): `x_next` pairs with state field `x`
/// by name AND shape; a mismatched pair is an error, never
/// a silent non-pairing. Shared by the expansion and the
/// structured registration derivation.
fn next_pairs(comp: &CompStruct) -> syn::Result<HashMap<String, String>> {
    let mut next_pair: HashMap<String, String> = HashMap::new();
    for f in &comp.fields {
        if f.class != FieldClassKind::Next {
            continue;
        }
        let fname = f.name.to_string();
        let Some(base) = fname.strip_suffix("_next").map(|b| b.to_string()) else {
            continue;
        };
        let Some(g) = comp.fields.iter().find(|g| g.name == base.as_str()) else {
            continue; // standalone next field
        };
        let shapes_match = g.class == FieldClassKind::State
            && match (next_inner(&f.ty), &f.ty, &g.ty) {
                (Some(inner), _, gty) => type_key(&inner) == type_key(gty),
                (None, Type::Array(fa), Type::Array(ga)) => {
                    fa.len.to_token_stream().to_string()
                        == ga.len.to_token_stream().to_string()
                        && next_inner(&fa.elem)
                            .map(|inner| type_key(&inner) == type_key(&ga.elem))
                            .unwrap_or(false)
                }
                _ => false,
            };
        if !shapes_match {
            let fty = f.ty.to_token_stream().to_string();
            let gty = g.ty.to_token_stream().to_string();
            return Err(Error::new_spanned(
                &f.name,
                format!(
                    "#[next] field `{fname}: {fty}` does not pair with field `{base}: {gty}`: \
                     pairing is by name and shape (Next<T> with #[state] T, including \
                     Next<[T; N]> with [T; N]) and a mismatched pair is an error, never a \
                     silent non-pairing (§1). Fix the shape, or rename `{fname}` so it \
                     is a standalone next field"
                ),
            ));
        }
        next_pair.insert(fname, base);
    }
    Ok(next_pair)
}

/// rw probe targets (Q7), validated once: probe field name
/// -> resolved storage target. Two rw probes forcing one
/// target in a component is a named error. Shared by the
/// expansion and the structured registration derivation.
fn probe_targets_of(
    comp: &CompStruct,
) -> syn::Result<HashMap<String, ProbeTarget>> {
    let mut probe_targets: HashMap<String, ProbeTarget> = HashMap::new();
    for f in &comp.fields {
        if let Some(pa) = &f.probe {
            if pa.rw {
                let t = probe_target_of(comp, f, pa.target.as_ref().expect("rw target"))?;
                if let Some(other) = probe_targets
                    .iter()
                    .find(|(_, o)| o.display == t.display)
                    .map(|(k, _)| k.clone())
                {
                    return Err(Error::new_spanned(
                        &f.name,
                        format!(
                            "rw probes `{other}` and `{}` both target `self.{}`: one storage field, one force owner (probe force/release, spec probe Q7)",
                            f.name, t.display
                        ),
                    ));
                }
                probe_targets.insert(f.name.to_string(), t);
            }
        }
    }
    Ok(probe_targets)
}

fn registration_of(comp: &CompStruct) -> syn::Result<ComponentRegistration> {
    let next_pair = next_pairs(comp)?;
    let probe_targets = probe_targets_of(comp)?;
    let mut fields = Vec::new();
    let mut caller_fields = Vec::new();
    let mut probes = Vec::new();
    let mut reset = Vec::new();
    let mut auto_commit = Vec::new();
    let mut clear = Vec::new();
    let mut plain_fields = Vec::new();
    for f in &comp.fields {
        let fname = f.name.to_string();
        let shape = shape_of(&f.ty);
        let paired_state = if f.class == FieldClassKind::Next {
            next_pair.get(&fname).cloned()
        } else {
            None
        };
        let caller_kind = if f.class == FieldClassKind::Caller {
            caller_fields.push(fname.clone());
            Some(caller_kind_of(&f.ty, shape).to_string())
        } else {
            None
        };
        if f.class == FieldClassKind::Plain {
            plain_fields.push(fname.clone());
        }
        let trace = !matches!(
            f.class,
            FieldClassKind::Caller | FieldClassKind::Probe | FieldClassKind::Ghost
        ) && !(f.class == FieldClassKind::Plain && type_contains(&f.ty, "CompHandle"));
        fields.push(FieldRegistration {
            name: fname.clone(),
            class: field_class_name(f.class).to_string(),
            vis: f.field_vis.map(|v| match v {
                VisKind::Bypass => "bypass".to_string(),
                VisKind::Pipe => "pipe".to_string(),
            }),
            shape: shape_name(shape).to_string(),
            paired_state: paired_state.clone(),
            batch: f.class == FieldClassKind::Pending && is_batch_type(&f.ty),
            probe_layer: f.probe.as_ref().map(|pa| pa.layer.clone()),
            probe_target: probe_targets.get(&fname).map(|t| t.display.clone()),
            default: f.default.clone(),
            uninit: f.uninit,
            const_cfg: f.const_cfg,
            ty: f.ty.to_token_stream().to_string(),
            caller_kind,
            trace,
            handle_types: handle_types_in(&f.ty.to_token_stream()),
        });
        if let Some(pa) = &f.probe {
            let target = probe_targets.get(&fname);
            probes.push(ProbeRegistration {
                name: fname.clone(),
                layer: pa.layer.clone(),
                rw: pa.rw,
                expr: pa.expr.clone(),
                target: target.map(|t| t.display.clone()),
                target_field: target.map(|t| t.field.to_string()),
                target_index: target.and_then(|t| t.index),
                target_kind: target.map(|t| match t.kind {
                    ProbeTargetKind::State => "state".to_string(),
                    ProbeTargetKind::Poison => "poison".to_string(),
                    ProbeTargetKind::Pending => "pending".to_string(),
                    ProbeTargetKind::Next => "next".to_string(),
                }),
                apply_at_end: target
                    .map(|t| t.kind == ProbeTargetKind::Next)
                    .unwrap_or(false),
                inner_ty: inner_of(&f.ty, if pa.state { "ProbeState" } else { "Probe" })
                    .map(|t| t.to_token_stream().to_string())
                    .unwrap_or_default(),
                state: pa.state,
                default: pa.default.clone(),
            });
        }
        let hook = |op: &str, paired: Option<String>, default: Option<Expr>| HookOp {
            op: op.to_string(),
            field: fname.clone(),
            shape: shape_name(shape).to_string(),
            paired,
            default,
        };
        match f.class {
            FieldClassKind::State => {
                if f.uninit {
                    reset.push(hook("reset_uninit_clear", None, None));
                } else {
                    reset.push(hook("reset_default", None, f.default.clone()));
                }
            }
            FieldClassKind::Pending => {
                reset.push(hook("invalidate", None, None));
                clear.push(hook("clear_consumed", None, None));
            }
            FieldClassKind::Next => {
                reset.push(hook("invalidate", None, None));
                clear.push(hook("clear_next", None, None));
                if let Some(base) = &paired_state {
                    auto_commit.push(hook("auto_commit", Some(base.clone()), None));
                }
            }
            FieldClassKind::Ghost => {
                reset.push(hook("ghost_default", None, f.default.clone()));
            }
            FieldClassKind::Probe => {
                if let Some(pa) = &f.probe {
                    if pa.state {
                        reset.push(hook(
                            "probe_state_default",
                            None,
                            pa.default.clone(),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(ComponentRegistration {
        name: comp.name.to_string(),
        synth: match comp.synth {
            SynthKind::None => "none".to_string(),
            SynthKind::Synth => "synth".to_string(),
            SynthKind::Blackbox => "blackbox".to_string(),
        },
        implements: comp
            .implements
            .iter()
            .map(|t| t.to_token_stream().to_string())
            .collect(),
        fields,
        caller_fields,
        probes,
        reset,
        auto_commit,
        clear,
        plain_fields,
    })
}

/// Derive one component's structured registration metadata
/// from its `#[cl_component(..)]` attribute tokens and
/// struct item tokens — the same inputs
/// `expand_component_item` expands.
pub fn derive_component_registration(
    attr: TokenStream2,
    item: TokenStream2,
) -> syn::Result<ComponentRegistration> {
    let mut comp: CompStruct = syn::parse2(item)?;
    let (synth, implements) = parse_component_attr(attr)?;
    match synth {
        Some("synth") => comp.synth = SynthKind::Synth,
        Some(_) => comp.synth = SynthKind::Blackbox,
        None => {}
    }
    comp.implements = implements;
    registration_of(&comp)
}

/// Derive an interface trait's contracts as data — the
/// structured form of its `__cl_contracts()` entries.
pub fn derive_interface_contracts(
    tr: &syn::ItemTrait,
) -> syn::Result<Vec<ContractRegistration>> {
    let name_str = tr.ident.to_string();
    let mut out = Vec::new();
    for item in &tr.items {
        let syn::TraitItem::Fn(m) = item else {
            continue;
        };
        let bound_attr = m
            .attrs
            .iter()
            .find(|a| attr_ident(a).as_deref() == Some("callee"));
        out.push(ContractRegistration {
            interface: name_str.clone(),
            method: m.sig.ident.to_string(),
            bound: interface_bound_fields(bound_attr)?,
        });
    }
    Ok(out)
}

/// How an action body touches a `self` field, for the §3
/// interface-only check. The impl macro cannot see field classes
/// (they live in `#[cl_component]`), so `#[cl_component]` emits a
/// per-field class constant and `#[cl_impl]` emits a const assertion
/// per touch form; rustc evaluates it at compile time (generic
/// components: when the method/registration is instantiated, with
/// the driver and elaboration as backstops).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TouchKind {
    /// Any non-interface touch: read, write, slot op, helper
    /// reference, deep path root. Legal only on own fields — never
    /// on a handle-containing field, never on a `#[caller]` field.
    Touch,
    /// Occupancy/shape read (`len`/`is_empty`/`is_full`/`capacity`):
    /// legal on a `#[caller]` array (elaboration-time shape), never
    /// on a handle container.
    Control,
    /// `call`/`try_call`/`rdy`: legal only through `#[caller]`.
    Call,
    /// `self.cfg_<field>()` const read (§1 `Const<T>`): legal only
    /// on a plain (config) own field — never state/pending/next
    /// (simulation-time data), never a handle/caller field.
    Const,
    /// Tier 2 `ghost!(self.<field> = ..)`: legal only on a
    /// #[ghost] field; every other touch kind on a ghost
    /// field is a compile error (ghost is formal-only).
    Ghost,
    /// Stateful probe update `probe!(self.<field> += ..)`:
    /// legal only on a `#[probe(state, ..)]` field (class
    /// code 8); every other touch kind on such a field is a
    /// compile error (write-only in design code).
    ProbeUpdate,
    /// A field read inside a `probe!(..)` RHS (other than the
    /// target's own current value): legal only on
    /// state/pending/next/plain fields — never a computed or
    /// stateful probe, ghost, caller, or handle field, so an
    /// accumulator update cannot launder an observation read
    /// into design logic.
    ProbeRhs,
}

impl TouchKind {
    fn suffix(&self) -> &'static str {
        match self {
            TouchKind::Touch => "touch",
            TouchKind::Control => "control",
            TouchKind::Call => "call",
            TouchKind::Const => "const",
            TouchKind::Ghost => "ghost",
            TouchKind::ProbeUpdate => "probe_update",
            TouchKind::ProbeRhs => "probe_rhs",
        }
    }
}

impl Derived {
    fn touches(&self) -> Vec<(String, TouchKind)> {
        let mut out: Vec<(String, TouchKind)> = Vec::new();
        let mut push = |field: &str, kind: TouchKind| {
            let entry = (field.to_string(), kind);
            if !out.contains(&entry) {
                out.push(entry);
            }
        };
        for (f, _) in self
            .valid_tests
            .iter()
            .chain(&self.peeks)
            .chain(&self.consumed_tests)
            .chain(&self.batch_pushes)
            .chain(&self.set_writes)
            .chain(&self.consume_writes)
            .chain(&self.payload_writes)
            .chain(&self.takes)
            .chain(&self.gets)
            .chain(&self.consume_before_set)
        {
            push(f, TouchKind::Touch);
        }
        for (f, _) in &self.control_tests {
            push(f, TouchKind::Control);
        }
        for f in self
            .field_reads
            .iter()
            .chain(&self.field_writes)
            .chain(&self.helper_mut)
            .chain(&self.helper_ref)
        {
            push(f, TouchKind::Touch);
        }
        for (f, _, _) in &self.helper_calls {
            push(f, TouchKind::Touch);
        }
        for (f, _, _) in &self.calls {
            push(f, TouchKind::Call);
        }
        for f in &self.const_reads {
            push(f, TouchKind::Const);
        }
        for f in &self.ghost_updates {
            push(f, TouchKind::Ghost);
        }
        for f in &self.probe_updates {
            push(f, TouchKind::ProbeUpdate);
        }
        for f in &self.probe_rhs_reads {
            push(f, TouchKind::ProbeRhs);
        }
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MethodKind {
    Callee,
    Once,
    Commit,
    Pure,
    /// `#[latency(N, pipelined|multicycle)]` pure compute
    /// function turned ready/valid unit (spec latency).
    Latency,
}

struct Deriver {
    d: Derived,
    family_param: Option<String>,
    method_kinds: HashMap<String, MethodKind>,
    errors: Vec<Error>,
}

/// Path segments of a call target, if it is a path.
fn call_path_segs(func: &Expr) -> Option<Vec<String>> {
    match func {
        Expr::Path(p) => Some(
            p.path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect(),
        ),
        Expr::Paren(p) => call_path_segs(&p.expr),
        Expr::Group(g) => call_path_segs(&g.expr),
        _ => None,
    }
}

/// Is this call target spelled as a checked-helper path — a `pure`
/// segment before the final one (`pure::foo`, `crate::pure::foo`,
/// `pure::Msg::decode`)?
fn is_pure_path(func: &Expr) -> bool {
    match call_path_segs(func) {
        Some(segs) => segs.len() >= 2 && segs[..segs.len() - 1].iter().any(|s| s == "pure"),
        None => false,
    }
}

/// Is this call target spelled as a value constructor — a
/// tuple-variant (`Cursor::At(idx)`, `types::Deep::At(idx)`,
/// `Self::At(idx)` in a `#[cl_pure]` impl, imported `At(idx)`) or a
/// tuple struct (`Point(x, y)`, `types::Point(x, y)`)? The final
/// segment is capitalized and not SCREAMING (a SCREAMING name is a
/// static/const spelling, never a constructor in checked code).
/// Payload expressions are walked by the same rules as struct-literal
/// fields, so construction charges exactly what the payload reads.
///
/// Syntactic ceiling, closed by the driver: a capitalized
/// *function* (`Msg::Decode(x)`, `evil::At(x)`) is spelled the same
/// way and passes this layer. Constructors lower to MIR aggregates,
/// never calls, so the driver's behavior walk rejects any call whose
/// resolved target is a capitalized function that is not a marked
/// `#[cl_pure]` helper — the constructor spelling cannot launder an
/// unchecked body (spec §2).
fn is_constructor_segs(segs: &[String]) -> bool {
    match segs.last() {
        Some(last) => {
            is_capitalized(last) && !is_screaming(last) && last != "Self"
        }
        None => false,
    }
}

/// Is this a checked-helper call (`pure::foo`, `pure::Msg::decode`,
/// `pure::Make`)? A `pure` path whose final two segments are both
/// capitalized is the constructor spelling instead
/// (`pure::Cursor::At(idx)` — a variant of a type re-exported
/// through the pure module), not a helper: it has no summary
/// descriptor to reference, and its payload is walked directly.
/// The price is that a capitalized associated helper must be
/// spelled snake_case (`pure::Msg::decode`), the Rust convention
/// the constructor spelling relies on.
fn is_pure_helper_call(func: &Expr) -> bool {
    if !is_pure_path(func) {
        return false;
    }
    match call_path_segs(func) {
        Some(segs) => {
            let n = segs.len();
            !(n >= 2 && is_capitalized(&segs[n - 2]) && is_constructor_segs(&segs))
        }
        None => false,
    }
}

/// Summary-descriptor path for a checked-helper call: the call path
/// with the final segment prefixed `__cl_summary_` (`pure::foo` →
/// `pure::__cl_summary_foo`, `pure::Msg::decode` →
/// `pure::Msg::__cl_summary_decode`). `#[cl_pure]` emits that function
/// beside every checked helper, so a call into an unannotated
/// `mod pure` fails to compile at summary generation — the residual
/// circumvention hole does not extend to the `&mut` form.
fn descriptor_path(func: &Expr) -> Option<TokenStream2> {
    let path = match func {
        Expr::Path(p) => &p.path,
        Expr::Paren(p) => return descriptor_path(&p.expr),
        Expr::Group(g) => return descriptor_path(&g.expr),
        _ => return None,
    };
    let mut path = path.clone();
    let last = path.segments.last_mut()?;
    last.ident = format_ident!("__cl_summary_{}", last.ident);
    // A turbofish on the helper itself does not transfer to the
    // (non-generic) descriptor.
    last.arguments = syn::PathArguments::None;
    Some(path.to_token_stream())
}

/// Purity path-shape check (§2, ruled 2026-12-21; audit fix A(a)): a
/// free-function or associated-function call inside a CL body must be
/// spelled with a `pure` path segment (`pure::foo(...)`,
/// `pure::Msg::decode(...)` — the helper lives in a `#[cl_pure]`
/// module, or its impl is `#[cl_pure]`-checked and re-exported through
/// one), or be a `self.` method (handled as a method call, not here).
/// Value constructors are exempt: `Some`/`Ok`/`Err`, tuple variants
/// (`Cursor::At(idx)` — payload enums in either spelling, tuple or
/// struct variant), and tuple structs (`Point(x, y)`); the driver
/// verifies the resolved target really is a constructor, not a
/// capitalized function. Plain-data runtime constructors are
/// likewise exempt: `Bits<N>` (§1) and the local
/// `PendingBatch::new`/`::default` / `Poison::uninit` /
/// `Default::default` forms the SV emitter lowers with packed
/// occupancy/init bits. Anything
/// else — a bare free function, a bare `Msg::decode(...)`, `std::...`,
/// a closure variable — is rejected: the helper must be macro-visible,
/// and the path shape is what makes that a syntactic question. (Before
/// A(a), a capitalized type path was exempt, which made
/// `Msg::helper(&mut self.val_next)` a legal spelling with an
/// unchecked body and an underived summary.)
fn check_call_target(func: &Expr) -> Option<Error> {
    let err = |msg: String| Some(Error::new_spanned(func, msg));
    match call_path_segs(func) {
        Some(segs) => {
            if segs.len() >= 2 && segs[..segs.len() - 1].iter().any(|s| s == "pure") {
                return None;
            }
            if is_constructor_segs(&segs) {
                return None; // value constructor (variant / tuple struct)
            }
            if segs.len() == 2 && segs[0] == "Bits" {
                return None; // Bits<N> constructors: plain-data value construction (§1)
            }
            // Local PendingBatch/Poison construction (§1/§2): the
            // emitter lowers these values with packed occupancy /
            // init bits (SV P4), so a checked body may mint one as a
            // fixed-size temporary, exactly as it mints Bits<N>.
            // Admitted spellings mirror the emitter's constructor
            // forms, any module prefix included
            // (`ratchet::PendingBatch::new()`): PendingBatch::new /
            // ::default, Poison::uninit, and Default::default (the
            // batch form; Poison has no Default impl). Name-based
            // like Bits: a local type spelled PendingBatch whose
            // `new` is an unchecked body is the syntactic ceiling —
            // the driver recurses the resolved local call and
            // rejects static/interior-mutability effects, and its
            // temporaries walk rejects a heap/interior-mutability
            // result type (so Default::default cannot launder a
            // Vec/Box/RefCell temporary past the driver).
            if segs.len() >= 2 {
                let (ty, ctor) = (&segs[segs.len() - 2], segs[segs.len() - 1].as_str());
                if (ty == "PendingBatch" && matches!(ctor, "new" | "default"))
                    || (ty == "Poison" && ctor == "uninit")
                    // ProbeVal<T> construction (spec §1 probe
                    // payload): stamping a tag is write-only
                    // plain-data construction; the read
                    // (.probe_value()) is banned by name below.
                    || (ty == "ProbeVal" && matches!(ctor, "new" | "default" | "from"))
                    || (ty == "Default" && ctor == "default")
                {
                    return None;
                }
            }
            // Const<T> minting (§1): there is no public constructor
            // from a plain value, so a spelled mint in a checked
            // body is a forge attempt, named as such. Legal mints
            // are `self.cfg_<field>()` (config field) and
            // `const_lit!(...)` (literal / const generic); ops on
            // Const values need no mint.
            if segs.len() >= 2
                && segs[segs.len() - 2] == "Const"
                && matches!(
                    segs[segs.len() - 1].as_str(),
                    "from_cfg" | "from" | "literal" | "new" | "__cl_mint"
                )
            {
                return err(format!(
                    "const (§1): call `{}` in a CL body would mint a Const<T> \
                     from a plain value; Const<T> has no public constructor \
                     and no From<T> — mint from a config field with \
                     `self.cfg_<field>()`, from a literal/const generic with \
                     `const_lit!(...)`, or compute from other Const values; \
                     a runtime value cannot become an elaboration constant",
                    segs.join("::")
                ));
            }
            err(format!(
                "purity (§2): call `{}` in a CL body must be spelled \
                 `pure::foo(...)` or `pure::Msg::decode(...)` (helper in a \
                 #[cl_pure] module, or from a #[cl_pure]-checked impl), or be a \
                 `self.` method; unannotated helpers are not macro-visible and \
                 are rejected",
                segs.join("::")
            ))
        }
        None => err(
            "purity (§2): call target in a CL body is not a path; closures and \
             function values can capture state invisibly — call `pure::foo(...)` \
             or a `self.` method instead"
                .to_string(),
        ),
    }
}

/// Method names a CL body or checked helper may call on a plain value
/// (§2, fully-enforced purity): known-pure operations only. A method
/// call is otherwise an unchecked body behind a receiver — the
/// payload-type method that mutates a global is exactly the PyMTL3
/// bite. Slot/interface operations on `self` fields and on the
/// tracked `&mut` parameter are handled separately; anything else
/// must be a `pure::` free function or a component pure method.
const READ_METHODS: &[&str] = &[
    // arithmetic / numeric queries. No `abs`/`pow`: signed `abs`
    // (MIN) and integer `pow` overflow-flip with the overflow-checks
    // profile and reach MIR as calls, so the driver's unchecked-op
    // rejection cannot see them (spec §1); spell `checked_abs` /
    // `saturating_abs` / `wrapping_abs` / `unsigned_abs` and
    // `checked_pow` etc. Float `abs` is lost with the name (the
    // whitelist is name-based): spell `if x < 0.0 { -x } else { x }`.
    "min", "max", "clamp", "signum", "is_positive", "is_negative",
    // float math for latency compute / pure helpers: IEEE
    // deterministic value methods (sqrt exact; transcendentals
    // host libm in sim, substitution obligation in synth).
    "sqrt", "floor", "ceil", "round", "trunc", "fract", "mul_add",
    "powi", "powf", "exp", "exp2", "ln", "log2", "log10", "sin",
    "cos", "tan", "is_nan", "is_infinite", "is_finite", "to_bits",
    "from_bits",
    "unsigned_abs", "abs_diff",
    "ilog2", "count_ones", "count_zeros", "leading_zeros",
    "trailing_zeros", "rotate_left", "rotate_right", "swap_bytes",
    "to_be", "to_le", "from_be", "from_le",
    // container / slice queries. `is_full`/`capacity` are the
    // PendingBatch occupancy queries (§1 ruling A) and `is_init`
    // the Poison init test, admitted on plain locals exactly as
    // `len`/`is_empty`/`get` already were; on a `self` field they
    // charge control/get reads in the Deriver arm below, never
    // this plain-value tier. `size_hint` is the drain/iter
    // snapshot query the emitter lowers.
    "len", "is_empty", "is_full", "capacity", "is_init", "size_hint",
    "contains", "starts_with", "ends_with", "first",
    "last", "get", "as_slice", "iter",
    // Option / Result queries
    "is_some", "is_none", "is_ok", "is_err", "unwrap", "expect",
    "unwrap_or", "unwrap_or_default", "copied", "cloned",
    // value copies / conversions
    "clone", "into_iter",
    // Bits<N> operations (§1): plain-data value methods
    "to_u64", "to_u128", "to_i128", "to_bool", "is_zero", "width",
    // Const<T> checked casts (§1): Const<int> -> Const<usize/u64/i64>
    "as_usize", "as_u64", "as_i64",
    "slice", "concat", "zext", "sext", "sign_extend",
    // iterator adapters (inline closures are walked by the same rules)
    // No `sum`/`product`: plain-integer folds whose overflow
    // inherits the caller's overflow-checks setting and reaches MIR
    // as a call (spec §1); spell `fold` with a checked closure.
    "map", "filter", "filter_map", "fold", "scan", "for_each", "count",
    "collect", "enumerate", "zip", "chain", "rev",
    "take", "skip", "take_while", "skip_while", "any", "all", "find",
    "position",
];

/// Mutating container methods allowed only on a plain local value
/// (never on a `self` field or the tracked parameter, where the
/// mutation would be invisible to the derived summary).
const LOCAL_MUT_METHODS: &[&str] = &[
    // `drain` is the local PendingBatch consume (§1 ruling A) and
    // `next` advances a local drain/iter snapshot; both mutate
    // only the plain local receiver, like `push`/`clear`. On a
    // `self` field drain charges the consume-write in the Deriver
    // arm below (this tier is never reached for field receivers,
    // and a self-rooted deep path gets the read tier only).
    "push", "pop", "insert", "remove", "clear", "drain", "next",
    "truncate", "extend",
    "append", "sort", "sort_by_key", "reverse", "swap", "fill", "resize",
    "retain", "dedup", "set", // Bits<N>::set on a plain local (§1)
];

fn is_read_method(name: &str) -> bool {
    READ_METHODS.contains(&name)
        || name.starts_with("wrapping_")
        || name.starts_with("saturating_")
        || name.starts_with("checked_")
        || name.starts_with("overflowing_")
}

fn is_local_mut_method(name: &str) -> bool {
    LOCAL_MUT_METHODS.contains(&name)
}

/// Macros allowed in CL bodies and checked helpers (§2): the macro
/// name is whitelisted and its arguments are parsed and walked as
/// expressions by the same rules. Any other macro invocation can
/// expand to arbitrary unchecked code and is rejected.
const MACRO_WHITELIST: &[&str] = &[
    // `const_lit!(expr)` mints Const<T> from a literal / const
    // generic / constant expression (§1); the expansion is an
    // inline const block, so rustc rejects a runtime value, and
    // check_macro rejects a `self` rooted argument by name (config
    // fields mint through `self.cfg_<field>()`).
    "const_lit",
    // No `debug_assert` family: compiled out in release, so the
    // model's meaning would flip with build profile (spec §1);
    // spell `assert!`.
    "assert", "assert_eq", "assert_ne",
    // Tier 2 ghost update: ghost!(self.<ghost-field> = expr);
    // the Deriver special-cases it (pure RHS, no touches).
    "ghost",
    // Stateful probe update: probe!(self.<probe-state-field>
    // += expr); the Deriver special-cases it likewise.
    "probe",
    // loop_invariant!(pred): formal-only per-loop annotation;
    // predicate walked for purity, records no touches.
    "loop_invariant",
    "panic", "unreachable", "todo", "unimplemented",
    // No `format!` / `vec!`: both materialize a heap temporary
    // (String / Vec), and temporaries are fixed-size plain data
    // (§2) — the driver rejects the local type; this is the
    // friendly compile-time error for the same rule.
];

fn check_macro(mac: &syn::Macro) -> Result<Vec<Expr>, Error> {
    let segs: Vec<String> = mac
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    // ghost!/probe! updates live at named schedule points in
    // #[callee]/#[once]/#[commit] bodies, where the Deriver
    // intercepts them before this check; anywhere check_macro
    // is reached directly (a #[cl_pure] helper) they have no
    // schedule point and refuse by name.
    if segs.len() == 1 && (segs[0] == "ghost" || segs[0] == "probe") {
        return Err(Error::new_spanned(
            mac,
            format!(
                "{}!(..) update in a #[cl_pure] helper has no schedule point; \
                 {} updates belong in #[callee]/#[once]/#[commit] bodies \
                 ({} state, spec §1)",
                segs[0],
                segs[0],
                if segs[0] == "ghost" { "Tier 2 ghost" } else { "stateful probe" }
            ),
        ));
    }
    if segs.len() != 1 || !MACRO_WHITELIST.contains(&segs[0].as_str()) {
        return Err(Error::new_spanned(
            mac,
            format!(
                "purity (§2): macro `{}!` in a CL body or #[cl_pure] function \
                 is not whitelisted; a macro expansion is unchecked code. \
                 Allowed: {}",
                segs.join("::"),
                MACRO_WHITELIST.join(", ")
            ),
        ));
    }
    let parser = Punctuated::<Expr, Token![,]>::parse_terminated;
    if let Ok(exprs) = parser.parse2(mac.tokens.clone()) {
        let exprs: Vec<Expr> = exprs.into_iter().collect();
        if segs[0] == "const_lit" {
            if exprs.len() != 1 {
                return Err(Error::new_spanned(
                    mac,
                    "const (§1): `const_lit!(...)` takes exactly one constant \
                     expression (a literal, const generic, or constant \
                     expression over them)",
                ));
            }
            // A `self` rooted argument is a config-field read
            // spelled through the literal mint; name the right
            // spelling instead of letting the const block fail
            // with a generic rustc error.
            fn mentions_self(ts: &TokenStream2) -> bool {
                ts.clone().into_iter().any(|tt| match tt {
                    proc_macro2::TokenTree::Ident(id) => id == "self",
                    proc_macro2::TokenTree::Group(g) => mentions_self(&g.stream()),
                    _ => false,
                })
            }
            if mentions_self(&mac.tokens) {
                return Err(Error::new_spanned(
                    mac,
                    "const (§1): `const_lit!(self.<field>)` cannot mint from a \
                     config field; spell the config read \
                     `self.cfg_<field>()` (the generated accessor), and \
                     reserve `const_lit!(...)` for literals and const generics",
                ));
            }
        }
        return Ok(exprs);
    }
    Err(Error::new_spanned(
        mac,
        "purity (§2): macro arguments must be comma-separated expressions \
         so they can be checked by the same rules as the body",
    ))
}

/// Root path of a place/receiver expression, following field, index,
/// deref, paren, and group steps: `COUNTER` in `COUNTER.fetch_add(..)`,
/// `self` in `self.buf.len()`. `None` if the root is not a path
/// (a call result, a literal, a range, ...).
fn root_path(expr: &Expr) -> Option<Vec<String>> {
    match expr {
        Expr::Path(p) => Some(
            p.path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect(),
        ),
        Expr::Field(f) => root_path(&f.base),
        Expr::Index(i) => root_path(&i.expr),
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => root_path(&u.expr),
        Expr::Paren(p) => root_path(&p.expr),
        Expr::Group(g) => root_path(&g.expr),
        Expr::MethodCall(mc) => root_path(&mc.receiver),
        _ => None,
    }
}

fn is_screaming(name: &str) -> bool {
    name.len() > 1
        && name.chars().any(|c| c.is_ascii_uppercase())
        && !name.chars().any(|c| c.is_ascii_lowercase())
}

fn is_capitalized(name: &str) -> bool {
    name.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false)
}

/// Is a path root spelled like a const / unit-variant lookup:
/// ending in a SCREAMING segment (`crate::foo::BAR`, `Self::MAX`,
/// `Foo::<N>::MASK`, `std::f64::consts::PI`) or in `Type::Variant`
/// (last two segments capitalized)? Such a root is a value read;
/// whether it resolves to a const (pure) or a static (hidden
/// state) is not macro-visible and is decided by the driver's
/// MIR walk, exactly as for a single-segment SCREAMING name.
fn is_const_like_root(segs: &[String]) -> bool {
    match segs.len() {
        0 => false,
        1 => is_screaming(&segs[0]),
        n => {
            is_screaming(&segs[n - 1])
                || (is_capitalized(&segs[n - 2]) && is_capitalized(&segs[n - 1]))
        }
    }
}

/// Path-expression rule (§2): a value path in a body or checked
/// helper is a local, a const-like path (see `is_const_like_root`:
/// single- or multi-segment, `crate::foo::BAR`, `Self::MAX`,
/// `Foo::<N>::MASK`), or `Type::Variant`. A path ending in a
/// lowercase segment (`config::counter`) is a static/function
/// value read from unchecked code and is rejected. Syntactic
/// ceiling, recorded in §2: a const-like path cannot be
/// distinguished from a static without type resolution; the
/// driver resolves it — a static, or a const whose initializer
/// references a static, rejects there by name. They are value
/// reads only — mutation through them is closed by the method
/// whitelist, the reference-escape rule, and the `unsafe` ban.
/// `strict` (state defaults, evaluated in generated construct/
/// reset code the driver does not walk) keeps the old rule:
/// single-segment, or last two segments capitalized.
fn check_path_expr(expr: &Expr) -> Option<Error> {
    check_path_expr_mode(expr, false)
}

fn check_path_expr_strict(expr: &Expr) -> Option<Error> {
    check_path_expr_mode(expr, true)
}

fn check_path_expr_mode(expr: &Expr, strict: bool) -> Option<Error> {
    let Expr::Path(p) = expr else { return None };
    let segs: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    if let Some(qself) = &p.qself {
        // `<Cursor>::Unit` names a variant of a plain type and is a
        // value read like `Cursor::Unit`; `<T as Trait>::...` reads
        // through a trait impl that is not macro-visible.
        if segs
            .last()
            .map(|s| is_capitalized(s) && (!strict || qself.as_token.is_none()))
            .unwrap_or(false)
        {
            // `<Cursor>::Unit`, `<Foo<N>>::MASK`, and (non-strict)
            // `<Foo<N> as Trait>::MASK`: a variant/associated-const
            // value read. A trait associated const's initializer
            // is resolved and purity-checked by the driver.
            return None;
        }
        return Some(Error::new_spanned(
            expr,
            "purity (§2): qualified path `<T as Trait>::...` in a CL body \
             or #[cl_pure] function reads through a trait impl that is \
             not macro-visible",
        ));
    }
    // A unit variant / associated const spelled through a module
    // path (`types::Deep::Unit`) ends in `Type::Variant` like the
    // unqualified form; a const path (`crate::foo::BAR`,
    // `config::MAX`, `std::f64::consts::PI`) ends in a SCREAMING
    // segment. Both are value reads whose const-vs-static
    // resolution the driver decides. A path ending in a lowercase
    // segment is a static/function value from unchecked code.
    let ok = segs.len() == 1
        || if strict {
            segs.len() >= 2
                && is_capitalized(&segs[segs.len() - 2])
                && is_capitalized(&segs[segs.len() - 1])
        } else {
            is_const_like_root(&segs)
        };
    if ok {
        None
    } else {
        Some(Error::new_spanned(
            expr,
            format!(
                "purity (§2): path `{}` in a CL body or #[cl_pure] function \
                 reads a static/function value from unchecked code; only \
                 locals, const paths ending in a SCREAMING segment \
                 (`crate::foo::BAR`, `Self::MAX`, `Foo::<N>::MASK`), and \
                 `Type::Variant` are allowed",
                segs.join("::")
            ),
        ))
    }
}

/// Does this type mention `dyn`, a bare fn pointer, `impl Trait`, or a
/// raw pointer anywhere inside it? Those are dispatch/function-value
/// channels a syntactic checker cannot see through.
fn type_has_dispatch(ty: &Type) -> bool {
    match ty {
        Type::TraitObject(_) | Type::BareFn(_) | Type::ImplTrait(_) | Type::Ptr(_) => true,
        Type::Paren(p) => type_has_dispatch(&p.elem),
        Type::Group(g) => type_has_dispatch(&g.elem),
        Type::Reference(r) => type_has_dispatch(&r.elem),
        Type::Slice(s) => type_has_dispatch(&s.elem),
        Type::Array(a) => type_has_dispatch(&a.elem),
        Type::Tuple(t) => t.elems.iter().any(type_has_dispatch),
        Type::Path(p) => p.path.segments.iter().any(|seg| match &seg.arguments {
            syn::PathArguments::AngleBracketed(args) => args.args.iter().any(|a| match a {
                syn::GenericArgument::Type(t) => type_has_dispatch(t),
                syn::GenericArgument::AssocType(at) => type_has_dispatch(&at.ty),
                _ => false,
            }),
            syn::PathArguments::Parenthesized(args) => {
                args.inputs.iter().any(type_has_dispatch)
                    || matches!(&args.output, syn::ReturnType::Type(_, t) if type_has_dispatch(t))
            }
            syn::PathArguments::None => false,
        }),
        _ => false,
    }
}


impl Deriver {
    fn elem_of_index(&self, expr: &Expr) -> ElemKind {
        match expr {
            Expr::Path(p) => {
                if let Some(ident) = p.path.get_ident() {
                    if Some(ident.to_string()) == self.family_param {
                        return ElemKind::Family;
                    }
                }
                ElemKind::Whole
            }
            Expr::Lit(lit) => {
                if let Lit::Int(i) = &lit.lit {
                    if let Ok(v) = i.base10_parse::<usize>() {
                        return ElemKind::Index(v);
                    }
                }
                ElemKind::Whole
            }
            _ => ElemKind::Whole,
        }
    }

    /// If expr is `self.field` or `self.field[idx]`, return (field, elem).
    fn self_field(&self, expr: &Expr) -> Option<(String, ElemKind)> {
        match expr {
            Expr::Field(f) => {
                if is_self(&f.base) {
                    if let syn::Member::Named(ident) = &f.member {
                        return Some((ident.to_string(), ElemKind::Whole));
                    }
                }
                None
            }
            Expr::Index(idx) => {
                if let Some((field, _)) = self.self_field(&idx.expr) {
                    return Some((field, self.elem_of_index(&idx.index)));
                }
                None
            }
            Expr::Paren(p) => self.self_field(&p.expr),
            Expr::Group(g) => self.self_field(&g.expr),
            _ => None,
        }
    }

    fn record_op(&mut self, field: &str, elem: ElemKind, op: &'static str, top: bool) {
        self.d.order += 1;
        let order = self.d.order;
        self.d
            .op_seq
            .push((field.to_string(), elem, op, top, order));
    }

    /// Sink update macro (also compound-assign forms): Tier 2
    /// `ghost!(self.<ghost-field> = <expr>)` and stateful probe
    /// `probe!(self.<probe-state-field> += <expr>)` — the only
    /// model-code write to a #[ghost] / #[probe(state, ..)]
    /// field. The RHS is walked for purity errors but records
    /// no summary touches (both are sinks, like a probe
    /// expression); interface/slot effects in the RHS refuse
    /// by name. A probe RHS may spell the target field itself
    /// (its current accumulated value, rewritten by the
    /// `probe!` expansion); every other field it reads is
    /// recorded in `probe_rhs_reads` for the class assertion
    /// banning probe/ghost/caller/handle reads there.
    fn walk_sink_macro(&mut self, mac: &syn::Macro, probe: bool) {
        let (name, what) = if probe {
            ("probe", "stateful probe")
        } else {
            ("ghost", "Tier 2 ghost state")
        };
        let expr: Expr = match syn::parse2(mac.tokens.clone()) {
            Ok(e) => e,
            Err(e) => {
                self.errors.push(Error::new_spanned(
                    mac,
                    format!("{name}! argument parse: {e}"),
                ));
                return;
            }
        };
        let (lhs, rhs) = match &expr {
            Expr::Assign(a) => (&a.left, &a.right),
            Expr::Binary(b)
                if matches!(
                    b.op,
                    syn::BinOp::AddAssign(_)
                        | syn::BinOp::SubAssign(_)
                        | syn::BinOp::MulAssign(_)
                ) =>
            {
                (&b.left, &b.right)
            }
            _ => {
                self.errors.push(Error::new_spanned(
                    mac,
                    format!(
                        "{name}! form is {name}!(self.<{name}-field> = <expr>) \
                         (also +=/-=/*=): a single whole-field assignment ({what})"
                    ),
                ));
                return;
            }
        };
        let field = match &**lhs {
            Expr::Field(f) => match (&*f.base, &f.member) {
                (Expr::Path(p), syn::Member::Named(id)) if p.path.is_ident("self") => {
                    id.to_string()
                }
                _ => {
                    self.errors.push(Error::new_spanned(
                        mac,
                        format!(
                            "{name}! target must be a whole {name} field self.<field> \
                             (element/field-of-field {name} updates are outside the \
                             {what} surface; named refusal)"
                        ),
                    ));
                    return;
                }
            },
            _ => {
                self.errors.push(Error::new_spanned(
                    mac,
                    format!(
                        "{name}! target must be a whole {name} field self.<field> \
                         (named refusal)"
                    ),
                ));
                return;
            }
        };
        if probe {
            Derived::push_unique(&mut self.d.probe_updates, field.clone());
        } else {
            Derived::push_unique(&mut self.d.ghost_updates, field.clone());
        }
        fn scan_effects(e: &Expr, name: &str, what: &str, errors: &mut Vec<Error>) {
            match e {
                Expr::MethodCall(c) => {
                    let m = c.method.to_string();
                    if matches!(
                        m.as_str(),
                        "call" | "try_call" | "rdy" | "set" | "consume"
                            | "try_consume" | "push" | "drain" | "clear"
                            | "take" | "peek_mut"
                    ) {
                        errors.push(Error::new_spanned(
                            e,
                            format!(
                                "{name}! RHS calls `{m}`: {name} updates are pure \
                                 sink writes; interface/slot effects belong in the \
                                 action body ({what})"
                            ),
                        ));
                    }
                    scan_effects(&c.receiver, name, what, errors);
                    for a in &c.args {
                        scan_effects(a, name, what, errors);
                    }
                }
                Expr::Assign(_) => errors.push(Error::new_spanned(
                    e,
                    format!(
                        "assignment inside {name}! RHS: {name} updates are pure \
                         sink writes ({what})"
                    ),
                )),
                Expr::Binary(b) => {
                    scan_effects(&b.left, name, what, errors);
                    scan_effects(&b.right, name, what, errors);
                }
                Expr::Unary(u) => scan_effects(&u.expr, name, what, errors),
                Expr::Paren(p) => scan_effects(&p.expr, name, what, errors),
                Expr::Group(g) => scan_effects(&g.expr, name, what, errors),
                Expr::Cast(c) => scan_effects(&c.expr, name, what, errors),
                Expr::Field(f) => scan_effects(&f.base, name, what, errors),
                Expr::Index(ix) => {
                    scan_effects(&ix.expr, name, what, errors);
                    scan_effects(&ix.index, name, what, errors);
                }
                Expr::Call(c) => {
                    scan_effects(&c.func, name, what, errors);
                    for a in &c.args {
                        scan_effects(a, name, what, errors);
                    }
                }
                Expr::If(i) => scan_effects(&i.cond, name, what, errors),
                Expr::Macro(m) => errors.push(Error::new_spanned(
                    e,
                    format!(
                        "macro inside {name}! RHS is outside the {what} surface \
                         (named refusal): {}",
                        m.mac
                            .path
                            .segments
                            .last()
                            .map(|s| s.ident.to_string())
                            .unwrap_or_default()
                    ),
                )),
                _ => {}
            }
        }
        scan_effects(rhs, name, what, &mut self.errors);
        // Walk RHS for checked-code errors, then discard every
        // touch it recorded (sink reads charge no schedule).
        // descriptor_refs stay: a pure-helper call in the RHS
        // must still reference its summary descriptor.
        let lens = (
            self.d.valid_tests.len(),
            self.d.peeks.len(),
            self.d.consumed_tests.len(),
            self.d.control_tests.len(),
            self.d.batch_pushes.len(),
            self.d.batch_checks.len(),
            self.d.set_writes.len(),
            self.d.consume_writes.len(),
            self.d.payload_writes.len(),
            self.d.takes.len(),
            self.d.gets.len(),
            self.d.field_reads.len(),
            self.d.const_reads.len(),
            self.d.field_writes.len(),
            self.d.helper_mut.len(),
            self.d.helper_ref.len(),
            self.d.calls.len(),
            self.d.helper_calls.len(),
            self.d.consume_before_set.len(),
            self.d.op_seq.len(),
            self.d.order,
        );
        self.walk_expr(rhs, false);
        if probe {
            // Every field the RHS touched, other than the
            // target itself, must pass the probe-RHS class
            // assertion (no probe/ghost/caller/handle reads).
            let mut rhs_fields: Vec<String> = Vec::new();
            let mut collect = |f: &str| {
                if f != field && !rhs_fields.iter().any(|x| x == f) {
                    rhs_fields.push(f.to_string());
                }
            };
            for (f, _) in self.d.valid_tests[lens.0..]
                .iter()
                .chain(&self.d.peeks[lens.1..])
                .chain(&self.d.consumed_tests[lens.2..])
                .chain(&self.d.control_tests[lens.3..])
                .chain(&self.d.set_writes[lens.6..])
                .chain(&self.d.consume_writes[lens.7..])
                .chain(&self.d.payload_writes[lens.8..])
                .chain(&self.d.takes[lens.9..])
                .chain(&self.d.gets[lens.10..])
                .chain(&self.d.consume_before_set[lens.18..])
            {
                collect(f);
            }
            for f in self.d.field_reads[lens.11..]
                .iter()
                .chain(&self.d.field_writes[lens.13..])
                .chain(&self.d.helper_mut[lens.14..])
                .chain(&self.d.helper_ref[lens.15..])
            {
                collect(f);
            }
            for (f, _, _) in &self.d.calls[lens.16..] {
                collect(f);
            }
            for (f, _, _) in &self.d.helper_calls[lens.17..] {
                collect(f);
            }
            for f in rhs_fields {
                Derived::push_unique(&mut self.d.probe_rhs_reads, f);
            }
        }
        self.d.valid_tests.truncate(lens.0);
        self.d.peeks.truncate(lens.1);
        self.d.consumed_tests.truncate(lens.2);
        self.d.control_tests.truncate(lens.3);
        self.d.batch_pushes.truncate(lens.4);
        self.d.batch_checks.truncate(lens.5);
        self.d.set_writes.truncate(lens.6);
        self.d.consume_writes.truncate(lens.7);
        self.d.payload_writes.truncate(lens.8);
        self.d.takes.truncate(lens.9);
        self.d.gets.truncate(lens.10);
        self.d.field_reads.truncate(lens.11);
        self.d.const_reads.truncate(lens.12);
        self.d.field_writes.truncate(lens.13);
        self.d.helper_mut.truncate(lens.14);
        self.d.helper_ref.truncate(lens.15);
        self.d.calls.truncate(lens.16);
        self.d.helper_calls.truncate(lens.17);
        self.d.consume_before_set.truncate(lens.18);
        self.d.op_seq.truncate(lens.19);
        self.d.order = lens.20;
    }

    fn walk_block(&mut self, block: &syn::Block, top: bool) {
        for stmt in &block.stmts {
            self.walk_stmt(stmt, top);
        }
    }

    fn walk_stmt(&mut self, stmt: &syn::Stmt, top: bool) {
        match stmt {
            syn::Stmt::Local(local) => {
                if let Some(init) = &local.init {
                    self.walk_expr(&init.expr, top);
                    if let Some((_, diverge)) = &init.diverge {
                        self.walk_expr(diverge, false);
                    }
                }
            }
            syn::Stmt::Expr(expr, _) => self.walk_expr(expr, top),
            syn::Stmt::Macro(m) => self.walk_macro(&m.mac),
            syn::Stmt::Item(item) => {
                self.errors.push(Error::new_spanned(
                    item,
                    "purity (§2): item declarations (fn/static/mod/use/type/const)                      inside a CL body are not macro-visible; helpers belong in a                      #[cl_pure] module or as component pure methods",
                ));
            }
        }
    }

    fn walk_macro(&mut self, mac: &syn::Macro) {
        let mac_name = mac
            .path
            .segments
            .last()
            .map(|seg| seg.ident.to_string())
            .unwrap_or_default();
        if mac_name == "ghost" {
            self.walk_sink_macro(mac, false);
            return;
        }
        if mac_name == "probe" {
            self.walk_sink_macro(mac, true);
            return;
        }
        match check_macro(mac) {
            Ok(exprs) => {
                for e in &exprs {
                    self.walk_expr(e, false);
                }
            }
            Err(e) => self.errors.push(e),
        }
    }

    fn method_err(&mut self, expr: &Expr, op: &str) {
        self.errors.push(Error::new_spanned(
            expr,
            format!(
                "purity (§2): method `.{op}()` in a CL body is not a slot/interface                  operation or a whitelisted pure method; a method body is unchecked                  code behind a receiver. Use a `pure::` helper or a component                  pure method (whitelist in README/spec §2)"
            ),
        ));
    }

    fn walk_expr(&mut self, expr: &Expr, top: bool) {
        match expr {
            Expr::MethodCall(mc) => {
                let op = mc.method.to_string();
                // Probe payload read ban (spec §1): .probe_value()
                // is the one ProbeVal<T> extraction and is
                // testbench-only, banned by name in every checked
                // body (the name is distinct so Pending/Poison/
                // Option .get() stay legal). Writing/propagating
                // a ProbeVal and wrapping_add/wrapping_sub
                // transforms stay legal; they expose nothing.
                if op == "probe_value" {
                    self.errors.push(Error::new_spanned(
                        expr,
                        "probe payload (spec §1): `.probe_value()` in checked code reads a ProbeVal<T> tag back into design logic; probe payload is write/transform-only in design code (ProbeVal::new, propagation, wrapping_add/wrapping_sub) and is read from testbench code only",
                    ));
                    self.walk_expr(&mc.receiver, false);
                    for arg in &mc.args {
                        self.walk_expr(arg, false);
                    }
                    return;
                }
                // Interface-only access (§3): borrowing a subcomponent
                // (or reading its identity / bound state) inside an
                // action is a direct cross-component dependency the
                // derived schedule cannot see. Construct/bind code and
                // the testbench may borrow(); actions reach children
                // only through a #[caller] interface.
                if matches!(op.as_str(), "borrow" | "borrow_mut") {
                    let where_ = match self.self_field(&mc.receiver) {
                        Some((field, _)) => format!(" through field `{field}`"),
                        None => String::new(),
                    };
                    self.errors.push(Error::new_spanned(
                        expr,
                        format!(
                            "interface-only access (§3): `.{op}()`{where_} in an action \
                             body reaches a subcomponent directly; a component reaches \
                             subcomponents only through a #[caller] interface \
                             (call/try_call/rdy) — for observability add a query \
                             #[callee] on the child and call it through a caller \
                             field, or read the child from testbench code via borrow()"
                        ),
                    ));
                    self.walk_expr(&mc.receiver, false);
                    for arg in &mc.args {
                        self.walk_expr(arg, false);
                    }
                    return;
                }
                if matches!(op.as_str(), "id" | "is_bound" | "rc") {
                    if let Some((field, _)) = self.self_field(&mc.receiver) {
                        self.errors.push(Error::new_spanned(
                            expr,
                            format!(
                                "interface-only access (§3): `.{op}()` on field `{field}` \
                                 in an action body touches a subcomponent handle / caller \
                                 interface directly; the only legal child interaction in \
                                 an action is call/try_call/rdy through a #[caller] field"
                            ),
                        ));
                        for arg in &mc.args {
                            self.walk_expr(arg, false);
                        }
                        return;
                    }
                }
                if is_self(&mc.receiver) {
                    // `self.cfg_<field>()` (§1 Const<T>): mint from
                    // a plain (config) field. Charged as a const
                    // read — non-touching (no schedule edge, no
                    // touch-set entry, no field-read charge) — and
                    // asserted plain-only against the field-class
                    // constants. A user pure method spelled
                    // `cfg_<name>` in the same impl keeps the pure
                    // path below (method_kinds wins).
                    if !self.method_kinds.contains_key(&op) {
                        if let Some(field) = op.strip_prefix("cfg_") {
                            if !field.is_empty() && mc.args.is_empty() {
                                Derived::push_unique(
                                    &mut self.d.const_reads,
                                    field.to_string(),
                                );
                                return;
                            }
                        }
                    }
                    match self.method_kinds.get(&op) {
                        Some(MethodKind::Callee)
                        | Some(MethodKind::Once)
                        | Some(MethodKind::Latency)
                        | Some(MethodKind::Commit) => {
                            self.errors.push(Error::new_spanned(
                                expr,
                                format!(
                                    "call restriction (§2): calling own #[callee]/#[once]/#[commit] method `{op}` from a CL body is not allowed; only caller interfaces and pure functions may be called"
                                ),
                            ));
                        }
                        Some(MethodKind::Pure) => {}
                        None => {
                            if !is_read_method(&op) {
                                self.method_err(expr, &op);
                            }
                        }
                    }
                    for arg in &mc.args {
                        self.walk_expr(arg, false);
                    }
                    return;
                }
                if let Some((field, elem)) = self.self_field(&mc.receiver) {
                    match op.as_str() {
                        "set" => {
                            Derived::push_unique(&mut self.d.set_writes, (field.clone(), elem));
                            self.record_op(&field, elem, "set", top);
                        }
                        "consume" => {
                            Derived::push_unique(
                                &mut self.d.consume_writes,
                                (field.clone(), elem),
                            );
                            self.record_op(&field, elem, "consume", top);
                        }
                        "try_consume" => {
                            Derived::push_unique(
                                &mut self.d.consume_writes,
                                (field.clone(), elem),
                            );
                            self.record_op(&field, elem, "try_consume", top);
                        }
                        // Batch ops (§1 ruling A): push is the
                        // set-write analogue, drain/clear the
                        // consume-write analogue, occupancy reads
                        // are control tests. Entry access
                        // (as_slice/iter/index) falls through to
                        // the read-method arm below and charges a
                        // whole-field read (peek included), which
                        // is what seals entries from guards.
                        "push" => {
                            Derived::push_unique(
                                &mut self.d.set_writes,
                                (field.clone(), elem),
                            );
                            self.d.batch_pushes.push((field.clone(), elem));
                            self.record_op(&field, elem, "push", top);
                        }
                        "drain" | "clear" => {
                            Derived::push_unique(
                                &mut self.d.consume_writes,
                                (field.clone(), elem),
                            );
                            self.record_op(&field, elem, "drain", top);
                        }
                        "len" | "is_empty" | "is_full" | "capacity" => {
                            Derived::push_unique(
                                &mut self.d.control_tests,
                                (field, elem),
                            );
                        }
                        "peek" => {
                            Derived::push_unique(&mut self.d.peeks, (field, elem));
                        }
                        "valid" => {
                            Derived::push_unique(&mut self.d.valid_tests, (field, elem));
                        }
                        "consumed" => {
                            Derived::push_unique(&mut self.d.consumed_tests, (field, elem));
                        }
                        "peek_mut" => {
                            Derived::push_unique(&mut self.d.payload_writes, (field, elem));
                        }
                        "take" => {
                            Derived::push_unique(&mut self.d.takes, (field, elem));
                        }
                        // Poison get / init test (§1): both read the
                        // state cell, so both charge a get.
                        "get" | "is_init" => {
                            Derived::push_unique(&mut self.d.gets, (field, elem));
                        }
                        "call" | "try_call" | "rdy" | "resp_valid" | "resp"
                        | "try_resp" => {
                            let form = match op.as_str() {
                                "call" => "Call",
                                "try_call" => "TryCall",
                                "resp_valid" => "RespValid",
                                "resp" | "try_resp" => "Resp",
                                _ => "Rdy",
                            };
                            let entry = (field, elem, form);
                            if !self.d.calls.contains(&entry) {
                                self.d.calls.push(entry);
                            }
                        }
                        _ => {
                            if is_read_method(&op) {
                                Derived::push_unique(&mut self.d.field_reads, field);
                            } else {
                                self.method_err(expr, &op);
                                Derived::push_unique(&mut self.d.field_reads, field);
                            }
                        }
                    }
                    // Index expression inside receiver may itself read fields.
                    if let Expr::Index(idx) = &*mc.receiver {
                        self.walk_expr(&idx.index, false);
                    }
                    for arg in &mc.args {
                        self.walk_expr(arg, false);
                    }
                    return;
                }
                // Plain-value receiver: whitelisted pure methods only.
                // A receiver rooted at `self` (sub-field chain) or at a
                // SCREAMING path (static) gets the read tier only, and
                // a static receiver is rejected outright.
                let root = root_path(&mc.receiver);
                let static_root = matches!(&root, Some(segs) if segs.len() == 1 && is_screaming(&segs[0]));
                let self_root = matches!(&root, Some(segs) if segs.first().map(|s| s.as_str()) == Some("self"));
                if static_root {
                    self.errors.push(Error::new_spanned(
                        expr,
                        "purity (§2): method call on a static/global in a CL body;                          globals are unchecked state",
                    ));
                } else if !(is_read_method(&op)
                    || (!self_root && is_local_mut_method(&op)))
                {
                    self.method_err(expr, &op);
                }
                self.walk_expr(&mc.receiver, false);
                for arg in &mc.args {
                    self.walk_expr(arg, false);
                }
            }
            Expr::Field(f) => {
                if let Some(segs) = root_path(expr) {
                    if !is_const_like_root(&segs) && (segs.len() > 1 || is_screaming(&segs[0])) {
                        self.errors.push(Error::new_spanned(
                            expr,
                            "purity (§2): field access rooted at a static/global                              path in a CL body; globals are unchecked state",
                        ));
                    }
                }
                if let Some((field, _)) = self.self_field(expr) {
                    Derived::push_unique(&mut self.d.field_reads, field);
                } else {
                    self.walk_expr(&f.base, false);
                }
            }
            Expr::Index(idx) => {
                if let Some(segs) = root_path(expr) {
                    if !is_const_like_root(&segs) && (segs.len() > 1 || is_screaming(&segs[0])) {
                        self.errors.push(Error::new_spanned(
                            expr,
                            "purity (§2): index access rooted at a static/global                              path in a CL body; globals are unchecked state",
                        ));
                    }
                }
                if let Some((field, _)) = self.self_field(expr) {
                    Derived::push_unique(&mut self.d.field_reads, field);
                } else {
                    self.walk_expr(&idx.expr, false);
                }
                self.walk_expr(&idx.index, false);
            }
            Expr::Assign(a) => {
                if let Some((field, _)) = self.self_field(&a.left) {
                    Derived::push_unique(&mut self.d.field_writes, field);
                    if let Expr::Index(idx) = &*a.left {
                        self.walk_expr(&idx.index, false);
                    }
                } else {
                    self.walk_expr(&a.left, false);
                }
                self.walk_expr(&a.right, false);
            }
            Expr::Binary(b) => {
                let is_assign = matches!(
                    b.op,
                    syn::BinOp::AddAssign(_)
                        | syn::BinOp::SubAssign(_)
                        | syn::BinOp::MulAssign(_)
                        | syn::BinOp::DivAssign(_)
                        | syn::BinOp::RemAssign(_)
                        | syn::BinOp::BitXorAssign(_)
                        | syn::BinOp::BitAndAssign(_)
                        | syn::BinOp::BitOrAssign(_)
                        | syn::BinOp::ShlAssign(_)
                        | syn::BinOp::ShrAssign(_)
                );
                if is_assign {
                    if let Some((field, _)) = self.self_field(&b.left) {
                        Derived::push_unique(&mut self.d.field_reads, field.clone());
                        Derived::push_unique(&mut self.d.field_writes, field);
                    } else {
                        self.walk_expr(&b.left, false);
                    }
                    self.walk_expr(&b.right, false);
                } else {
                    self.walk_expr(&b.left, false);
                    self.walk_expr(&b.right, false);
                }
            }
            Expr::Reference(r) => {
                if let Some(segs) = root_path(&r.expr) {
                    if !is_const_like_root(&segs) && (segs.len() > 1 || is_screaming(&segs[0])) {
                        self.errors.push(Error::new_spanned(
                            expr,
                            "purity (§2): reference to a static/global in a CL body;                              the reference would escape the checked body",
                        ));
                    }
                }
                if let Some((field, _)) = self.self_field(&r.expr) {
                    if r.mutability.is_some() {
                        // §2 single-field form: `&mut self.field` is
                        // legal only as a direct argument to a checked
                        // `pure::` helper call (handled in Expr::Call,
                        // which never walks the argument here). Any
                        // other spelling — a local binding, a `self.`
                        // method argument — hides the effect from the
                        // derived summary.
                        self.errors.push(Error::new_spanned(
                            expr,
                            format!(
                                "purity (§2): `&mut self.{field}` is only allowed as a \
                                 direct argument to a checked helper call, spelled \
                                 `pure::f(&mut self.{field}, ...)` (single-field form)"
                            ),
                        ));
                        Derived::push_unique(&mut self.d.helper_mut, field);
                    } else {
                        Derived::push_unique(&mut self.d.helper_ref, field);
                    }
                } else {
                    self.walk_expr(&r.expr, false);
                }
            }
            Expr::Call(c) => {
                if let Some(e) = check_call_target(&c.func) {
                    self.errors.push(e);
                }
                let pure_call = is_pure_helper_call(&c.func);
                if pure_call {
                    if let Some(desc) = descriptor_path(&c.func) {
                        if !self
                            .d
                            .descriptor_refs
                            .iter()
                            .any(|d| d.to_string() == desc.to_string())
                        {
                            self.d.descriptor_refs.push(desc);
                        }
                    }
                }
                for arg in &c.args {
                    // `pure::f(&mut self.field, ...)`: record the
                    // checked-helper call; the descriptor charges the
                    // helper's derived ops to this action for the
                    // named field (§2, audit fix A(a)).
                    let mut_field = match arg {
                        Expr::Reference(r) if r.mutability.is_some() => {
                            self.self_field(&r.expr)
                        }
                        _ => None,
                    };
                    match (pure_call, mut_field) {
                        (true, Some((field, elem))) => {
                            if let Some(desc) = descriptor_path(&c.func) {
                                self.d.helper_calls.push((field, elem, desc));
                            }
                            if let Expr::Reference(r) = arg {
                                if let Expr::Index(idx) = &*r.expr {
                                    self.walk_expr(&idx.index, false);
                                }
                            }
                        }
                        _ => self.walk_expr(arg, false),
                    }
                }
            }
            Expr::If(i) => {
                self.walk_expr(&i.cond, false);
                self.walk_block(&i.then_branch, false);
                if let Some((_, else_branch)) = &i.else_branch {
                    self.walk_expr(else_branch, false);
                }
            }
            Expr::Match(m) => {
                self.walk_expr(&m.expr, false);
                for arm in &m.arms {
                    if let Some((_, guard)) = &arm.guard {
                        self.walk_expr(guard, false);
                    }
                    self.walk_expr(&arm.body, false);
                }
            }
            Expr::ForLoop(f) => {
                // The header expression executes once, before the
                // body: a drain there (`for req in
                // self.batch.drain()`) dominates following pushes
                // exactly as a top-level statement does (§3).
                self.walk_expr(&f.expr, top);
                self.walk_block(&f.body, false);
            }
            Expr::While(w) => {
                self.walk_expr(&w.cond, false);
                self.walk_block(&w.body, false);
            }
            Expr::Loop(l) => self.walk_block(&l.body, false),
            Expr::Block(b) => self.walk_block(&b.block, false),
            Expr::Unsafe(u) => {
                self.errors.push(Error::new_spanned(
                    expr,
                    "unsafe in a CL body forfeits summary derivation (§4) and is rejected",
                ));
                self.walk_block(&u.block, false);
            }
            Expr::Return(r) => {
                if let Some(e) = &r.expr {
                    self.walk_expr(e, false);
                }
            }
            Expr::Break(b) => {
                if let Some(e) = &b.expr {
                    self.walk_expr(e, false);
                }
            }
            Expr::Let(l) => self.walk_expr(&l.expr, false),
            Expr::Tuple(t) => {
                for e in &t.elems {
                    self.walk_expr(e, false);
                }
            }
            Expr::Array(a) => {
                for e in &a.elems {
                    self.walk_expr(e, false);
                }
            }
            Expr::Repeat(r) => {
                self.walk_expr(&r.expr, false);
                self.walk_expr(&r.len, false);
            }
            Expr::Struct(s) => {
                for f in &s.fields {
                    self.walk_expr(&f.expr, false);
                }
                if let Some(rest) = &s.rest {
                    self.walk_expr(rest, false);
                }
            }
            Expr::Cast(c) => self.walk_expr(&c.expr, false),
            Expr::Paren(p) => self.walk_expr(&p.expr, top),
            Expr::Group(g) => self.walk_expr(&g.expr, top),
            Expr::Unary(u) => self.walk_expr(&u.expr, false),
            Expr::Try(t) => self.walk_expr(&t.expr, false),
            Expr::Await(a) => {
                self.errors.push(Error::new_spanned(
                    expr,
                    "purity (§2): `.await` in a CL body; async suspension is                      not cycle semantics",
                ));
                self.walk_expr(&a.base, false);
            }
            Expr::Async(a) => {
                self.errors.push(Error::new_spanned(
                    expr,
                    "purity (§2): async block in a CL body; async suspension                      is not cycle semantics",
                ));
                self.walk_block(&a.block, false);
            }
            Expr::Yield(y) => {
                self.errors.push(Error::new_spanned(
                    expr,
                    "purity (§2): `yield` in a CL body",
                ));
                if let Some(e) = &y.expr {
                    self.walk_expr(e, false);
                }
            }
            Expr::Path(_) => {
                if let Some(e) = check_path_expr(expr) {
                    self.errors.push(e);
                }
            }
            Expr::Closure(c) => self.walk_expr(&c.body, false),
            Expr::Range(r) => {
                if let Some(e) = &r.start {
                    self.walk_expr(e, false);
                }
                if let Some(e) = &r.end {
                    self.walk_expr(e, false);
                }
            }
            Expr::Macro(m) => self.walk_macro(&m.mac),
            _ => {}
        }
    }

    /// Consume-before-set (§3): a slot is excluded from derived rdy if a
    /// `try_consume()` of it dominates every set (approximated: top-level
    /// statement before the set), or a dominating `consume()` plus a
    /// guard that syntactically tests the slot's validity.
    fn finalize(&mut self, guard: Option<&Derived>) {
        let sets: Vec<(String, ElemKind, usize)> = self
            .d
            .op_seq
            .iter()
            .filter(|(_, _, op, _, _)| *op == "set")
            .map(|(f, e, _, _, o)| (f.clone(), *e, *o))
            .collect();
        for (field, elem, set_order) in sets {
            let freed = self.d.op_seq.iter().any(|(f, e, op, top, o)| {
                f == &field
                    && *e == elem
                    && *top
                    && *o < set_order
                    && (*op == "try_consume"
                        || (*op == "consume"
                            && guard
                                .map(|g| {
                                    g.valid_tests
                                        .iter()
                                        .any(|(gf, ge)| gf == &field && *ge == elem)
                                })
                                .unwrap_or(false)))
            });
            if freed {
                Derived::push_unique(&mut self.d.consume_before_set, (field, elem));
            }
        }
        // Batch derived-rdy checks (§3 ruling A): pushes before the
        // first dominating (top-level) drain need room in the batch
        // as found; pushes in each later drain-separated segment
        // need only capacity, the drain having emptied the batch on
        // every path. A conditional drain dominates nothing, so
        // pushes after it still count against the as-found room.
        // Push sites are counted, not executions: a push in a loop
        // is one site (the §4 loop rule), policed at run time by
        // the full-batch fault.
        let mut batch_fields: Vec<(String, ElemKind)> = Vec::new();
        for (f, e) in &self.d.batch_pushes {
            if !batch_fields.contains(&(f.clone(), *e)) {
                batch_fields.push((f.clone(), *e));
            }
        }
        for (field, elem) in batch_fields {
            let mut initial = 0usize;
            let mut segment = 0usize;
            let mut segment_max = 0usize;
            let mut drained = false;
            for (f, e, op, top, _) in &self.d.op_seq {
                if f != &field || *e != elem {
                    continue;
                }
                match (*op, *top) {
                    ("drain", true) => {
                        if drained {
                            segment_max = segment_max.max(segment);
                            segment = 0;
                        }
                        drained = true;
                    }
                    ("push", _) => {
                        if drained {
                            segment += 1;
                        } else {
                            initial += 1;
                        }
                    }
                    _ => {}
                }
            }
            if drained {
                segment_max = segment_max.max(segment);
            }
            // Every push follows a dominating top-level drain: the
            // batch is emptied before any push, so occupancy at entry
            // is not part of derived rdy (capacity is constant).
            if drained && initial == 0 {
                Derived::push_unique(
                    &mut self.d.consume_before_set,
                    (field.clone(), elem),
                );
            }
            self.d.batch_checks.push((field, elem, initial, segment_max));
        }
    }
}

fn is_self(expr: &Expr) -> bool {
    match expr {
        Expr::Path(p) => p.path.is_ident("self"),
        Expr::Paren(p) => is_self(&p.expr),
        Expr::Group(g) => is_self(&g.expr),
        _ => false,
    }
}

// ============================ #[cl_component] ============================

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldClassKind {
    State,
    Pending,
    Next,
    Caller,
    Plain,
    Probe,
    /// Tier 2 ghost state: formal-only history field, updated
    /// only through `ghost!(..)`, never read by model code,
    /// excluded from SV/FST/KDB.
    Ghost,
}

struct CompField {
    attrs: Vec<Attribute>,
    vis: Visibility,
    name: Ident,
    ty: Type,
    class: FieldClassKind,
    field_vis: Option<VisKind>,
    default: Option<Expr>,
    uninit: bool,
    /// `#[const_cfg]` on a plain field: generate the `cfg_<field>()`
    /// Const accessor for a named config type (§1). Opt-in because
    /// the macro cannot prove `Copy` for a named type, and an
    /// accessor mentioning `Const<T>` for a non-`Copy` plain field
    /// (an embedded component, an aliased handle) would break
    /// existing models at definition time.
    const_cfg: bool,
    /// `#[probe(layer = "...", expr = ...)]` (spec §1 probe
    /// layers, ruled Q6/Q9) or the `rw` form
    /// `#[probe(rw, layer = "...", target = self.<field>)]`
    /// (force/release Q7). Only on Probe class fields.
    probe: Option<ProbeAttr>,
}

/// Parsed `#[probe(...)]` attribute: flat layer name plus one
/// of a computed `expr` (read probe, Q6), `rw` + storage
/// `target` (force/release, Q7), or `state` + `default`
/// (stateful accumulator probe, `ProbeState<T>` written only
/// through `probe!(..)`). Target requires rw -- a computed
/// expression is not invertible, so force is only defined on
/// a direct storage field; state is its own form, with no
/// expression to sample and no storage target to force.
#[derive(Clone)]
pub struct ProbeAttr {
    pub layer: String,
    pub expr: Option<Expr>,
    pub rw: bool,
    pub target: Option<Expr>,
    pub state: bool,
    pub default: Option<Expr>,
}

pub struct CompStruct {
    attrs: Vec<Attribute>,
    vis: Visibility,
    name: Ident,
    generics: Generics,
    fields: Vec<CompField>,
    /// From `#[cl_component(synth|blackbox)]` (D1/D8); set by the
    /// item entry point, which receives the attribute tokens.
    synth: SynthKind,
    /// From `#[cl_component(implements = Ifc<T>)]` (§3 API/impl):
    /// interface trait types this component declares it implements.
    /// Registration records their contracts for elaboration bound
    /// checks; the trait impl itself is generated by
    /// `#[cl_impl(implements = ..)]` or written manually.
    implements: Vec<Type>,
}

impl Parse for CompStruct {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let vis: Visibility = input.parse()?;
        input.parse::<Token![struct]>()?;
        let name: Ident = input.parse()?;
        let generics: Generics = input.parse()?;
        let where_clause: Option<WhereClause> = input.parse()?;
        let mut generics = generics;
        generics.where_clause = where_clause;
        let content;
        syn::braced!(content in input);
        let mut fields = Vec::new();
        while !content.is_empty() {
            let f_attrs = content.call(Attribute::parse_outer)?;
            let f_vis: Visibility = content.parse()?;
            let f_name: Ident = content.parse()?;
            content.parse::<Token![:]>()?;
            let ty: Type = content.parse()?;
            let (default, uninit) = if content.peek(Token![=]) {
                content.parse::<Token![=]>()?;
                let expr: Expr = content.parse()?;
                if let Expr::Path(p) = &expr {
                    if p.path.is_ident("uninit") {
                        (None, true)
                    } else {
                        (Some(expr), false)
                    }
                } else {
                    (Some(expr), false)
                }
            } else {
                (None, false)
            };
            if content.peek(Token![,]) {
                content.parse::<Token![,]>()?;
            }
            // Field class from attributes. State defaults are written
            // #[state(default = expr)] / #[state(uninit)]: rustc
            // feature-gates `field: Ty = expr` before attribute
            // expansion, so the spec's surface form cannot reach a
            // proc macro on stable Rust.
            let mut class = FieldClassKind::Plain;
            let mut const_cfg = false;
            let mut probe: Option<ProbeAttr> = None;
            let mut field_vis = None;
            let mut kept_attrs = Vec::new();
            let mut default = default;
            let mut uninit = uninit;
            for attr in f_attrs {
                match attr_ident(&attr).as_deref() {
                    Some("state") => {
                        class = FieldClassKind::State;
                        for (key, value) in parse_attr_args(&attr)? {
                            match key.to_string().as_str() {
                                "default" => {
                                    default = Some(value.ok_or_else(|| {
                                        Error::new_spanned(
                                            &key,
                                            "default requires an expression",
                                        )
                                    })?);
                                }
                                "uninit" => uninit = true,
                                other => {
                                    return Err(Error::new_spanned(
                                        &key,
                                        format!(
                                            "unknown #[state] argument `{other}` (expected default = expr or uninit)"
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                    Some("const_cfg") => const_cfg = true,
                    Some("probe") => {
                        class = FieldClassKind::Probe;
                        let mut layer: Option<String> = None;
                        let mut expr: Option<Expr> = None;
                        let mut rw = false;
                        let mut target: Option<Expr> = None;
                        let mut state = false;
                        let mut probe_default: Option<Expr> = None;
                        for (key, value) in parse_attr_args(&attr)? {
                            match key.to_string().as_str() {
                                "layer" => {
                                    let v = value.ok_or_else(|| {
                                        Error::new_spanned(&key, "layer requires a string literal")
                                    })?;
                                    match &v {
                                        Expr::Lit(l) => match &l.lit {
                                            syn::Lit::Str(s) => layer = Some(s.value()),
                                            _ => {
                                                return Err(Error::new_spanned(
                                                    &v,
                                                    "probe layer must be a string literal (flat layer names, spec §1 Q9)",
                                                ))
                                            }
                                        },
                                        _ => {
                                            return Err(Error::new_spanned(
                                                &v,
                                                "probe layer must be a string literal (flat layer names, spec §1 Q9)",
                                            ))
                                        }
                                    }
                                }
                                "expr" => {
                                    expr = Some(value.ok_or_else(|| {
                                        Error::new_spanned(&key, "expr requires an expression")
                                    })?);
                                }
                                "target" => {
                                    target = Some(value.ok_or_else(|| {
                                        Error::new_spanned(
                                            &key,
                                            "target requires a storage place: target = self.<field> (probe force/release, spec probe Q7)",
                                        )
                                    })?);
                                }
                                "rw" => {
                                    if value.is_some() {
                                        return Err(Error::new_spanned(
                                            &key,
                                            "rw is a bare flag: #[probe(rw, layer = \"...\", target = self.<field>)] (probe force/release, spec probe Q7)",
                                        ));
                                    }
                                    rw = true;
                                }
                                "state" => {
                                    if value.is_some() {
                                        return Err(Error::new_spanned(
                                            &key,
                                            "state is a bare flag: #[probe(state, layer = \"...\", default = expr)] (stateful probe, spec §1)",
                                        ));
                                    }
                                    state = true;
                                }
                                "default" => {
                                    probe_default = Some(value.ok_or_else(|| {
                                        Error::new_spanned(
                                            &key,
                                            "default requires an expression: #[probe(state, layer = \"...\", default = expr)] is the accumulator init/reset value (stateful probe, spec §1)",
                                        )
                                    })?);
                                }
                                other => {
                                    return Err(Error::new_spanned(
                                        &key,
                                        format!(
                                            "unknown #[probe] argument `{other}` (expected layer = \"...\" and expr = ..., or rw + target = self.<field>, or state + default = expr)"
                                        ),
                                    ));
                                }
                            }
                        }
                        let layer = layer.ok_or_else(|| {
                            Error::new(
                                f_name.span(),
                                "#[probe] requires layer = \"...\" (flat layer name, spec §1 probe layers Q9)",
                            )
                        })?;
                        if layer.is_empty()
                            || !layer
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                        {
                            return Err(Error::new(
                                f_name.span(),
                                format!(
                                    "probe layer name `{layer}` is not a flat layer identifier (ASCII alphanumeric, `_`, `-`; spec §1 Q9)"
                                ),
                            ));
                        }
                        if state && rw {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe(state, ...)] cannot combine with rw: a stateful accumulator is written by design code through probe!(..) and has no storage target to force (stateful probe, spec §1)",
                            ));
                        }
                        if state && expr.is_some() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe(state, ...)] takes default = expr, not expr = ...: a stateful accumulator has no computed expression; design code updates it through probe!(self.<field> += ...) (stateful probe, spec §1)",
                            ));
                        }
                        if state && target.is_some() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe(state, ...)] takes no target: the accumulator field itself is the storage, written only through probe!(..) (stateful probe, spec §1)",
                            ));
                        }
                        if rw && expr.is_some() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe(rw, ...)] takes target = self.<field>, not expr = ...: a computed probe expression is not invertible, so force is only defined on a direct storage field (probe force/release, spec probe Q7)",
                            ));
                        }
                        if target.is_some() && !rw {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe] target = ... requires the rw flag: #[probe(rw, layer = \"...\", target = self.<field>)] (probe force/release, spec probe Q7)",
                            ));
                        }
                        if rw && target.is_none() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe(rw, ...)] requires target = self.<field>: the storage field force writes (probe force/release, spec probe Q7)",
                            ));
                        }
                        if state && probe_default.is_none() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe(state, ...)] requires default = expr: the accumulator init/reset value (stateful probe, spec §1)",
                            ));
                        }
                        if !state && probe_default.is_some() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe] default = ... requires the state flag: #[probe(state, layer = \"...\", default = expr)] (stateful probe, spec §1); computed/rw probes carry no default",
                            ));
                        }
                        if !rw && !state && expr.is_none() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe] requires expr = ... (computed probe, spec §1 Q6): the expression is evaluated end-of-tick against the settled component",
                            ));
                        }
                        probe = Some(ProbeAttr {
                            layer,
                            expr,
                            rw,
                            target,
                            state,
                            default: probe_default,
                        });
                    }
                    Some("ghost") => {
                        class = FieldClassKind::Ghost;
                        for (key, value) in parse_attr_args(&attr)? {
                            match key.to_string().as_str() {
                                "default" => {
                                    default = Some(value.ok_or_else(|| {
                                        Error::new_spanned(
                                            &key,
                                            "ghost default requires an expression: #[ghost(default = expr)] is the ghost init value",
                                        )
                                    })?);
                                }
                                other => {
                                    return Err(Error::new_spanned(
                                        &key,
                                        format!(
                                            "unknown #[ghost] argument `{other}` (expected default = expr; Tier 2 ghost state)"
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                    Some("next") => class = FieldClassKind::Next,
                    Some("caller") => class = FieldClassKind::Caller,
                    Some("pending") => {
                        class = FieldClassKind::Pending;
                        for (key, value) in parse_attr_args(&attr)? {
                            if key == "vis" {
                                let v = value.ok_or_else(|| {
                                    Error::new_spanned(&key, "vis requires a value")
                                })?;
                                field_vis = Some(parse_vis_value(&v)?);
                            } else {
                                return Err(Error::new_spanned(
                                    &key,
                                    "unknown #[pending] argument (expected vis = bypass|pipe)",
                                ));
                            }
                        }
                    }
                    _ => kept_attrs.push(attr),
                }
            }
            if let Some(pa) = &probe {
                if pa.state {
                    if inner_of(&ty, "ProbeState").is_none() {
                        return Err(Error::new(
                            f_name.span(),
                            "#[probe(state, ...)] field must have type ProbeState<T> (stateful probe, spec §1): ProbeState<T> is not T, carries no arithmetic, is written only through probe!(..), and is read from testbench code via ProbeHandle<T> or borrow()",
                        ));
                    }
                } else if inner_of(&ty, "Probe").is_none() {
                    return Err(Error::new(
                        f_name.span(),
                        "#[probe] field must have type Probe<T> (spec §1 probe layers): Probe<T> is not T, carries no arithmetic, and is sampled end-of-tick into a typed ProbeHandle<T>",
                    ));
                }
            }
            if class == FieldClassKind::Ghost {
                let ty_text = ty.to_token_stream().to_string();
                for banned in ["CompHandle", "Caller", "Pending", "Next <", "Probe", "Poison"] {
                    if ty_text.contains(banned) {
                        return Err(Error::new(
                            f_name.span(),
                            format!(
                                "#[ghost] field type holds `{banned}`: ghost state is plain formal-only data, not wiring/slot/probe storage (Tier 2 ghost state)"
                            ),
                        ));
                    }
                }
            }
            if const_cfg && class != FieldClassKind::Plain {
                return Err(Error::new(
                    f_name.span(),
                    "#[const_cfg] is only for plain (config) fields: Const<T> is minted only from plain (config) fields, const generics, and literals (spec §1)",
                ));
            }
            fields.push(CompField {
                attrs: kept_attrs,
                vis: f_vis,
                name: f_name,
                ty,
                class,
                field_vis,
                default,
                uninit,
                const_cfg,
                probe,
            });
        }
        Ok(CompStruct { attrs, vis, name, generics, fields, synth: SynthKind::None, implements: Vec::new() })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShapeKind {
    Single,
    Array,
    Vec,
}

fn shape_of(ty: &Type) -> ShapeKind {
    match ty {
        Type::Array(_) => ShapeKind::Array,
        Type::Path(p) => {
            if let Some(seg) = p.path.segments.last() {
                if seg.ident == "Vec" {
                    return ShapeKind::Vec;
                }
            }
            ShapeKind::Single
        }
        _ => ShapeKind::Single,
    }
}

/// `Const<T>` config accessors (§1, ruled Q4/Q5): a plain (config)
/// field gets a generated `cfg_<field>(&self) -> Const<T>` accessor
/// — the mint for config values, since `Const<T>` has no public
/// constructor from a plain `T`. Returns `Some(known_copy)` when
/// an accessor should be generated unconditionally: `known_copy`
/// types (scalars, `Bits<N>`, arrays/tuples/`Option` of them) need
/// no bound; a type mentioning a component generic parameter gets
/// a `where T: Copy` method bound (the obligation defers to
/// instantiation). A concrete named type gets no accessor by
/// default: the macro cannot prove `Copy`, and an accessor
/// mentioning `Const<T>` over a non-`Copy` plain field (embedded
/// component, aliased handle) is a definition-time error in
/// existing models — a concrete `where T: Copy` clause does not
/// defer. Named `Copy` config types opt in with `#[const_cfg]` on
/// the field. Heap/wiring/storage types (`Vec`, `String`, handles,
/// caller interfaces, slots) never get an accessor, opt-in
/// included: they are not `Copy` config scalars, and a
/// handle/caller mint would launder wiring into data.
fn const_accessor_copy(ty: &Type, generic_params: &[String]) -> Option<bool> {
    const SCALARS: &[&str] = &[
        "bool", "char", "f32", "f64", "i8", "i16", "i32", "i64", "i128", "isize", "u8",
        "u16", "u32", "u64", "u128", "usize",
    ];
    const NEVER: &[&str] = &[
        "Vec", "String", "Box", "Rc", "Arc", "Weak", "RefCell", "Cell", "UnsafeCell",
        "OnceCell", "Mutex", "RwLock", "HashMap", "BTreeMap", "HashSet", "BTreeSet",
        "CompHandle", "Caller", "ContractCaller", "MethodRef", "LatencyCaller", "LatencyMethodRef", "Pending", "PendingBatch", "Next",
        "Poison",
    ];
    match ty {
        Type::Array(a) => const_accessor_copy(&a.elem, generic_params),
        Type::Tuple(t) => {
            let mut known = true;
            for e in &t.elems {
                match const_accessor_copy(e, generic_params) {
                    Some(k) => known = known && k,
                    None => return None,
                }
            }
            Some(known)
        }
        Type::Path(p) => {
            let seg = p.path.segments.last()?;
            let name = seg.ident.to_string();
            if NEVER.contains(&name.as_str()) {
                return None;
            }
            if SCALARS.contains(&name.as_str()) && p.path.segments.len() == 1 {
                return Some(true);
            }
            if name == "Bits" {
                return Some(true);
            }
            if name == "Option" || name == "Const" || name == "ClOpt" {
                // Option<T> / Const<T> are Copy iff T is; the
                // accessor returns Const<Option<T>> / the stored
                // Const<T> itself (see expand_component).
                if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                    for a in &args.args {
                        if let syn::GenericArgument::Type(inner) = a {
                            return const_accessor_copy(inner, generic_params);
                        }
                    }
                }
                return Some(false);
            }
            if name.starts_with("ClTuple")
                && name[7..].parse::<usize>().is_ok()
            {
                // Canonical tuple: Copy iff every element is.
                let mut known = true;
                if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                    for a in &args.args {
                        if let syn::GenericArgument::Type(inner) = a {
                            match const_accessor_copy(inner, generic_params) {
                                Some(k) => known = known && k,
                                None => return None,
                            }
                        }
                    }
                }
                return Some(known);
            }
            // Named type mentioning a generic parameter: mintable
            // iff Copy, stated as a deferring method bound. A
            // concrete named type: no accessor unless the field
            // opts in with #[const_cfg] (see above).
            if generic_params.iter().any(|g| {
                ty.to_token_stream()
                    .to_string()
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|tok| tok == g)
            }) {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Is this type spelled `Const<...>` (a stored config value; the
/// accessor returns it directly instead of minting a wrapper)?
fn is_const_type(ty: &Type) -> bool {
    match ty {
        Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident == "Const")
            .unwrap_or(false),
        _ => false,
    }
}

/// Heap/wiring/storage head type: never a `Const` config value,
/// `#[const_cfg]` opt-in included.
fn const_cfg_never(ty: &Type) -> bool {
    const NEVER: &[&str] = &[
        "Vec", "String", "Box", "Rc", "Arc", "Weak", "RefCell", "Cell", "UnsafeCell",
        "OnceCell", "Mutex", "RwLock", "HashMap", "BTreeMap", "HashSet", "BTreeSet",
        "CompHandle", "Caller", "ContractCaller", "MethodRef", "LatencyCaller", "LatencyMethodRef", "Pending", "PendingBatch", "Next",
        "Poison",
    ];
    ty.to_token_stream()
        .to_string()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|tok| NEVER.contains(&tok))
}

fn type_contains(ty: &Type, needle: &str) -> bool {
    ty.to_token_stream().to_string().contains(needle)
}

/// Interior-mutability / shared-ownership types banned from classified
/// field payloads and pure-helper signatures/locals (§2 purity ruling):
/// payload and state types are plain data, so a helper receiving values
/// has no mutation channel.
const BANNED_TYPES: &[&str] = &[
    "RefCell",
    "Cell",
    "UnsafeCell",
    "OnceCell",
    "Rc",
    "Arc",
    "Weak",
    "Mutex",
    "RwLock",
    "OnceLock",
    "LazyLock",
    "Condvar",
    "Barrier",
];

fn banned_type_in(tokens: &TokenStream2) -> Option<String> {
    fn scan(ts: &TokenStream2) -> Option<String> {
        for tt in ts.clone() {
            match tt {
                proc_macro2::TokenTree::Ident(id) => {
                    let s = id.to_string();
                    if BANNED_TYPES.contains(&s.as_str()) || s.starts_with("Atomic") {
                        return Some(s);
                    }
                }
                proc_macro2::TokenTree::Group(g) => {
                    if let Some(b) = scan(&g.stream()) {
                        return Some(b);
                    }
                }
                _ => {}
            }
        }
        None
    }
    scan(tokens)
}

/// Wiring types (§3 interface-only access): a subcomponent handle, a
/// caller interface, or a method reference. These are construct-time
/// wiring, never action data: they may be held in plain hierarchy-link
/// fields (or a `#[caller]` field, for `Caller`) and touched by
/// construct/bind/registration code and the testbench, but an action
/// body, guard, or checked helper may not name, read, pass, or return
/// one — the only legal child interaction in an action is
/// `call`/`try_call`/`rdy` through a `#[caller]` field. Exact ident
/// tokens only; an alias hiding one is the driver/elaboration
/// backstop's job (resolved types / registration probe).
const HANDLE_TYPES: &[&str] = &["CompHandle", "Caller", "ContractCaller", "MethodRef", "LatencyCaller", "LatencyMethodRef"];

fn handle_types_in(tokens: &TokenStream2) -> Vec<String> {
    fn scan(ts: &TokenStream2, out: &mut Vec<String>) {
        for tt in ts.clone() {
            match tt {
                proc_macro2::TokenTree::Ident(id) => {
                    let name = id.to_string();
                    if HANDLE_TYPES.contains(&name.as_str()) && !out.contains(&name) {
                        out.push(name);
                    }
                }
                proc_macro2::TokenTree::Group(g) => scan(&g.stream(), out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    scan(tokens, &mut out);
    out
}

// ============================ synth subset (SV P0) ============================
//
// `#[cl_component(synth)]` / `#[cl_component(blackbox)]` (D1/D8,
// docs/SV_EXPLORATION.md §7/§11): the macro layer of the
// synthesizable-subset checker. The component macro knows its own
// marker and checks field types directly; the impl macro cannot see
// the struct, so action-body findings become const assertions
// against the `__CL_SYNTH` constant the component macro emits
// (0 = unmarked, 1 = synth, 2 = blackbox) — the same mechanism as
// the §3 field-class assertions. Alias-hidden forms are the driver
// layer's resolved-type walk.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum SynthKind {
    #[default]
    None,
    Synth,
    Blackbox,
}

impl SynthKind {
    fn code(&self) -> u8 {
        match self {
            SynthKind::None => 0,
            SynthKind::Synth => 1,
            SynthKind::Blackbox => 2,
        }
    }
    fn tokens(&self) -> TokenStream2 {
        match self {
            SynthKind::None => quote!(::ratchet::SynthClass::None),
            SynthKind::Synth => quote!(::ratchet::SynthClass::Synth),
            SynthKind::Blackbox => quote!(::ratchet::SynthClass::Blackbox),
        }
    }
}

/// Type names banned in synth storage/payload/ports: `usize`/`isize`
/// have no width truth (D2), floats have no MVP datapath lowering,
/// `char` is not a hardware type. Allowed elsewhere: index/cast/
/// const positions (`self.data[head as usize]`), const generics, and
/// the family-index parameter (port identity, not data).
const SYNTH_BANNED_TYPES: &[&str] = &["usize", "isize", "f32", "f64", "char"];

fn synth_banned_in(tokens: &TokenStream2) -> Option<String> {
    fn scan(ts: &TokenStream2) -> Option<String> {
        let mut it = ts.clone().into_iter().peekable();
        while let Some(tt) = it.next() {
            match tt {
                proc_macro2::TokenTree::Ident(id) => {
                    let s = id.to_string();
                    // ProbeVal<T> (spec §1 probe payload) is
                    // zero-width/excluded: its inner type is
                    // not synth storage, so usize/float tags
                    // do not trip the ban. Skip the <...> group.
                    if s == "ProbeVal" {
                        if matches!(it.peek(), Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '<') {
                            let mut depth = 0i32;
                            for tt in it.by_ref() {
                                match tt {
                                    proc_macro2::TokenTree::Punct(p) if p.as_char() == '<' => {
                                        depth += 1
                                    }
                                    proc_macro2::TokenTree::Punct(p) if p.as_char() == '>' => {
                                        depth -= 1;
                                        if depth == 0 {
                                            break;
                                        }
                                    }
                                    proc_macro2::TokenTree::Punct(p)
                                        if p.as_char() == '-' =>
                                    {
                                        // `->` inside: the `>` is not
                                        // a generic close.
                                        depth += 1;
                                    }
                                    _ => {}
                                }
                            }
                            continue;
                        }
                    }
                    if SYNTH_BANNED_TYPES.contains(&s.as_str()) {
                        return Some(s);
                    }
                }
                proc_macro2::TokenTree::Group(g) => {
                    if let Some(b) = scan(&g.stream()) {
                        return Some(b);
                    }
                }
                _ => {}
            }
        }
        None
    }
    scan(tokens)
}

fn synth_type_error(comp: &str, what: &str, banned: &str) -> String {
    format!(
        "synth subset (SV P0): `{banned}` in {what} of synth component `{comp}`; \
         usize/isize have no width truth in storage/payload/ports (D2 — use a \
         sized integer or Bits<N>; usize stays legal in index/cast/const \
         positions), floats have no MVP datapath lowering (carry Bits<32>/\
         Bits<64> plus a blackbox FP unit), and char is not a hardware type"
    )
}

/// One div/mod site collected syntactically (D4 cost report).
struct DivModFound {
    op: &'static str, // "Div" | "Mod"
    divisor_const: bool,
    source: String,
}

/// Syntactic findings in one action body+guard.
#[derive(Default)]
struct SynthScan {
    /// Subset violations (become const assertions gated on synth).
    findings: Vec<String>,
    divmod: Vec<DivModFound>,
    /// Non-fatal subset notes for the SV report.
    notes: Vec<String>,
}

fn divisor_is_const(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(_) => true,
        // Const path / const-generic parameter / associated const:
        // a path whose last segment is screaming or a single
        // uppercase letter (const generic `N`).
        Expr::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| {
                let n = s.ident.to_string();
                is_screaming(&n)
                    || (n.len() == 1 && n.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
            })
            .unwrap_or(false),
        Expr::Paren(p) => divisor_is_const(&p.expr),
        Expr::Group(g) => divisor_is_const(&g.expr),
        Expr::Unary(u) => divisor_is_const(&u.expr),
        Expr::Binary(b) => divisor_is_const(&b.left) && divisor_is_const(&b.right),
        Expr::Cast(c) => divisor_is_const(&c.expr),
        _ => false,
    }
}

/// A `while` condition with a statically evident bound: a comparison
/// (`<`, `<=`, `>`, `>=`, `!=`) — countdown and bounded-scan shapes
/// (report §5). `while true`, `while !valid`, and bare `loop` are
/// data-dependent termination and excluded.
fn while_is_bounded(cond: &Expr) -> bool {
    match cond {
        Expr::Binary(b) => matches!(
            b.op,
            syn::BinOp::Lt(_) | syn::BinOp::Le(_) | syn::BinOp::Gt(_)
                | syn::BinOp::Ge(_) | syn::BinOp::Ne(_)
        ),
        Expr::Paren(p) => while_is_bounded(&p.expr),
        Expr::Group(g) => while_is_bounded(&g.expr),
        _ => false,
    }
}

/// A range bound with a statically evident value: a literal, a
/// const / const-generic path (SCREAMING, `Type::CONST`, or a
/// single uppercase letter), or arithmetic/casts over those. A
/// field read (`self.n`), a local, or a call (`batch.len()`) is
/// data-dependent: the emitter unrolls only const ranges and
/// batch drain/as_slice/iter views, so a data-dependent range
/// bound is a named subset exclusion, not a silent truncation.
fn range_bound_is_const(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(_) => true,
        Expr::Path(p) => match p.path.segments.last() {
            Some(seg) => {
                let n = seg.ident.to_string();
                is_screaming(&n)
                    || (n.len() == 1
                        && n.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
                    || (p.path.segments.len() >= 2 && is_capitalized(&n))
            }
            None => false,
        },
        Expr::Paren(p) => range_bound_is_const(&p.expr),
        Expr::Group(g) => range_bound_is_const(&g.expr),
        Expr::Unary(u) => range_bound_is_const(&u.expr),
        Expr::Binary(b) => {
            range_bound_is_const(&b.left) && range_bound_is_const(&b.right)
        }
        Expr::Cast(c) => range_bound_is_const(&c.expr),
        _ => false,
    }
}

struct SynthWalker<'a> {
    method: &'a str,
    scan: SynthScan,
}

impl SynthWalker<'_> {
    fn block(&mut self, block: &syn::Block) {
        for stmt in &block.stmts {
            match stmt {
                syn::Stmt::Local(local) => {
                    if let syn::Pat::Type(pt) = &local.pat {
                        if let Some(b) = synth_banned_in(&pt.ty.to_token_stream()) {
                            if b == "f32" || b == "f64" || b == "char" {
                                self.scan.findings.push(format!(
                                    "`{b}` local in synth action `{}`; floats/char \
                                     have no MVP datapath lowering",
                                    self.method
                                ));
                            }
                        }
                    }
                    if let Some(init) = &local.init {
                        self.expr(&init.expr);
                        if let Some((_, diverge)) = &init.diverge {
                            self.expr(diverge);
                        }
                    }
                }
                syn::Stmt::Item(_) => {}
                syn::Stmt::Expr(e, _) => self.expr(e),
                syn::Stmt::Macro(m) => self.macro_call(&m.mac),
            }
        }
    }

    fn macro_call(&mut self, mac: &syn::Macro) {
        let name = mac
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default();
        if name == "ghost" || name == "probe" {
            // Tier 2 ghost / stateful probe updates are
            // excluded from SV emission; the synth subset scan
            // does not see them.
            return;
        }
        if name == "assert" || name == "debug_assert" {
            // Side-effecting assert (report §5): the call lowers
            // unconditionally at its program point and `ready` is
            // asserted separately; the assertion must never gate
            // the fire. Flagged as a report note, not banned.
            let toks = mac.tokens.to_string();
            if ["try_call", ". call", "consume", ". set", "push"]
                .iter()
                .any(|n| toks.contains(n))
            {
                self.scan.notes.push(
                    "side-effecting assert: interface/pending effect inside \
                     assert! lowers unconditionally at its program point, \
                     ready asserted separately (assertion never gates fire)"
                        .to_string(),
                );
            }
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Try(_) => self.scan.findings.push(format!(
                "`?` in synth action `{}`; `?` is banned in the MVP subset \
                 (D7 — early `return` is allowed; spell the Option/Result \
                 match out)",
                self.method
            )),
            Expr::Loop(_) => self.scan.findings.push(format!(
                "`loop` in synth action `{}`; data-dependent loop termination \
                 is excluded from the subset — use a bounded `while` \
                 comparison or a fixed-range `for` so the loop unrolls",
                self.method
            )),
            Expr::While(w) => {
                if !while_is_bounded(&w.cond) {
                    self.scan.findings.push(format!(
                        "unbounded `while` in synth action `{}`; loop \
                         termination must be statically bounded (comparison \
                         against a constant/limit) so the loop unrolls — \
                         data-dependent waiting is a state machine + counter, \
                         not a loop",
                        self.method
                    ));
                }
                self.expr(&w.cond);
                self.block(&w.body);
            }
            Expr::ForLoop(f) => {
                if let Expr::Range(r) = &*f.expr {
                    let start_ok = r
                        .start
                        .as_deref()
                        .map(range_bound_is_const)
                        .unwrap_or(true);
                    let end_ok = r
                        .end
                        .as_deref()
                        .map(range_bound_is_const)
                        .unwrap_or(false);
                    if !start_ok || !end_ok {
                        self.scan.findings.push(format!(
                            "data-dependent `for` range bound in synth action `{}`; \
                             the loop must unroll statically — spell a const range, \
                             a fixed array, or batch drain/as_slice/iter (live \
                             occupancy rides the packed count, capacity is the \
                             static bound)",
                            self.method
                        ));
                    }
                }
                self.expr(&f.expr);
                self.block(&f.body);
            }
            Expr::Match(m) => {
                self.expr(&m.expr);
                for arm in &m.arms {
                    if arm.guard.is_some() {
                        self.scan.findings.push(format!(
                            "match guard in synth action `{}`; match guards are \
                             restricted in the subset — rewrite as a nested `if` \
                             inside the arm",
                            self.method
                        ));
                    }
                    if let Some((_, guard)) = &arm.guard {
                        self.expr(guard);
                    }
                    self.expr(&arm.body);
                }
            }
            Expr::Binary(b) => {
                let op = match b.op {
                    syn::BinOp::Div(_) | syn::BinOp::DivAssign(_) => Some("Div"),
                    syn::BinOp::Rem(_) | syn::BinOp::RemAssign(_) => Some("Mod"),
                    _ => None,
                };
                if let Some(op) = op {
                    self.scan.divmod.push(DivModFound {
                        op,
                        divisor_const: divisor_is_const(&b.right),
                        source: expr.to_token_stream().to_string(),
                    });
                }
                self.expr(&b.left);
                self.expr(&b.right);
            }
            Expr::MethodCall(c) => {
                let name = c.method.to_string();
                let op = if name.contains("div") {
                    Some("Div")
                } else if name.contains("rem") {
                    Some("Mod")
                } else {
                    None
                };
                if let Some(op) = op {
                    if matches!(
                        name.as_str(),
                        "wrapping_div" | "wrapping_rem" | "checked_div" | "checked_rem"
                            | "saturating_div" | "saturating_rem" | "div_euclid"
                            | "rem_euclid" | "wrapping_div_euclid" | "wrapping_rem_euclid"
                    ) {
                        self.scan.divmod.push(DivModFound {
                            op,
                            divisor_const: c
                                .args
                                .first()
                                .map(divisor_is_const)
                                .unwrap_or(false),
                            source: expr.to_token_stream().to_string(),
                        });
                    }
                }
                // Direct recursion by name (driver call-graph check
                // is the backstop for indirect cycles).
                if name == self.method {
                    if let Expr::Path(p) = &*c.receiver {
                        if p.path.is_ident("self") {
                            self.scan.findings.push(format!(
                                "recursion in synth action `{}`; the subset call \
                                 graph must be acyclic",
                                self.method
                            ));
                        }
                    }
                }
                self.expr(&c.receiver);
                for a in &c.args {
                    self.expr(a);
                }
            }
            Expr::Call(c) => {
                if let Expr::Path(p) = &*c.func {
                    let segs: Vec<String> =
                        p.path.segments.iter().map(|s| s.ident.to_string()).collect();
                    if segs.len() >= 2
                        && segs[segs.len() - 2] == "Self"
                        && segs[segs.len() - 1] == self.method
                    {
                        self.scan.findings.push(format!(
                            "recursion in synth action `{}`; the subset call \
                             graph must be acyclic",
                            self.method
                        ));
                    }
                }
                self.expr(&c.func);
                for a in &c.args {
                    self.expr(a);
                }
            }
            Expr::Lit(l) => {
                if let Lit::Float(_) = l.lit {
                    self.scan.findings.push(format!(
                        "float literal in synth action `{}`; floats have no MVP \
                         datapath lowering (carry Bits<32>/Bits<64> plus a \
                         blackbox FP unit)",
                        self.method
                    ));
                }
            }
            Expr::Macro(m) => self.macro_call(&m.mac),
            Expr::Array(a) => a.elems.iter().for_each(|e| self.expr(e)),
            Expr::Assign(a) => {
                self.expr(&a.left);
                self.expr(&a.right);
            }
            Expr::Await(a) => self.expr(&a.base),
            Expr::Block(b) => self.block(&b.block),
            Expr::Cast(c) => self.expr(&c.expr),
            Expr::Closure(c) => self.expr(&c.body),
            Expr::Const(c) => self.block(&c.block),
            Expr::Field(f) => self.expr(&f.base),
            Expr::Group(g) => self.expr(&g.expr),
            Expr::If(i) => {
                self.expr(&i.cond);
                self.block(&i.then_branch);
                if let Some((_, e)) = &i.else_branch {
                    self.expr(e);
                }
            }
            Expr::Index(i) => {
                self.expr(&i.expr);
                self.expr(&i.index);
            }
            Expr::Let(l) => self.expr(&l.expr),
            Expr::Paren(p) => self.expr(&p.expr),
            Expr::Range(r) => {
                if let Some(e) = &r.start {
                    self.expr(e);
                }
                if let Some(e) = &r.end {
                    self.expr(e);
                }
            }
            Expr::Reference(r) => self.expr(&r.expr),
            Expr::Repeat(r) => {
                self.expr(&r.expr);
                self.expr(&r.len);
            }
            Expr::Return(r) => {
                if let Some(e) = &r.expr {
                    self.expr(e);
                }
            }
            Expr::Struct(st) => {
                for f in &st.fields {
                    self.expr(&f.expr);
                }
                if let Some(rest) = &st.rest {
                    self.expr(rest);
                }
            }
            Expr::TryBlock(t) => self.block(&t.block),
            Expr::Tuple(t) => t.elems.iter().for_each(|e| self.expr(e)),
            Expr::Unary(u) => self.expr(&u.expr),
            Expr::Unsafe(u) => self.block(&u.block),
            _ => {}
        }
    }
}

/// Scan one action body (and guard) for synth-subset findings,
/// div/mod sites, and notes.
fn synth_scan(method: &str, block: &syn::Block, guard: Option<&Expr>) -> SynthScan {
    let mut walker = SynthWalker { method, scan: SynthScan::default() };
    if let Some(g) = guard {
        walker.expr(g);
    }
    walker.block(block);
    walker.scan
}

/// Registration tokens for collected div/mod sites + notes.
fn divmod_tokens(
    component: &str,
    action: &str,
    scan: &SynthScan,
) -> (TokenStream2, TokenStream2) {
    let sites: Vec<TokenStream2> = scan
        .divmod
        .iter()
        .map(|s| {
            let op = format_ident!("{}", s.op);
            let dc = s.divisor_const;
            let source = &s.source;
            quote!(::ratchet::DivModSite {
                component: #component.to_string(),
                action: #action.to_string(),
                op: ::ratchet::DivModOp::#op,
                operand_width: ::std::option::Option::None,
                divisor_const: ::std::option::Option::Some(#dc),
                source: #source.to_string(),
            })
        })
        .collect();
    let notes: Vec<TokenStream2> =
        scan.notes.iter().map(|n| quote!(#n.to_string())).collect();
    (quote!(vec![#(#sites),*]), quote!(vec![#(#notes),*]))
}

/// Normalized type text for shape comparison (whitespace-insensitive).
fn type_key(ty: &Type) -> String {
    ty.to_token_stream()
        .to_string()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// If `ty` is `Next<U>` (any path ending in `Next`), return U.
fn next_inner(ty: &Type) -> Option<Type> {
    if let Type::Path(p) = ty {
        if let Some(seg) = p.path.segments.last() {
            if seg.ident == "Next" {
                if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                    for a in &args.args {
                        if let syn::GenericArgument::Type(t) = a {
                            return Some(t.clone());
                        }
                    }
                }
            }
        }
    }
    None
}


/// Is this `#[pending]` field type `PendingBatch` storage (§1 ruling
/// A) — single, array, or vec of batches? Syntactic, like `Next`
/// pairing: spell the type `PendingBatch<T, N>` (an alias hides the
/// batch from derivation, exactly as it would hide a slot).
fn is_batch_type(ty: &Type) -> bool {
    match ty {
        Type::Array(a) => is_batch_type(&a.elem),
        Type::Path(p) => match p.path.segments.last() {
            Some(seg) if seg.ident == "PendingBatch" => true,
            Some(seg) if seg.ident == "Vec" => match &seg.arguments {
                syn::PathArguments::AngleBracketed(args) => args.args.iter().any(|a| {
                    matches!(a, syn::GenericArgument::Type(t) if is_batch_type(t))
                }),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

/// A `#[state(default = ...)]` expression is evaluated in generated
/// construct/reset code, outside any checked body. Restrict it to
/// value construction: literals, arrays/tuples/struct literals,
/// arithmetic over those, field access on a plain root (`cfg.x`),
/// casts, and const/enum paths. No calls, no macros, no references.
fn is_canon_ctor(func: &Expr) -> bool {
    let Expr::Path(p) = func else { return false };
    let segs: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    match segs.last().map(|s| s.as_str()) {
        Some(last) if last.starts_with("ClTuple")
            && last[7..].parse::<usize>().is_ok() =>
        {
            true
        }
        Some("Some") | Some("Ok") | Some("Err") => {
            segs.len() >= 2
                && matches!(segs[segs.len() - 2].as_str(), "ClOpt" | "ClRes")
        }
        _ => false,
    }
}

/// `ProbeVal::new(..)` / `::default()` / `::from(..)` (any
/// module prefix, turbofish included): probe-payload value
/// construction admitted in state defaults.
fn is_probe_val_ctor(func: &Expr) -> bool {
    let Expr::Path(p) = func else { return false };
    let segs: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    segs.len() >= 2
        && segs[segs.len() - 2] == "ProbeVal"
        && matches!(segs[segs.len() - 1].as_str(), "new" | "default" | "from")
}

fn check_default_expr(expr: &Expr) -> Option<Error> {
    let err = |msg: &str| Some(Error::new_spanned(expr, msg.to_string()));
    match expr {
        Expr::Lit(_) => None,
        Expr::Path(_) => check_path_expr_strict(expr),
        Expr::Array(a) => a.elems.iter().find_map(check_default_expr),
        Expr::Repeat(r) => {
            check_default_expr(&r.expr).or_else(|| check_default_expr(&r.len))
        }
        Expr::Tuple(t) => t.elems.iter().find_map(check_default_expr),
        Expr::Struct(st) => st
            .fields
            .iter()
            .find_map(|f| check_default_expr(&f.expr))
            .or_else(|| st.rest.as_deref().and_then(check_default_expr)),
        Expr::Field(f) => match root_path(expr) {
            Some(segs)
                if segs.len() > 1 || (segs.len() == 1 && is_screaming(&segs[0])) =>
            {
                err("purity (§2): state default reads a static/global path")
            }
            _ => check_default_expr(&f.base),
        },
        Expr::Index(i) => {
            check_default_expr(&i.expr).or_else(|| check_default_expr(&i.index))
        }
        Expr::Unary(u) => check_default_expr(&u.expr),
        Expr::Binary(b) => {
            check_default_expr(&b.left).or_else(|| check_default_expr(&b.right))
        }
        Expr::Cast(c) => check_default_expr(&c.expr),
        Expr::Paren(p) => check_default_expr(&p.expr),
        Expr::Group(g) => check_default_expr(&g.expr),
        // Canonical-layout mode: the frontend rewrites tuple /
        // Some / Ok / Err defaults to ClTupleN / ClOpt::Some /
        // ClRes constructors; those are value construction.
        Expr::Call(c) if canonical_layout() && is_canon_ctor(&c.func) => {
            c.args.iter().find_map(check_default_expr)
        }
        // ProbeVal<T> construction in a state default (spec §1
        // probe payload): `ProbeVal::new(0)`,
        // `[ProbeVal::new(0); N]`, a struct-literal tag field.
        // Value construction like the canonical constructors;
        // the argument is checked by the same rule.
        Expr::Call(c) if is_probe_val_ctor(&c.func) => {
            c.args.iter().find_map(check_default_expr)
        }
        _ => err(
            "purity (§2): state default must be value construction (literal,              array, tuple, struct literal, arithmetic); calls and macros in              defaults run unchecked in generated construct/reset code",
        ),
    }
}

/// Registration probe expression for one field value (§3/§9
/// registration identity): embedded components and subcomponent
/// handles in the field, found by `EmbeddedDispatch` autoref
/// dispatch at the leaf. Containers are peeled syntactically and
/// probed elementwise here, in generated code where the element
/// type is concrete: a generic container impl in the runtime
/// (`EmbeddedProbe<[T; N]>`) cannot dispatch on the abstract
/// element type and silently resolves to the empty fallback, which
/// made container-held handles/embedded components invisible to
/// elaboration. A handle nested inside a plain struct (or behind a
/// container type alias) remains the driver storage walk's job.
fn embedded_probe_tokens(ty: &Type, expr: TokenStream2) -> TokenStream2 {
    match ty {
        Type::Array(a) => {
            let inner = embedded_probe_tokens(&a.elem, quote!(__cl_e));
            quote!({
                let mut __cl_v: ::std::vec::Vec<::ratchet::EmbeddedRef> =
                    ::std::vec::Vec::new();
                for __cl_e in (#expr).iter() {
                    __cl_v.extend(#inner);
                }
                __cl_v
            })
        }
        Type::Tuple(t) => {
            let parts: Vec<TokenStream2> = t
                .elems
                .iter()
                .enumerate()
                .map(|(i, elem)| {
                    let idx = syn::Index::from(i);
                    embedded_probe_tokens(elem, quote!(&(#expr).#idx))
                })
                .collect();
            quote!({
                let mut __cl_v: ::std::vec::Vec<::ratchet::EmbeddedRef> =
                    ::std::vec::Vec::new();
                #(__cl_v.extend(#parts);)*
                __cl_v
            })
        }
        Type::Path(p) => {
            let seg = p.path.segments.last();
            // Canonical tuple: peel elementwise like a tuple.
            if let Some(seg) = seg {
                let ident = seg.ident.to_string();
                if ident.starts_with("ClTuple")
                    && ident[7..].parse::<usize>().is_ok()
                {
                    if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                        let elems: Vec<Type> = args
                            .args
                            .iter()
                            .filter_map(|a| match a {
                                syn::GenericArgument::Type(t) => Some(t.clone()),
                                _ => None,
                            })
                            .collect();
                        let parts: Vec<TokenStream2> = elems
                            .iter()
                            .enumerate()
                            .map(|(i, elem)| {
                                let idx = syn::Index::from(i);
                                embedded_probe_tokens(elem, quote!(&(#expr).#idx))
                            })
                            .collect();
                        return quote!({
                            let mut __cl_v: ::std::vec::Vec<::ratchet::EmbeddedRef> =
                                ::std::vec::Vec::new();
                            #(__cl_v.extend(#parts);)*
                            __cl_v
                        });
                    }
                }
            }
            let container = seg.and_then(|seg| {
                if matches!(
                    seg.ident.to_string().as_str(),
                    "Vec" | "Option" | "ClOpt"
                ) {
                    if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                        for a in &args.args {
                            if let syn::GenericArgument::Type(t) = a {
                                return Some((seg.ident.to_string(), t.clone()));
                            }
                        }
                    }
                }
                None
            });
            match container {
                Some((kind, elem)) if kind == "Vec" => {
                    let inner = embedded_probe_tokens(&elem, quote!(__cl_e));
                    quote!({
                        let mut __cl_v: ::std::vec::Vec<::ratchet::EmbeddedRef> =
                            ::std::vec::Vec::new();
                        for __cl_e in (#expr).iter() {
                            __cl_v.extend(#inner);
                        }
                        __cl_v
                    })
                }
                Some((kind, elem)) => {
                    let inner = embedded_probe_tokens(&elem, quote!(__cl_e));
                    if kind == "ClOpt" {
                        quote!(match #expr {
                            ::ratchet::ClOpt::Some(__cl_e) => #inner,
                            ::ratchet::ClOpt::None => ::std::vec::Vec::new(),
                        })
                    } else {
                        quote!(match #expr {
                            ::std::option::Option::Some(__cl_e) => #inner,
                            ::std::option::Option::None => ::std::vec::Vec::new(),
                        })
                    }
                }
                None => quote!({
                    use ::ratchet::EmbeddedDispatch as _;
                    ::ratchet::EmbeddedProbe(#expr).__cl_embedded()
                }),
            }
        }
        _ => quote!({
            use ::ratchet::EmbeddedDispatch as _;
            ::ratchet::EmbeddedProbe(#expr).__cl_embedded()
        }),
    }
}

fn type_head_name(ty: &Type) -> String {
    match ty {
        Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default(),
        Type::Array(a) => type_head_name(&a.elem),
        _ => String::new(),
    }
}

/// Storage kind an `rw` probe target resolves to (Q7): decides
/// the sample read and the force write the registration emits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProbeTargetKind {
    /// `#[state]` plain `T` (incl. whole-array/struct state).
    State,
    /// `#[state]` `Poison<T>`: sample is `None` while uninit,
    /// force sets init + value.
    Poison,
    /// `#[pending]` `Pending<T>` slot: sample is the payload
    /// while valid (`None` otherwise), force sets valid+payload.
    Pending,
    /// `#[next]` `Next<T>`: sample is the value while valid,
    /// force sets valid+value at end of ONCE.
    Next,
}

struct ProbeTarget {
    field: Ident,
    index: Option<usize>,
    kind: ProbeTargetKind,
    /// As written for snapshot/KDB: `pc`, `regs[3]`.
    display: String,
}

/// Validate one `#[probe(rw, target = ...)]` against the
/// component's fields (Q7): target must be `self.<field>` or
/// `self.<field>[<literal>]` naming a `#[state]` / `#[pending]`
/// slot / `#[next]` field whose payload type is spelled exactly
/// as the probe's `Probe<T>` inner type. Config/plain fields
/// reject (Const/topology storage is not forceable), as do
/// caller/probe fields and `PendingBatch` (occupancy lifecycle
/// has no single-value force in v1).
fn probe_target_of(
    comp: &CompStruct,
    probe_field: &CompField,
    target: &Expr,
) -> syn::Result<ProbeTarget> {
    let bad_place = || {
        Error::new_spanned(
            target,
            "#[probe(rw, ...)] target must be a direct storage place: target = self.<field> or self.<field>[<literal index>] (probe force/release, spec probe Q7)",
        )
    };
    let (field_name, index) = match target {
        Expr::Field(fe) => {
            let syn::Member::Named(member) = &fe.member else {
                return Err(bad_place());
            };
            match &*fe.base {
                Expr::Path(p) if p.path.is_ident("self") => (member.clone(), None),
                _ => return Err(bad_place()),
            }
        }
        Expr::Index(ie) => {
            let idx = match &*ie.index {
                Expr::Lit(l) => match &l.lit {
                    Lit::Int(i) => i.base10_parse::<usize>().map_err(|_| bad_place())?,
                    _ => return Err(bad_place()),
                },
                _ => return Err(bad_place()),
            };
            match &*ie.expr {
                Expr::Field(fe) => {
                    let syn::Member::Named(member) = &fe.member else {
                        return Err(bad_place());
                    };
                    match &*fe.base {
                        Expr::Path(p) if p.path.is_ident("self") => {
                            (member.clone(), Some(idx))
                        }
                        _ => return Err(bad_place()),
                    }
                }
                _ => return Err(bad_place()),
            }
        }
        _ => return Err(bad_place()),
    };
    let Some(tf) = comp.fields.iter().find(|g| g.name == field_name) else {
        return Err(Error::new_spanned(
            target,
            format!(
                "#[probe(rw, ...)] target `self.{field_name}` names no field of {} (probe force/release, spec probe Q7)",
                comp.name
            ),
        ));
    };
    let inner = inner_of(&probe_field.ty, "Probe").expect("probe type checked at parse");
    let elem_ty: Type = match index {
        Some(_) => match &tf.ty {
            Type::Array(a) => (*a.elem).clone(),
            _ => {
                return Err(Error::new_spanned(
                    target,
                    format!(
                        "#[probe(rw, ...)] target `self.{field_name}[..]` indexes a non-array field (probe force/release, spec probe Q7)"
                    ),
                ))
            }
        },
        None => tf.ty.clone(),
    };
    let mismatch = |want: &str| {
        Error::new_spanned(
            target,
            format!(
                "#[probe(rw, ...)] target `self.{field_name}` must have type {want} to match Probe<{}> (spelled exactly; probe force/release, spec probe Q7)",
                inner.to_token_stream()
            ),
        )
    };
    let kind = match tf.class {
        FieldClassKind::State => {
            if type_key(&elem_ty) == type_key(&inner) {
                ProbeTargetKind::State
            } else if inner_of(&elem_ty, "Poison")
                .map(|t| type_key(&t) == type_key(&inner))
                .unwrap_or(false)
            {
                ProbeTargetKind::Poison
            } else {
                return Err(mismatch(&format!(
                    "{} or Poison<{}>",
                    inner.to_token_stream(),
                    inner.to_token_stream()
                )));
            }
        }
        FieldClassKind::Pending => {
            if inner_of(&elem_ty, "PendingBatch").is_some() {
                return Err(Error::new_spanned(
                    target,
                    format!(
                        "#[probe(rw, ...)] target `self.{field_name}` is a PendingBatch: batch occupancy has no single-value force in v1; force a Pending<T> slot or state field instead (probe force/release, spec probe Q7)"
                    ),
                ));
            }
            if inner_of(&elem_ty, "Pending")
                .map(|t| type_key(&t) == type_key(&inner))
                .unwrap_or(false)
            {
                ProbeTargetKind::Pending
            } else {
                return Err(mismatch(&format!(
                    "Pending<{}>",
                    inner.to_token_stream()
                )));
            }
        }
        FieldClassKind::Next => {
            if inner_of(&elem_ty, "Next")
                .map(|t| type_key(&t) == type_key(&inner))
                .unwrap_or(false)
            {
                ProbeTargetKind::Next
            } else {
                return Err(mismatch(&format!(
                    "Next<{}>",
                    inner.to_token_stream()
                )));
            }
        }
        FieldClassKind::Plain => {
            return Err(Error::new_spanned(
                target,
                format!(
                    "#[probe(rw, ...)] target `self.{field_name}` is a plain (config) field: config storage feeds Const/topology and is not forceable; target a #[state], #[pending] slot, or #[next] field (probe force/release, spec probe Q7)"
                ),
            ));
        }
        FieldClassKind::Caller | FieldClassKind::Probe | FieldClassKind::Ghost => {
            return Err(Error::new_spanned(
                target,
                format!(
                    "#[probe(rw, ...)] target `self.{field_name}` is not storage: target a #[state], #[pending] slot, or #[next] field (probe force/release, spec probe Q7)"
                ),
            ));
        }
    };
    let display = match index {
        Some(i) => format!("{field_name}[{i}]"),
        None => field_name.to_string(),
    };
    Ok(ProbeTarget {
        field: field_name,
        index,
        kind,
        display,
    })
}

pub fn expand_component(comp: &CompStruct) -> syn::Result<TokenStream2> {
    check_attrs(&comp.attrs)?;
    for f in &comp.fields {
        check_attrs(&f.attrs)?;
        // Cfg struct retired (v0.22): `cfg.<field>` in type/default
        // position is a named error pointing at const generics.
        // Parameterization is const generics individually plus
        // plain config fields for enum/table/value config.
        let mut toks = f.ty.to_token_stream().to_string();
        if let Some(def) = &f.default {
            toks.push(' ');
            toks.push_str(&def.to_token_stream().to_string());
        }
        if toks.contains("cfg .") {
            return Err(Error::new_spanned(
                &f.name,
                format!(
                    "`cfg.` in type position on field `{}`: the cfg struct is retired (spec \u{00a7}1, v0.22) \u{2014} size types with a const generic parameter instead (`Bits<WIDTH>`, `[T; DEPTH]`, `PendingBatch<T, CAP>`), dispatch a runtime value over a declared set with `ratchet::specialize!`, and keep enum/table/value config in plain config fields",
                    f.name
                ),
            ));
        }
    }
    let probe_targets = probe_targets_of(comp)?;
    let name = &comp.name;
    let vis = &comp.vis;
    let attrs = &comp.attrs;
    let (impl_generics, ty_generics, where_clause) = comp.generics.split_for_impl();

    let next_pair = next_pairs(comp)?;

    // Interior-mutability ban on classified payloads (§2), dispatch /
    // function-value / raw-pointer ban on every field, and checked
    // default expressions.
    for f in &comp.fields {
        if type_has_dispatch(&f.ty) {
            return Err(Error::new_spanned(
                &f.name,
                format!(
                    "purity (§2): field `{}` has a dyn/fn-pointer/impl-Trait/raw-pointer                      type; dispatch and function values are unchecked code channels",
                    f.name
                ),
            ));
        }
        if matches!(
            f.class,
            FieldClassKind::State
                | FieldClassKind::Pending
                | FieldClassKind::Next
                | FieldClassKind::Ghost
        ) {
            if let Some(b) = banned_type_in(&f.ty.to_token_stream()) {
                return Err(Error::new_spanned(
                    &f.name,
                    format!(
                        "interior-mutability type `{b}` in classified field `{}`: \
                         state/pending/next payloads are plain data (§2 purity ruling)",
                        f.name
                    ),
                ));
            }
        }
        // Interface-only access (§3), definition site: wiring types
        // are construct-time only. A handle/interface may be held in
        // a plain hierarchy-link field (CompHandle/MethodRef) or a
        // #[caller] field (Caller); it is never state, pending/next
        // payload, or a caller interface's argument/return type —
        // wiring is not data an action can pass around. A plain
        // Caller field is never registered, so it can never be a
        // legal interface: spell it #[caller]. (Alias-hidden forms
        // are caught by the driver storage walk / elaboration.)
        let wiring = handle_types_in(&f.ty.to_token_stream());
        if !wiring.is_empty() {
            let bad = match f.class {
                FieldClassKind::Caller => wiring
                    .iter()
                    .any(|w| w == "CompHandle" || w == "MethodRef"),
                FieldClassKind::Plain => wiring.iter().any(|w| w == "Caller" || w == "ContractCaller" || w == "LatencyCaller"),
                FieldClassKind::State
                | FieldClassKind::Pending
                | FieldClassKind::Next
                | FieldClassKind::Probe
                | FieldClassKind::Ghost => true,
            };
            if bad {
                return Err(Error::new_spanned(
                    &f.name,
                    format!(
                        "interface-only access (§3): field `{}` holds wiring type \
                         `{}` where it cannot be an interface; subcomponent handles \
                         live in plain hierarchy-link fields, caller interfaces in \
                         #[caller] fields, and neither is state or message payload — \
                         reach the child through a #[caller] interface \
                         (call/try_call/rdy), with a query #[callee] for observability",
                        f.name,
                        wiring.join("/")
                    ),
                ));
            }
        }
        // Synth subset (SV P0, D1/D2): banned type names in storage,
        // payload, config, and caller port types of a synth/blackbox
        // component. Plain handle fields are hierarchy links, not
        // data, and are exempt (their generic argument names the
        // child component). Alias-hidden forms are the driver's
        // resolved-type walk.
        if comp.synth != SynthKind::None {
            let exempt = (f.class == FieldClassKind::Plain
                && !handle_types_in(&f.ty.to_token_stream()).is_empty())
                || f.class == FieldClassKind::Probe
                || f.class == FieldClassKind::Ghost;
            if !exempt {
                if let Some(b) = synth_banned_in(&f.ty.to_token_stream()) {
                    return Err(Error::new_spanned(
                        &f.name,
                        synth_type_error(
                            &comp.name.to_string(),
                            &format!("field `{}`", f.name),
                            &b,
                        ),
                    ));
                }
            }
        }
        if let Some(d) = &f.default {
            if let Some(e) = check_default_expr(d) {
                return Err(e);
            }
            if let Some(b) = banned_type_in(&d.to_token_stream()) {
                return Err(Error::new_spanned(
                    &f.name,
                    format!(
                        "purity (§2): interior-mutability type `{b}` in default of field `{}`",
                        f.name
                    ),
                ));
            }
        }
        if let Some(d) = f.probe.as_ref().and_then(|pa| pa.default.as_ref()) {
            if let Some(e) = check_default_expr(d) {
                return Err(e);
            }
            if let Some(b) = banned_type_in(&d.to_token_stream()) {
                return Err(Error::new_spanned(
                    &f.name,
                    format!(
                        "purity (§2): interior-mutability type `{b}` in default of \
                         stateful probe field `{}`",
                        f.name
                    ),
                ));
            }
        }
    }

    // Validate defaults.
    for f in &comp.fields {
        match f.class {
            FieldClassKind::State => {
                if f.default.is_none() && !f.uninit {
                    return Err(Error::new_spanned(
                        &f.name,
                        "#[state] field requires a default value or `= uninit` (§1: the default is the reset value)",
                    ));
                }
                if f.uninit && !type_contains(&f.ty, "Poison") {
                    return Err(Error::new_spanned(
                        &f.name,
                        "`= uninit` state must have type Poison<T> (or [Poison<T>; N]) so reads before write fault as poison (§1)",
                    ));
                }
            }
            FieldClassKind::Ghost => {
                if f.default.is_none() || f.uninit {
                    return Err(Error::new_spanned(
                        &f.name,
                        "#[ghost] field requires default = expr (Tier 2 ghost state: the default is the ghost init value; uninit ghost state has no meaning)",
                    ));
                }
            }
            _ => {
                if f.default.is_some() || f.uninit {
                    return Err(Error::new_spanned(
                        &f.name,
                        "only #[state]/#[ghost] fields carry defaults (§1); #[probe] fields carry layer + expr/target in the attribute, and a stateful probe its default as #[probe(state, layer = \"...\", default = expr)]",
                    ));
                }
            }
        }
    }

    let field_defs: Vec<TokenStream2> = comp
        .fields
        .iter()
        .map(|f| {
            let f_attrs = &f.attrs;
            let f_vis = &f.vis;
            let f_name = &f.name;
            let f_ty = &f.ty;
            // Driver markers (compiler/ratchet-driver): inert unless
            // the crate is compiled with `--cfg ratchet_driver`, in
            // which case the rustc driver identifies components and
            // field classes by these tool attributes after expansion.
            let class_name = if f.probe.as_ref().is_some_and(|pa| pa.state) {
                "probe_state"
            } else {
                field_class_name(f.class)
            };
            let marker = format_ident!("field_{}", class_name);
            quote!(
                #(#f_attrs)*
                #[cfg_attr(ratchet_driver, ratchet_cl::#marker)]
                #f_vis #f_name: #f_ty
            )
        })
        .collect();

    let plain_fields: Vec<&CompField> = comp
        .fields
        .iter()
        .filter(|f| f.class == FieldClassKind::Plain)
        .collect();
    let plain_params: Vec<TokenStream2> = plain_fields
        .iter()
        .map(|f| {
            let n = &f.name;
            let t = &f.ty;
            quote!(#n: #t)
        })
        .collect();

    let init_expr = |f: &CompField| -> TokenStream2 {
        let shape = shape_of(&f.ty);
        match f.class {
            FieldClassKind::State => {
                if f.uninit {
                    match shape {
                        ShapeKind::Single => quote!(::ratchet::Poison::uninit()),
                        ShapeKind::Array => {
                            quote!(::std::array::from_fn(|_| ::ratchet::Poison::uninit()))
                        }
                        ShapeKind::Vec => quote!(::std::vec::Vec::new()),
                    }
                } else {
                    let d = f.default.as_ref().unwrap();
                    quote!(#d)
                }
            }
            FieldClassKind::Pending => {
                // Batch fields construct empty (§1 ruling A); reset
                // and end-of-COMMIT hooks dispatch on the type's own
                // __cl_invalidate / __cl_clear_consumed (the latter a
                // no-op: entries persist until drained).
                let ctor = if is_batch_type(&f.ty) {
                    quote!(::ratchet::PendingBatch::new())
                } else {
                    quote!(::ratchet::Pending::new())
                };
                match shape {
                    ShapeKind::Single => ctor,
                    ShapeKind::Array => {
                        quote!(::std::array::from_fn(|_| #ctor))
                    }
                    ShapeKind::Vec => quote!(::std::vec::Vec::new()),
                }
            }
            FieldClassKind::Next => match shape {
                ShapeKind::Single => quote!(::ratchet::Next::new()),
                ShapeKind::Array => quote!(::std::array::from_fn(|_| ::ratchet::Next::new())),
                ShapeKind::Vec => quote!(::std::vec::Vec::new()),
            },
            FieldClassKind::Caller => {
                // Contract-typed caller (§3 API/impl, Q3) constructs
                // through its own unbound(); signature Caller as before.
                let ctor = match caller_kind_of(&f.ty, shape) {
                    "latency" => quote!(::ratchet::LatencyCaller::unbound()),
                    "contract" => quote!(::ratchet::ContractCaller::unbound()),
                    _ => quote!(::ratchet::Caller::unbound()),
                };
                match shape {
                    ShapeKind::Single => ctor,
                    ShapeKind::Array => {
                        quote!(::std::array::from_fn(|_| #ctor))
                    }
                    ShapeKind::Vec => quote!(::std::vec::Vec::new()),
                }
            }
            FieldClassKind::Plain => {
                let n = &f.name;
                quote!(#n)
            }
            FieldClassKind::Probe => match &f.probe {
                Some(pa) if pa.state => {
                    let d = pa.default.as_ref().expect("state probe default checked");
                    quote!(::ratchet::ProbeState::__cl_new(#d))
                }
                _ => quote!(::ratchet::Probe::__cl_new()),
            },
            FieldClassKind::Ghost => {
                let d = f.default.as_ref().unwrap();
                quote!(#d)
            }
        }
    };
    let inits: Vec<TokenStream2> = comp
        .fields
        .iter()
        .map(|f| {
            let n = &f.name;
            let e = init_expr(f);
            quote!(#n: #e)
        })
        .collect();

    // Reset body.
    let plain_binds: Vec<TokenStream2> = plain_fields
        .iter()
        .map(|f| {
            let n = &f.name;
            quote!(#[allow(unused_variables)] let #n = &self.#n;)
        })
        .collect();
    let mut reset_stmts: Vec<TokenStream2> = Vec::new();
    for f in &comp.fields {
        let n = &f.name;
        let shape = shape_of(&f.ty);
        match f.class {
            FieldClassKind::State => {
                if f.uninit {
                    match shape {
                        ShapeKind::Single => {
                            reset_stmts.push(quote!(self.#n.__cl_clear();))
                        }
                        ShapeKind::Array | ShapeKind::Vec => reset_stmts
                            .push(quote!(for e in self.#n.iter_mut() { e.__cl_clear(); })),
                    }
                } else {
                    let d = f.default.as_ref().unwrap();
                    reset_stmts.push(quote!(self.#n = #d;));
                }
            }
            FieldClassKind::Pending => match shape {
                ShapeKind::Single => reset_stmts.push(quote!(self.#n.__cl_invalidate();)),
                ShapeKind::Array | ShapeKind::Vec => reset_stmts
                    .push(quote!(for e in self.#n.iter_mut() { e.__cl_invalidate(); })),
            },
            FieldClassKind::Next => match shape {
                ShapeKind::Single => reset_stmts.push(quote!(self.#n.__cl_invalidate();)),
                ShapeKind::Array | ShapeKind::Vec => {
                    reset_stmts.push(quote!(for e in self.#n.iter_mut() { e.__cl_invalidate(); }))
                }
            },
            FieldClassKind::Ghost => {
                // Ghost state resets with the design: history
                // restarts at the declared init value.
                let d = f.default.as_ref().unwrap();
                reset_stmts.push(quote!(self.#n = #d;));
            }
            FieldClassKind::Probe => {
                // Stateful probe resets with the design: the
                // accumulator restarts at its declared default,
                // unconditionally (a disabled layer skips
                // updates, not reinitialization).
                if let Some(pa) = &f.probe {
                    if pa.state {
                        let d = pa.default.as_ref().expect("state probe default");
                        reset_stmts.push(quote!(self.#n.__cl_reset_to(#d);));
                    }
                }
            }
            _ => {}
        }
    }

    // Auto-commit pairs (validated above): Next<T> -> T (incl. array
    // state), [Next<T>; N] -> [T; N] elementwise.
    let mut auto_stmts: Vec<TokenStream2> = Vec::new();
    for f in &comp.fields {
        if f.class != FieldClassKind::Next {
            continue;
        }
        let Some(base) = next_pair.get(&f.name.to_string()) else {
            continue;
        };
        let n = &f.name;
        let base_ident = format_ident!("{}", base);
        if next_inner(&f.ty).is_some() {
            auto_stmts.push(quote!(
                if self.#n.valid() {
                    self.#base_ident = self.#n.peek();
                }
            ));
        } else {
            auto_stmts.push(quote!(
                for (dst, src) in self.#base_ident.iter_mut().zip(self.#n.iter()) {
                    if src.valid() {
                        *dst = src.peek();
                    }
                }
            ));
        }
    }

    // Clear body (end of COMMIT).
    let mut clear_stmts: Vec<TokenStream2> = Vec::new();
    for f in &comp.fields {
        let n = &f.name;
        let shape = shape_of(&f.ty);
        match f.class {
            FieldClassKind::Pending => match shape {
                ShapeKind::Single => clear_stmts.push(quote!(self.#n.__cl_clear_consumed();)),
                ShapeKind::Array | ShapeKind::Vec => clear_stmts
                    .push(quote!(for e in self.#n.iter_mut() { e.__cl_clear_consumed(); })),
            },
            FieldClassKind::Next => match shape {
                ShapeKind::Single => clear_stmts.push(quote!(self.#n.__cl_clear();)),
                ShapeKind::Array | ShapeKind::Vec => {
                    clear_stmts.push(quote!(for e in self.#n.iter_mut() { e.__cl_clear(); }))
                }
            },
            _ => {}
        }
    }

    // Registration: field table + caller fields.
    let field_infos: Vec<TokenStream2> = comp
        .fields
        .iter()
        .map(|f| {
            let fname = f.name.to_string();
            let class = match f.class {
                FieldClassKind::State => quote!(::ratchet::FieldClass::State),
                FieldClassKind::Pending => quote!(::ratchet::FieldClass::Pending),
                FieldClassKind::Next => quote!(::ratchet::FieldClass::Next),
                FieldClassKind::Caller => quote!(::ratchet::FieldClass::Caller),
                FieldClassKind::Plain => quote!(::ratchet::FieldClass::Plain),
                FieldClassKind::Probe => quote!(::ratchet::FieldClass::Probe),
                FieldClassKind::Ghost => quote!(::ratchet::FieldClass::Ghost),
            };
            let fvis = match f.field_vis {
                Some(v) => {
                    let vt = v.tokens();
                    quote!(::std::option::Option::Some(#vt))
                }
                None => quote!(::std::option::Option::None),
            };
            let n = &f.name;
            let shape = match shape_of(&f.ty) {
                ShapeKind::Single => quote!(::ratchet::Shape::Single),
                ShapeKind::Array => quote!(::ratchet::Shape::Array(rc.borrow().#n.len())),
                ShapeKind::Vec => quote!(::ratchet::Shape::Vec(rc.borrow().#n.len())),
            };
            let paired = if f.class == FieldClassKind::Next {
                match next_pair.get(&f.name.to_string()) {
                    Some(base) => quote!(::std::option::Option::Some(#base.to_string())),
                    None => quote!(::std::option::Option::None),
                }
            } else {
                quote!(::std::option::Option::None)
            };
            let batch = f.class == FieldClassKind::Pending && is_batch_type(&f.ty);
            let probe_layer = match &f.probe {
                Some(pa) => {
                    let layer = &pa.layer;
                    quote!(::std::option::Option::Some(#layer.to_string()))
                }
                None => quote!(::std::option::Option::None),
            };
            let probe_target = match probe_targets.get(&f.name.to_string()) {
                Some(t) => {
                    let d = &t.display;
                    quote!(::std::option::Option::Some(#d.to_string()))
                }
                None => quote!(::std::option::Option::None),
            };
            let probe_state = f.probe.as_ref().is_some_and(|pa| pa.state);
            let fty = &f.ty;
            let probe = embedded_probe_tokens(&f.ty, quote!(&rc.borrow().#n));
            quote!({
                let __cl_embedded = #probe;
                ::ratchet::FieldInfo {
                    name: #fname.to_string(),
                    class: #class,
                    vis: #fvis,
                    shape: #shape,
                    paired_state: #paired,
                    batch: #batch,
                    handle: !__cl_embedded.is_empty(),
                    embedded: __cl_embedded,
                    layout: { use ::ratchet::sv::LayoutDispatch as _; ::ratchet::sv::LayoutProbe::<#fty>::new().__cl_layout() },
                    probe_layer: #probe_layer,
                    probe_target: #probe_target,
                    probe_state: #probe_state,
                }
            })
        })
        .collect();

    let mut caller_regs: Vec<TokenStream2> = Vec::new();
    for f in &comp.fields {
        if f.class != FieldClassKind::Caller {
            continue;
        }
        let n = &f.name;
        let fname = f.name.to_string();
        let contract = caller_kind_of(&f.ty, shape_of(&f.ty)) != "caller";
        match shape_of(&f.ty) {
            ShapeKind::Single => {
                let cell = if contract {
                    quote!(rc.borrow().#n.inner.inner.clone())
                } else {
                    quote!(rc.borrow().#n.inner.clone())
                };
                caller_regs.push(quote!(
                    reg.caller_field(
                        comp,
                        #fname,
                        ::std::option::Option::None,
                        #cell as ::std::rc::Rc<dyn ::ratchet::CallerState>,
                    );
                ))
            }
            ShapeKind::Array | ShapeKind::Vec => {
                let cell = if contract {
                    quote!(c.inner.inner.clone())
                } else {
                    quote!(c.inner.clone())
                };
                caller_regs.push(quote!(
                    for (i, c) in rc.borrow().#n.iter().enumerate() {
                        reg.caller_field(
                            comp,
                            #fname,
                            ::std::option::Option::Some(i),
                            #cell as ::std::rc::Rc<dyn ::ratchet::CallerState>,
                        );
                    }
                ))
            }
        }
    }

    // Probe registration (§1 probe layers): one registry entry
    // per #[probe] field. The evaluator method is marked
    // action_probe for the driver (checked code: probe reads
    // inside the expr itself reject, synth subset applies); the
    // sampling closure is unmarked glue that stores the result.
    // An rw probe (Q7) evaluates its storage target as
    // Option<T> (None while a slot/next is invalid or Poison is
    // uninit) and registers an apply closure writing the held
    // force value into the target. A stateful probe registers
    // no evaluator and no sampling closure: the accumulator
    // value is maintained by probe!(..) updates, and its
    // field layer cell is shared with the registry so
    // Sim::set_layer gates those updates.
    let trace_bound_probe = trace_bound_params(&comp.generics);
    let mut probe_regs: Vec<TokenStream2> = Vec::new();
    let mut probe_methods: Vec<TokenStream2> = Vec::new();
    for f in &comp.fields {
        let Some(pa) = &f.probe else { continue };
        let layer = &pa.layer;
        let n = &f.name;
        let fname = f.name.to_string();
        if pa.state {
            let inner =
                inner_of(&f.ty, "ProbeState").expect("probe type checked at parse");
            let path = quote!(path);
            let out = quote!(out);
            let describe = describe_dispatch(&inner, &trace_bound_probe, &path, &out);
            probe_regs.push(quote!({
                let rc_cell = rc.clone();
                let rc_layer = rc.clone();
                reg.probe(
                    comp,
                    #fname,
                    #layer,
                    ::std::rc::Rc::new(|| {}),
                    rc_cell.borrow().#n.__cl_cell()
                        as ::std::rc::Rc<dyn ::std::any::Any>,
                    ::std::any::type_name::<#inner>().to_string(),
                    ::std::rc::Rc::new(
                        move |path: &mut ::std::vec::Vec<::std::string::String>,
                              out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>| {
                            #describe
                        },
                    ),
                    ::std::option::Option::None,
                    ::std::option::Option::None,
                    false,
                    ::std::rc::Rc::new(::ratchet::ProbeCell::<#inner>::new())
                        as ::std::rc::Rc<dyn ::std::any::Any>,
                    ::std::rc::Rc::new(|| false),
                    ::std::rc::Rc::new(|| {}),
                    true,
                    ::std::option::Option::Some(
                        rc_layer.borrow().#n.__cl_layer_cell(),
                    ),
                );
            }));
            continue;
        }
        let inner = inner_of(&f.ty, "Probe").expect("probe type checked at parse");
        let eval_name = format_ident!("__cl_probe_{}", fname.trim_start_matches("r#"));
        let target = probe_targets.get(&fname);
        let (sample_store, target_arg, apply_arg, apply_at_end) = match target {
            None => {
                let expr = pa.expr.as_ref().expect("read probe expr");
                probe_methods.push(quote!(
                    #[doc(hidden)]
                    #[cfg_attr(ratchet_driver, ratchet_cl::action_probe)]
                    pub fn #eval_name(&self) -> #inner {
                        #expr
                    }
                ));
                (
                    quote!(__cl_store(__cl_v)),
                    quote!(::std::option::Option::None),
                    quote!(::std::option::Option::None),
                    false,
                )
            }
            Some(t) => {
                let tf = &t.field;
                let place = match t.index {
                    Some(i) => quote!(self.#tf[#i]),
                    None => quote!(self.#tf),
                };
                let read = match t.kind {
                    ProbeTargetKind::State => quote!(::std::option::Option::Some(#place)),
                    ProbeTargetKind::Poison => quote!(
                        if #place.is_init() {
                            ::std::option::Option::Some(#place.get())
                        } else {
                            ::std::option::Option::None
                        }
                    ),
                    ProbeTargetKind::Pending | ProbeTargetKind::Next => quote!(
                        if #place.valid() {
                            ::std::option::Option::Some(#place.peek())
                        } else {
                            ::std::option::Option::None
                        }
                    ),
                };
                probe_methods.push(quote!(
                    #[doc(hidden)]
                    #[cfg_attr(ratchet_driver, ratchet_cl::action_probe)]
                    pub fn #eval_name(&self) -> ::std::option::Option<#inner> {
                        #read
                    }
                ));
                let write_place = match t.index {
                    Some(i) => quote!(rc_apply.borrow_mut().#tf[#i]),
                    None => quote!(rc_apply.borrow_mut().#tf),
                };
                let write = match t.kind {
                    ProbeTargetKind::State => quote!(#write_place = __cl_v;),
                    ProbeTargetKind::Poison => quote!(#write_place.set(__cl_v);),
                    ProbeTargetKind::Pending => {
                        quote!(#write_place.__cl_force_set(__cl_v);)
                    }
                    ProbeTargetKind::Next => quote!(#write_place.set(__cl_v);),
                };
                let display = &t.display;
                (
                    quote!(__cl_store_opt(__cl_v)),
                    quote!(::std::option::Option::Some(#display.to_string())),
                    quote!(::std::option::Option::Some({
                        let rc_apply = rc.clone();
                        ::std::rc::Rc::new(move || {
                            let __cl_f = rc_apply.borrow().#n.forced();
                            if let ::std::option::Option::Some(__cl_v) = __cl_f {
                                #write
                            }
                        }) as ::std::rc::Rc<dyn ::std::ops::Fn()>
                    })),
                    t.kind == ProbeTargetKind::Next,
                )
            }
        };
        let path = quote!(path);
        let out = quote!(out);
        let describe = describe_dispatch(&inner, &trace_bound_probe, &path, &out);
        probe_regs.push(quote!({
            let rc_probe = rc.clone();
            let rc_cell = rc.clone();
            let rc_forced = rc.clone();
            let rc_is = rc.clone();
            let rc_clear = rc.clone();
            reg.probe(
                comp,
                #fname,
                #layer,
                ::std::rc::Rc::new(move || {
                    let __cl_v = rc_probe.borrow().#eval_name();
                    rc_probe.borrow().#n.#sample_store;
                }),
                rc_cell.borrow().#n.__cl_cell()
                    as ::std::rc::Rc<dyn ::std::any::Any>,
                ::std::any::type_name::<#inner>().to_string(),
                ::std::rc::Rc::new(
                    move |path: &mut ::std::vec::Vec<::std::string::String>,
                          out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>| {
                        #describe
                    },
                ),
                #target_arg,
                #apply_arg,
                #apply_at_end,
                rc_forced.borrow().#n.__cl_forced_cell()
                    as ::std::rc::Rc<dyn ::std::any::Any>,
                ::std::rc::Rc::new(move || rc_is.borrow().#n.forced().is_some()),
                ::std::rc::Rc::new(move || {
                    rc_clear.borrow().#n.__cl_forced_cell().set(None)
                }),
                false,
                ::std::option::Option::None,
            );
        }));
    }

    // Waveform-trace metadata per field (§9.1).
    let trace_bound = trace_bound_params(&comp.generics);
    let trace_fields: Vec<TokenStream2> = comp
        .fields
        .iter()
        .filter_map(|f| field_trace_tokens(f, &trace_bound))
        .collect();

    // Per-field class constants for the §3 interface-only check in
    // #[cl_impl] (which cannot see this struct): 0 state, 1 pending,
    // 2 next, 3 caller, 4 plain own field, 5 plain field whose type
    // spells a subcomponent handle / method reference (directly, in
    // a container, or nested in a spelled generic argument),
    // 6 probe field, 7 ghost field, 8 stateful probe field. Action
    // touches assert against these at compile time; alias-hidden and
    // plain-struct-nested handles are the driver/elaboration
    // backstops' resolved-type checks.
    let field_class_consts: Vec<TokenStream2> = comp
        .fields
        .iter()
        .map(|f| {
            let code: u8 = match f.class {
                FieldClassKind::State => 0,
                FieldClassKind::Pending => 1,
                FieldClassKind::Next => 2,
                FieldClassKind::Caller => 3,
                FieldClassKind::Plain => {
                    if handle_types_in(&f.ty.to_token_stream()).is_empty() {
                        4
                    } else {
                        5
                    }
                }
                FieldClassKind::Probe => {
                    if f.probe.as_ref().is_some_and(|pa| pa.state) {
                        8
                    } else {
                        6
                    }
                }
                FieldClassKind::Ghost => 7,
            };
            let cname = format_ident!(
                "__CL_FIELD_CLASS_{}",
                f.name.to_string().trim_start_matches("r#")
            );
            quote!(
                #[doc(hidden)]
                pub const #cname: u8 = #code;
            )
        })
        .collect();

    let comp_name = name.to_string();
    let synth_code = comp.synth.code();
    let synth_tokens = comp.synth.tokens();
    let synth_marker: TokenStream2 = match comp.synth {
        SynthKind::Synth => quote!(#[cfg_attr(ratchet_driver, ratchet_cl::synth)]),
        SynthKind::Blackbox => quote!(#[cfg_attr(ratchet_driver, ratchet_cl::blackbox)]),
        SynthKind::None => quote!(),
    };
    // Generated `cfg_<field>()` Const<T> accessors for plain
    // (config) fields (§1): the config mint. Plain fields are
    // frozen after construct (plain writes in actions are phase
    // violations), so the minted value is an elaboration constant.
    let generic_params: Vec<String> = comp
        .generics
        .params
        .iter()
        .filter_map(|p| match p {
            syn::GenericParam::Type(t) => Some(t.ident.to_string()),
            _ => None,
        })
        .collect();
    let mut cfg_accessors: Vec<TokenStream2> = Vec::new();
    for f in comp
        .fields
        .iter()
        .filter(|f| f.class == FieldClassKind::Plain)
    {
        let classification = const_accessor_copy(&f.ty, &generic_params);
        if f.const_cfg && const_cfg_never(&f.ty) {
            return Err(Error::new(
                f.name.span(),
                "#[const_cfg] on a heap/wiring/storage field: Const<T> config values are Copy data minted from plain (config) fields; handles, caller interfaces, and slots are wiring, not config (spec §1)",
            ));
        }
        if classification.is_none() && !f.const_cfg {
            continue;
        }
        let fname = &f.name;
        let fty = &f.ty;
        let accessor = format_ident!(
            "cfg_{}",
            fname.to_string().trim_start_matches("r#")
        );
        let (ret_ty, body) = if is_const_type(fty) {
            (quote!(#fty), quote!(self.#fname))
        } else {
            (
                quote!(::ratchet::Const<#fty>),
                quote!(::ratchet::Const::__cl_mint(self.#fname)),
            )
        };
        // A deferring bound only where a generic parameter makes
        // it defer; #[const_cfg] on a concrete named type is the
        // author's Copy assertion, checked by rustc in the body.
        let bound = if classification == Some(false) {
            quote!(where #fty: ::std::marker::Copy)
        } else {
            quote!()
        };
        cfg_accessors.push(quote!(
            /// Elaboration-constant read of this config field
            /// as `Const<T>` (spec §1): non-touching in the
            /// derived summary; extract with `.get()`.
            pub fn #accessor(&self) -> #ret_ty #bound {
                #body
            }
        ));
    }
    let interface_regs: Vec<TokenStream2> = comp
        .implements
        .iter()
        .map(|ifc| {
            quote!(
                reg.interfaces(comp, <Self as #ifc>::__cl_contracts());
            )
        })
        .collect();
    let gen_decl: TokenStream2 = if comp.generics.params.is_empty() {
        quote!()
    } else {
        let params = &comp.generics.params;
        quote!(<#params>)
    };
    Ok(quote!(
        #(#attrs)*
        #[cfg_attr(ratchet_driver, ratchet_cl::component)]
        #synth_marker
        #vis struct #name #gen_decl #where_clause {
            #(#field_defs,)*
        }

        impl #impl_generics #name #ty_generics #where_clause {
            #(#field_class_consts)*

            /// Synthesis class (SV P0, D1/D8): 0 unmarked, 1 synth,
            /// 2 blackbox. `#[cl_impl]` subset findings assert
            /// against this; it cannot see the struct.
            #[doc(hidden)]
            pub const __CL_SYNTH: u8 = #synth_code;

            /// Construct with classified fields initialized (state =
            /// defaults, pending invalid, next clear, caller unbound);
            /// plain fields are parameters. Bind caller fields and size
            /// vec fields in `construct` before registration.
            pub fn cl_new(#(#plain_params),*) -> Self {
                Self { #(#inits,)* }
            }

            #(#cfg_accessors)*
            #(#probe_methods)*

            #[doc(hidden)]
            pub fn __cl_reset(&mut self) {
                #(#plain_binds)*
                #(#reset_stmts)*
            }

            #[doc(hidden)]
            pub fn __cl_auto_commit(&mut self) {
                #(#auto_stmts)*
            }

            #[doc(hidden)]
            pub fn __cl_clear(&mut self) {
                #(#clear_stmts)*
            }
        }

        impl #impl_generics ::ratchet::ClComponent for #name #ty_generics #where_clause {
            fn cl_register(
                rc: ::std::rc::Rc<::std::cell::RefCell<Self>>,
                reg: &mut ::ratchet::Registrar,
            ) -> usize {
                let fields = vec![#(#field_infos),*];
                let rc_reset = rc.clone();
                let rc_ac = rc.clone();
                let rc_clear = rc.clone();
                let comp = reg.comp(
                    #comp_name,
                    #synth_tokens,
                    fields,
                    vec![#(#trace_fields),*],
                    ::std::rc::Rc::new(move || rc_reset.borrow_mut().__cl_reset()),
                    ::std::rc::Rc::new(move || rc_ac.borrow_mut().__cl_auto_commit()),
                    ::std::rc::Rc::new(move || rc_clear.borrow_mut().__cl_clear()),
                );
                #(#caller_regs)*
                #(#probe_regs)*
                #(#interface_regs)*
                comp
            }
        }
    ))
}

// ============================ #[cl_impl] ============================

struct CalleeArgs {
    guard: Option<Expr>,
    vis: Option<VisKind>,
    family: bool,
}

/// Parse `#[latency(N, pipelined|multicycle)]`. Named errors:
/// latency 0, missing/non-literal cycles, missing variant,
/// unknown variant.
fn parse_latency_attr(attr: &Attribute) -> syn::Result<(u32, String)> {
    let tokens = match &attr.meta {
        syn::Meta::List(l) => l.tokens.clone(),
        _ => {
            return Err(Error::new_spanned(
                attr,
                "latency: expected #[latency(N, pipelined)] or #[latency(N, multicycle)] (named refusal)",
            ))
        }
    };
    let parts: Vec<String> = tokens
        .to_string()
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(Error::new_spanned(
            attr,
            "latency: missing cycle count; expected #[latency(N, pipelined|multicycle)] with N >= 1 (named refusal)",
        ));
    }
    let cycles: u32 = parts[0].parse().map_err(|_| {
        Error::new_spanned(
            attr,
            format!(
                "latency: cycle count `{}` is not an integer literal; expected #[latency(N, pipelined|multicycle)] (named refusal)",
                parts[0]
            ),
        )
    })?;
    if cycles == 0 {
        return Err(Error::new_spanned(
            attr,
            "latency: cycle count 0 is not a latency unit; use a plain #[callee] for same-cycle return (named refusal)",
        ));
    }
    if parts.len() < 2 {
        return Err(Error::new_spanned(
            attr,
            "latency: missing variant; expected #[latency(N, pipelined)] or #[latency(N, multicycle)] (named refusal)",
        ));
    }
    let variant = parts[1].clone();
    if variant != "pipelined" && variant != "multicycle" {
        return Err(Error::new_spanned(
            attr,
            format!(
                "latency: unknown variant `{variant}`; expected pipelined or multicycle (named refusal)"
            ),
        ));
    }
    if parts.len() > 2 {
        return Err(Error::new_spanned(
            attr,
            "latency: too many arguments; expected #[latency(N, pipelined|multicycle)] (named refusal)",
        ));
    }
    Ok((cycles, variant))
}


pub fn expand_impl(item_impl: &ItemImpl) -> syn::Result<TokenStream2> {
    expand_impl_with(item_impl, &[])
}

/// `#[cl_impl(implements = Ifc<T>)]` (§3 API/impl): additionally
/// generate the trait-impl shim forwarding every `#[callee]` method
/// to the inherent method (signatures then rustc-checked against
/// the interface) and record the contracts at registration. An
/// interface declaring a subset of the component's callees uses
/// the component-side spelling plus a manual trait impl instead.
pub fn expand_impl_with(
    item_impl: &ItemImpl,
    implements: &[Type],
) -> syn::Result<TokenStream2> {
    check_attrs(&item_impl.attrs)?;
    // First pass: method kinds.
    let mut method_kinds: HashMap<String, MethodKind> = HashMap::new();
    for item in &item_impl.items {
        if let ImplItem::Fn(m) = item {
            let mut kind = MethodKind::Pure;
            for attr in &m.attrs {
                match attr_ident(attr).as_deref() {
                    Some("callee") => kind = MethodKind::Callee,
                    Some("once") => kind = MethodKind::Once,
                    Some("commit") => kind = MethodKind::Commit,
                    Some("latency") => kind = MethodKind::Latency,
                    _ => {}
                }
            }
            method_kinds.insert(m.sig.ident.to_string(), kind);
        }
    }

    let mut out_methods: Vec<TokenStream2> = Vec::new();
    let mut registrations: Vec<TokenStream2> = Vec::new();
    let mut callee_sigs: Vec<TokenStream2> = Vec::new();
    let mut errors: Vec<Error> = Vec::new();
    // §3 interface-only check constants referenced from registration,
    // so a generic component's checks evaluate when it is added even
    // if a callee/pure method is never otherwise instantiated.
    let mut all_check_refs: Vec<TokenStream2> = Vec::new();

    for item in &item_impl.items {
        let m = match item {
            ImplItem::Fn(m) => m,
            other => {
                out_methods.push(other.to_token_stream());
                continue;
            }
        };
        let mname = m.sig.ident.clone();
        let mname_str = mname.to_string();
        let kind = method_kinds[&mname_str];

        // Parse class attribute arguments; strip class attrs.
        let mut callee_args = CalleeArgs { guard: None, vis: None, family: false };
        let mut latency_args: Option<(u32, String)> = None;
        let mut latency_misuse = false;
        let mut kept_attrs: Vec<Attribute> = Vec::new();
        for attr in &m.attrs {
            match attr_ident(attr).as_deref() {
                Some("callee") => {
                    if m.attrs.iter().any(|a| attr_ident(a).as_deref() == Some("latency")) {
                        latency_misuse = true;
                    }
                    for (key, value) in parse_attr_args(attr)? {
                        match key.to_string().as_str() {
                            "rdy" => {
                                callee_args.guard = Some(value.ok_or_else(|| {
                                    Error::new_spanned(&key, "rdy requires an expression")
                                })?);
                            }
                            "vis" => {
                                let v = value.ok_or_else(|| {
                                    Error::new_spanned(&key, "vis requires a value")
                                })?;
                                callee_args.vis = Some(parse_vis_value(&v)?);
                            }
                            "family" => callee_args.family = true,
                            other => {
                                return Err(Error::new_spanned(
                                    &key,
                                    format!(
                                        "unknown #[callee] argument `{other}` (expected rdy = expr, vis = bypass|pipe, family)"
                                    ),
                                ));
                            }
                        }
                    }
                }
                Some("latency") => {
                    match parse_latency_attr(attr) {
                        Ok(v) => latency_args = Some(v),
                        Err(e) => errors.push(e),
                    }
                }
                Some("once") | Some("commit") => {
                    if m.attrs.iter().any(|a| attr_ident(a).as_deref() == Some("latency")) {
                        latency_misuse = true;
                    }
                }
                Some("requires") | Some("ensures") => {
                    // Formal contract attribute (C2): census-
                    // validated here, stripped from the emitted
                    // item; the formal crate reads it from
                    // source text and re-validates against the
                    // encoded leaf census.
                    let ckind = attr_ident(attr).unwrap();
                    if kind != MethodKind::Callee && kind != MethodKind::Latency {
                        errors.push(Error::new_spanned(
                            attr,
                            format!(
                                "#[{ckind}] contracts apply to #[callee] methods only (named refusal)"
                            ),
                        ));
                    }
                    if let Err(e) = validate_contract_attr(&ckind, attr, m) {
                        errors.push(e);
                    }
                }
                Some("never_panics") | Some("total") | Some("axiom") => {
                    // Tier 2 totality / axiom surface: stripped
                    // from the emitted item; the formal crate
                    // reads them from source text. Kind and
                    // argument shape are validated here so a
                    // misplaced marker is a compile error, not
                    // a silently ignored annotation.
                    let ckind = attr_ident(attr).unwrap();
                    let kind_ok = match ckind.as_str() {
                        "axiom" => kind == MethodKind::Callee,
                        // A variant-marked pure helper marks
                        // its data-dependent loops only.
                        "total" => {
                            kind != MethodKind::Pure
                                || matches!(&attr.meta, syn::Meta::List(_))
                        }
                        _ => kind != MethodKind::Pure,
                    };
                    if !kind_ok {
                        errors.push(Error::new_spanned(
                            attr,
                            format!(
                                "{} (named refusal)",
                                if ckind == "axiom" {
                                    "#[axiom] contracts apply to #[callee] methods only"
                                        .to_string()
                                } else {
                                    format!(
                                        "#[{ckind}] applies to #[callee]/#[once]/#[commit] methods only, not pure helpers"
                                    )
                                }
                            ),
                        ));
                    }
                    if let Err(e) = validate_totality_attr(&ckind, attr) {
                        errors.push(e);
                    }
                    // Duplicate markers refuse by name.
                    let dup = m
                        .attrs
                        .iter()
                        .filter(|a| attr_ident(a).as_deref() == Some(ckind.as_str()))
                        .count()
                        > 1;
                    if dup
                        && m.attrs
                            .iter()
                            .find(|a| attr_ident(a).as_deref() == Some(ckind.as_str()))
                            .is_some_and(|a| std::ptr::eq(a, attr))
                    {
                        errors.push(Error::new_spanned(
                            attr,
                            format!("duplicate #[{ckind}] attribute (named refusal)"),
                        ));
                    }
                    // An axiom assumes an ensures; without one
                    // there is nothing to assume.
                    if ckind == "axiom"
                        && !m
                            .attrs
                            .iter()
                            .any(|a| attr_ident(a).as_deref() == Some("ensures"))
                    {
                        errors.push(Error::new_spanned(
                            attr,
                            "#[axiom] needs an #[ensures] predicate to assume (named refusal)",
                        ));
                    }
                }
                _ => kept_attrs.push(attr.clone()),
            }
        }

        if let Err(e) = check_attrs(&kept_attrs) {
            errors.push(e);
        }

        // Signature analysis.
        let mut inputs = m.sig.inputs.iter();
        let _self_arg = inputs.next();
        let args: Vec<(Ident, Type)> = inputs
            .filter_map(|a| match a {
                syn::FnArg::Typed(t) => {
                    if let syn::Pat::Ident(p) = &*t.pat {
                        Some((p.ident.clone(), (*t.ty).clone()))
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect();
        let ret_ty: Type = match &m.sig.output {
            syn::ReturnType::Default => syn::parse_quote!(()),
            syn::ReturnType::Type(_, t) => (**t).clone(),
        };

        if kind == MethodKind::Callee && !callee_args.family {
            let sig = &m.sig;
            let arg_idents: Vec<&Ident> = args.iter().map(|(i, _)| i).collect();
            callee_sigs.push(quote!(
                #sig {
                    self.#mname(#(#arg_idents),*)
                }
            ));
        }
        let family_param: Option<String> = if callee_args.family {
            match args.first() {
                Some((ident, _)) => Some(ident.to_string()),
                None => {
                    return Err(Error::new_spanned(
                        &m.sig,
                        "#[callee(family)] method must take a bind-time index as its first argument",
                    ));
                }
            }
        } else {
            None
        };

        // Interface-only access (§3): wiring types are never action
        // data. Naming CompHandle/Caller/MethodRef in a signature,
        // body, or guard — a handle parameter, a returned interface,
        // a local handle annotation, Caller::unbound() minted inside
        // an action — is construct-time wiring leaking into the
        // schedule. Helpers take plain values or one own-field
        // reference; children are reached through #[caller] fields.
        {
            let mut sig_tokens = TokenStream2::new();
            for (_, ty) in &args {
                sig_tokens.extend(ty.to_token_stream());
            }
            sig_tokens.extend(ret_ty.to_token_stream());
            for (what, tokens) in [
                ("signature", sig_tokens),
                ("body", m.block.to_token_stream()),
            ] {
                let wiring = handle_types_in(&tokens);
                if !wiring.is_empty() {
                    errors.push(Error::new_spanned(
                        &m.sig,
                        format!(
                            "interface-only access (§3): wiring type `{}` in {what} of \
                             `{mname_str}`; subcomponent handles and caller interfaces \
                             are construct-time wiring, not action data — reach the \
                             child through a #[caller] interface (call/try_call/rdy), \
                             with a query #[callee] for observability, and keep \
                             handle access in construct/bind or testbench code",
                            wiring.join("/")
                        ),
                    ));
                }
            }
            if let Some(g) = &callee_args.guard {
                let wiring = handle_types_in(&g.to_token_stream());
                if !wiring.is_empty() {
                    errors.push(Error::new_spanned(
                        &m.sig,
                        format!(
                            "interface-only access (§3): wiring type `{}` in guard of \
                             `{mname_str}`; guards range over own state and pending \
                             tests — reach the child through a #[caller] interface \
                             in the calling action",
                            wiring.join("/")
                        ),
                    ));
                }
            }
        }
        // Derive guard summary first (needed for consume-before-set).
        let mut guard_derived: Option<Derived> = None;
        if let Some(guard_expr) = &callee_args.guard {
            let mut deriver = Deriver {
                d: Derived::default(),
                family_param: family_param.clone(),
                method_kinds: method_kinds.clone(),
                errors: Vec::new(),
            };
            deriver.walk_expr(guard_expr, false);
            errors.extend(deriver.errors);
            guard_derived = Some(deriver.d);
        }

        // Derive body summary.
        let mut deriver = Deriver {
            d: Derived::default(),
            family_param: family_param.clone(),
            method_kinds: method_kinds.clone(),
            errors: Vec::new(),
        };
        // A guard is a pure test over own state/pending/batch
        // occupancy (§3): it makes no interface calls, not even
        // rdy() through a #[caller] field — the downstream guard's
        // reads would enter no derived summary. Query the child
        // from the calling #[once] action instead.
        if let Some(g) = &guard_derived {
            if let Some((field, _, _)) = g.calls.first() {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "interface-only access (§3): guard of `{mname_str}` calls \
                         through #[caller] field `{field}`; guards range over own \
                         #[state], pending validity/consumed, and batch occupancy \
                         only — query the child from the calling action through \
                         its #[caller] interface"
                    ),
                ));
            }
        }
        deriver.walk_block(&m.block, true);
        deriver.finalize(guard_derived.as_ref());
        errors.extend(deriver.errors);
        let derived = deriver.d;
        // Latency unit validation: pure compute function only.
        if kind == MethodKind::Latency {
            if latency_misuse {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "latency: #[latency(..)] on `{mname_str}` combined with #[callee]/#[once]/#[commit]; a latency unit is a pure compute function, not an action (named refusal)"
                    ),
                ));
            }
            let receiver_mut = m.sig.inputs.iter().next().is_some_and(|a| match a {
                syn::FnArg::Receiver(r) => r.mutability.is_some(),
                _ => false,
            });
            if receiver_mut {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "latency: `{mname_str}` takes &mut self; a latency compute function is pure (&self, reads only) (named refusal)"
                    ),
                ));
            }
            if matches!(m.sig.output, syn::ReturnType::Default) {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "latency: `{mname_str}` returns (); a latency unit must return the response value (named refusal)"
                    ),
                ));
            }
            if !derived.field_writes.is_empty()
                || !derived.helper_mut.is_empty()
                || derived.has_slot_ops()
                || !derived.ghost_updates.is_empty()
                || !derived.probe_updates.is_empty()
            {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "latency: compute function `{mname_str}` writes fields or touches pending/next/caller storage; latency compute is pure, evaluated at accept (named refusal)"
                    ),
                ));
            }
        }
        // Tier 2 ghost / stateful probe updates live at named
        // schedule points: callee/once/commit bodies only,
        // never a guard (a pure test) or a pure helper (no
        // schedule point).
        if kind == MethodKind::Pure && !derived.ghost_updates.is_empty() {
            errors.push(Error::new_spanned(
                &m.sig,
                format!(
                    "Tier 2 ghost state: ghost!(..) in pure method `{mname_str}` has no schedule point; ghost updates belong in #[callee]/#[once]/#[commit] bodies"
                ),
            ));
        }
        if kind == MethodKind::Pure && !derived.probe_updates.is_empty() {
            errors.push(Error::new_spanned(
                &m.sig,
                format!(
                    "stateful probe: probe!(..) in pure method `{mname_str}` has no schedule point; probe updates belong in #[callee]/#[once]/#[commit] bodies"
                ),
            ));
        }
        if let Some(g) = &guard_derived {
            if !g.ghost_updates.is_empty() {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "Tier 2 ghost state: ghost!(..) in guard of `{mname_str}`; a guard is a pure test and has no schedule point for a ghost update"
                    ),
                ));
            }
            if !g.probe_updates.is_empty() {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "stateful probe: probe!(..) in guard of `{mname_str}`; a guard is a pure test and has no schedule point for a probe update"
                    ),
                ));
            }
        }

        // Interior-mutability type names anywhere in the body or guard
        // (constructors, casts, turbofish, local annotations):
        // `RefCell::new(..)`, `AtomicU64::new(..)`, `Rc::new(..)` are
        // mutation channels no summary can see (§2).
        if let Some(b) = banned_type_in(&m.block.to_token_stream()) {
            errors.push(Error::new_spanned(
                &m.sig,
                format!(
                    "purity (§2): interior-mutability type `{b}` in CL body `{mname_str}`"
                ),
            ));
        }
        if let Some(g) = &callee_args.guard {
            if let Some(b) = banned_type_in(&g.to_token_stream()) {
                errors.push(Error::new_spanned(
                    &m.sig,
                    format!(
                        "purity (§2): interior-mutability type `{b}` in guard of `{mname_str}`"
                    ),
                ));
            }
        }
        if kind == MethodKind::Pure
            && (!derived.field_writes.is_empty() || !derived.helper_mut.is_empty())
        {
            errors.push(Error::new_spanned(
                &m.sig,
                format!(
                    "pure helper `{mname_str}` writes component fields; helpers may                      only read #[state] (§2) — the write would be invisible to the                      calling action's derived summary"
                ),
            ));
        }

        if kind == MethodKind::Pure && derived.has_slot_ops() {
            errors.push(Error::new_spanned(
                &m.sig,
                format!(
                    "pure helper `{mname_str}` touches pending/next/caller storage; helpers may only read #[state] (§2) — mark it #[callee]/#[once]/#[commit] or pass fields explicitly"
                ),
            ));
        }
        if (kind == MethodKind::Once || kind == MethodKind::Commit) && !args.is_empty() {
            errors.push(Error::new_spanned(
                &m.sig,
                "#[once]/#[commit] blocks take no arguments",
            ));
        }

        // Interface-only access (§3): one const assertion per field
        // touch form in body+guard, against the per-field class
        // constant #[cl_component] emitted (3 = #[caller], 5 =
        // handle-containing plain field). Referenced from the method
        // body, the guard function, and registration so rustc
        // evaluates them at compile time; alias-hidden and
        // plain-struct-nested handles, which this syntactic layer
        // cannot classify, are caught by the driver (resolved types)
        // and elaboration (registration probe) backstops.
        let mut touches = derived.touches();
        if let Some(g) = &guard_derived {
            for t in g.touches() {
                if !touches.contains(&t) {
                    touches.push(t);
                }
            }
        }
        let mut check_consts: Vec<TokenStream2> = Vec::new();
        let mut check_refs: Vec<TokenStream2> = Vec::new();
        for (field, touch) in &touches {
            let cname = format_ident!(
                "__CL_IFC_{}_{}_{}",
                mname_str.trim_start_matches("r#"),
                field.trim_start_matches("r#"),
                touch.suffix()
            );
            let class_const = format_ident!(
                "__CL_FIELD_CLASS_{}",
                field.trim_start_matches("r#")
            );
            let (cond, msg) = match touch {
                TouchKind::Touch => (
                    quote!(Self::#class_const != 5 && Self::#class_const != 3 && Self::#class_const != 6 && Self::#class_const != 7 && Self::#class_const != 8),
                    format!(
                        "interface-only access (§3): `{mname_str}` touches field \
                         `{field}` directly in an action body, but `{field}` is a \
                         subcomponent handle field or a #[caller] interface field; \
                         a component reaches subcomponents only through a #[caller] \
                         interface (call/try_call/rdy) — for observability add a \
                         query #[callee] on the child and call it through a caller \
                         field, or read the child from testbench code via borrow(); \
                         construct/bind code may touch handles; a #[probe] field                          (probe layers, §1) likewise may not be read in checked                          code — probes are observation only and never feed design                          logic; read the sampled value from testbench code via                          Sim::probe::<T>(...) ProbeHandle::sample(); a #[ghost]                          field (Tier 2 ghost state) likewise may not be read or                          written in model code outside ghost!(..) — ghost state                          is formal-only history, readable in contracts/                          invariants/sva! and the test harness; a                          stateful probe (#[probe(state, ...)]) accumulator field likewise                          may not be read in checked code — it is                          write-only through probe!(self.{field} += ..)                          and read from testbench code via                          Sim::probe::<T>(...) ProbeHandle::sample() or                          borrow()"
                    ),
                ),
                TouchKind::Control => (
                    quote!(Self::#class_const != 5 && Self::#class_const != 6 && Self::#class_const != 7 && Self::#class_const != 8),
                    format!(
                        "interface-only access (§3): `{mname_str}` reads the shape \
                         of handle container field `{field}` in an action body; \
                         indexing or measuring a subcomponent handle array is \
                         direct access — keep the count in config, reach children \
                         through #[caller] interfaces (call/try_call/rdy), and use \
                         a query #[callee] for observability; a probe/ghost/ \
                         stateful-probe field likewise has no shape readable \
                         in checked code (observation/formal-only state)"
                    ),
                ),
                TouchKind::Const => (
                    quote!(Self::#class_const == 4),
                    format!(
                        "const (§1): `{mname_str}` mints a Const<T> with \
                         `self.cfg_{field}()`, but `{field}` is not a plain \
                         (config) field; Const<T> is minted only from plain \
                         (config) fields, const generics, and literals — \
                         state/pending/next fields hold simulation-time \
                         data, and handle/caller fields are wiring"
                    ),
                ),
                TouchKind::Ghost => (
                    quote!(Self::#class_const == 7),
                    format!(
                        "Tier 2 ghost state: `{mname_str}` ghost-updates field \
                         `{field}` with ghost!(..), but `{field}` is not a \
                         #[ghost] field; ghost!(..) writes ghost fields only \
                         (declare #[ghost(default = ..)] or write the field \
                         directly if it is design state)"
                    ),
                ),
                TouchKind::ProbeUpdate => (
                    quote!(Self::#class_const == 8),
                    format!(
                        "stateful probe: `{mname_str}` probe-updates field \
                         `{field}` with probe!(..), but `{field}` is not a \
                         #[probe(state, ...)] field; probe!(..) writes \
                         stateful probe accumulators only (declare \
                         #[probe(state, layer = \"...\", default = ..)] \
                         ProbeState<T>, or write the field directly if it \
                         is design state)"
                    ),
                ),
                TouchKind::ProbeRhs => (
                    quote!(Self::#class_const != 3 && Self::#class_const != 5 && Self::#class_const != 6 && Self::#class_const != 7 && Self::#class_const != 8),
                    format!(
                        "stateful probe: `{mname_str}` reads field `{field}` \
                         inside a probe!(..) RHS, but `{field}` is a probe, \
                         ghost, caller, or handle field; an accumulator \
                         update reads design state/config and its own \
                         target's current value only — observation never \
                         feeds design logic, not even another accumulator"
                    ),
                ),
                TouchKind::Call => (
                    quote!(Self::#class_const == 3),
                    format!(
                        "interface-only access (§3): `{mname_str}` calls \
                         call/try_call/rdy through field `{field}`, which is not a \
                         #[caller] interface field; the only legal child \
                         interaction in an action is through a #[caller] field — \
                         bind one to the child's #[callee] in construct (a query \
                         #[callee] for observability)"
                    ),
                ),
            };
            let span = mname.span();
            check_consts.push(quote::quote_spanned!(span =>
                #[doc(hidden)]
                const #cname: () = assert!(#cond, #msg);
            ));
            check_refs.push(quote!(let _ = Self::#cname;));
        }
        // Synth subset (SV P0): scan the body+guard for subset
        // findings, div/mod sites (D4 cost report), and notes.
        // Findings become const assertions against `__CL_SYNTH`
        // (this macro cannot see the struct marker): body rules
        // gate on synth only (blackbox bodies are external SV,
        // D8), callee port-type rules gate on synth-or-blackbox.
        // Pure methods in the impl are helpers: `?`/return/loops
        // are free there (SV function), so only callee/once/commit
        // bodies are scanned for findings; div/mod sites are
        // collected from all three action kinds.
        let synth_scan = if kind == MethodKind::Pure || kind == MethodKind::Latency {
            SynthScan::default()
        } else {
            synth_scan(&mname_str, &m.block, callee_args.guard.as_ref())
        };
        if kind != MethodKind::Pure && kind != MethodKind::Latency {
            for (i, finding) in synth_scan.findings.iter().enumerate() {
                let cname = format_ident!(
                    "__CL_SYNTH_{}_{}",
                    mname_str.trim_start_matches("r#"),
                    i
                );
                let msg = format!("synth subset (SV P0): {finding}");
                let span = mname.span();
                check_consts.push(quote::quote_spanned!(span =>
                    #[doc(hidden)]
                    const #cname: () = assert!(Self::__CL_SYNTH != 1, #msg);
                ));
                check_refs.push(quote!(let _ = Self::#cname;));
            }
            // Callee port types (family index exempt: port identity,
            // not data). Once/commit take no arguments; their return
            // is unit by construction of the schedule.
            if kind == MethodKind::Callee {
                let port_args: &[(Ident, Type)] = if callee_args.family {
                    &args[1.min(args.len())..]
                } else {
                    &args[..]
                };
                let mut sig_tokens = TokenStream2::new();
                for (_, ty) in port_args {
                    sig_tokens.extend(ty.to_token_stream());
                }
                sig_tokens.extend(ret_ty.to_token_stream());
                if let Some(b) = synth_banned_in(&sig_tokens) {
                    let cname = format_ident!(
                        "__CL_SYNTH_PORT_{}",
                        mname_str.trim_start_matches("r#")
                    );
                    let msg = synth_type_error(
                        &mname_str,
                        &format!("callee signature of `{mname_str}`"),
                        &b,
                    );
                    let span = mname.span();
                    check_consts.push(quote::quote_spanned!(span =>
                        #[doc(hidden)]
                        const #cname: () = assert!(Self::__CL_SYNTH == 0, #msg);
                    ));
                    check_refs.push(quote!(let _ = Self::#cname;));
                }
            }
        }
        all_check_refs.extend(check_refs.iter().cloned());
        out_methods.extend(check_consts);

        // Emit the method itself with class attrs stripped, with
        // descriptor references prepended (§2: every pure:: call must
        // resolve to a #[cl_pure]-emitted descriptor).
        let mut m_out = m.clone();
        m_out.attrs = kept_attrs;
        // Driver marker (see field markers in expand_component).
        let marker: syn::Attribute = match kind {
            MethodKind::Callee if callee_args.family => syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::action_callee_family)]),
            MethodKind::Callee => syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::action_callee)]),
            MethodKind::Once => syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::action_once)]),
            MethodKind::Commit => syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::action_commit)]),
            MethodKind::Pure | MethodKind::Latency => syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::pure)]),
        };
        m_out.attrs.push(marker);
        let mut ref_stmts = derived.descriptor_ref_stmts();
        ref_stmts.extend(check_refs.iter().cloned());
        if !ref_stmts.is_empty() {
            let orig_block = m_out.block.clone();
            m_out.block = syn::parse_quote!({
                #(#ref_stmts)*
                #orig_block
            });
        }
        if kind == MethodKind::Latency {
            // Compute function renamed; accept/resp inherent
            // methods + LatencyMethodRef generated. Queue state
            // is created at registration (see registration arm).
            let compute_name = format_ident!("__cl_latency_{}_compute", mname_str);
            let mut compute_out = m_out.clone();
            compute_out.sig.ident = compute_name.clone();
            out_methods.push(compute_out.to_token_stream());
            let arg_idents: Vec<&Ident> = args.iter().map(|(i, _)| i).collect();
            let arg_decls: Vec<TokenStream2> = args
                .iter()
                .map(|(i, t)| quote!(#i: #t))
                .collect();
            let arg_ty_lat: TokenStream2 = caller_arg_ty(
                &args.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>(),
            );
            let call_exprs: Vec<TokenStream2> = match args.len() {
                0 => Vec::new(),
                1 => vec![quote!(__args)],
                _ => (0..args.len())
                    .map(|i| {
                        let idx = syn::Index::from(i);
                        quote!(__args.#idx)
                    })
                    .collect(),
            };
            let resp_valid_name = format_ident!("{}_resp_valid", mname_str);
            let resp_name = format_ident!("{}_resp", mname_str);
            let ref_name = format_ident!("{}_ref", mname_str);
            let (cycles, variant) = latency_args
                .clone()
                .unwrap_or((1, "pipelined".to_string()));
            let kind_ident = if variant == "pipelined" {
                format_ident!("Pipelined")
            } else {
                format_ident!("Multicycle")
            };
            let trace_bound = trace_bound_params(&item_impl.generics);
            let resp_describe_body = describe_dispatch(
                &ret_ty,
                &trace_bound,
                &quote!(path),
                &quote!(out),
            );
            let resp_describe = quote!(
                path.push(::std::string::String::from("resp"));
                #resp_describe_body
                path.pop();
            );
            let resp_sample = sample_dispatch(
                &ret_ty,
                &trace_bound,
                &quote!(__cl_resp),
                &quote!(out),
            );
            out_methods.push(quote!(
                /// Latency accept (generated): evaluate compute at
                /// accept, enqueue result for resp in N cycles.
                pub fn #mname(&mut self, #(#arg_decls),*) {
                    let __result = self.#compute_name(#(#arg_idents),*);
                    ::ratchet::latency::latency_state::<#ret_ty>(
                        self as *const Self as usize,
                        #mname_str,
                    )
                    .borrow_mut()
                    .accept(__result);
                }
                pub fn #resp_valid_name(&self) -> bool {
                    ::ratchet::latency::latency_state::<#ret_ty>(
                        self as *const Self as usize,
                        #mname_str,
                    )
                    .borrow()
                    .resp_valid()
                }
                pub fn #resp_name(&mut self) -> #ret_ty {
                    ::ratchet::latency::latency_state::<#ret_ty>(
                        self as *const Self as usize,
                        #mname_str,
                    )
                    .borrow_mut()
                    .resp()
                }
                pub fn #ref_name() -> ::ratchet::LatencyMethodRef<Self, #arg_ty_lat, #ret_ty> {
                    let summary = {
                        let mut __s = ::ratchet::Summary::new();
                        __s.field_writes.push(
                            ::ratchet::latency::LatencyInfo::state_field(#mname_str),
                        );
                        __s
                    };
                    ::ratchet::LatencyMethodRef::new(
                        #mname_str,
                        ::ratchet::LatencyInfo {
                            cycles: #cycles,
                            kind: ::ratchet::LatencyKind::#kind_ident,
                        },
                        summary,
                        ::std::rc::Rc::new(|rc| {
                            let __addr = &*rc.borrow() as *const Self as usize;
                            ::ratchet::latency::latency_state::<#ret_ty>(__addr, #mname_str)
                                .borrow()
                                .rdy()
                        }),
                        ::std::rc::Rc::new(|rc, __args| {
                            let __result = rc.borrow().#compute_name(#(#call_exprs),*);
                            let __addr = &*rc.borrow() as *const Self as usize;
                            ::ratchet::latency::latency_state::<#ret_ty>(__addr, #mname_str)
                                .borrow_mut()
                                .accept(__result);
                        }),
                        ::std::rc::Rc::new(|rc| {
                            let __addr = &*rc.borrow() as *const Self as usize;
                            ::ratchet::latency::latency_state::<#ret_ty>(__addr, #mname_str)
                        }),
                        ::std::rc::Rc::new(
                            move |path: &mut ::std::vec::Vec<::std::string::String>,
                                  out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>| {
                                #resp_describe
                            },
                        ),
                        ::std::rc::Rc::new(
                            move |__cl_resp: &#ret_ty,
                                  out: &mut ::std::vec::Vec<::ratchet::TraceLeaf>| {
                                #resp_sample
                            },
                        ),
                    )
                }
            ));
        } else {
            out_methods.push(m_out.to_token_stream());
        }

        let comp_display = match &*item_impl.self_ty {
            Type::Path(p) => p
                .path
                .segments
                .last()
                .map(|seg| seg.ident.to_string())
                .unwrap_or_else(|| "component".to_string()),
            _ => "component".to_string(),
        };
        let (divmod_toks, notes_toks) =
            divmod_tokens(&comp_display, &mname_str, &synth_scan);
        match kind {
            MethodKind::Once | MethodKind::Commit => {
                let summary = derived.summary_tokens();
                let kind_tokens = if kind == MethodKind::Once {
                    quote!(::ratchet::ActionKind::Once)
                } else {
                    quote!(::ratchet::ActionKind::Commit)
                };
                registrations.push(quote!({
                    let rc2 = rc.clone();
                    reg.action(
                        comp,
                        #mname_str,
                        #kind_tokens,
                        #summary,
                        #divmod_toks,
                        #notes_toks,
                        ::std::rc::Rc::new(move || rc2.borrow_mut().#mname()),
                    );
                }));
            }
            MethodKind::Callee => {
                let summary = derived.summary_tokens();
                let guard_summary = guard_derived
                    .as_ref()
                    .map(|g| g.summary_tokens())
                    .unwrap_or_else(|| quote!(::ratchet::Summary::new()));
                let vis_tokens = match callee_args.vis {
                    Some(v) => {
                        let vt = v.tokens();
                        quote!(::std::option::Option::Some(#vt))
                    }
                    None => quote!(::std::option::Option::None),
                };
                let family_bool = callee_args.family;
                registrations.push(quote!(
                    reg.method(comp, #mname_str, #summary, #guard_summary, #vis_tokens, #family_bool, #divmod_toks, #notes_toks);
                ));

                // Guard + derived-rdy functions and method_ref constructor.
                let guard_fn = format_ident!("__cl_guard_{}", mname_str);
                let rdy_fn = format_ident!("__cl_rdy_{}", mname_str);
                let ref_fn = format_ident!("{}_ref", mname_str);
                let mut guard_ref_stmts: Vec<TokenStream2> = guard_derived
                    .as_ref()
                    .map(|g| g.descriptor_ref_stmts())
                    .unwrap_or_default();
                guard_ref_stmts.extend(check_refs.iter().cloned());
                let guard_expr_tokens: TokenStream2 = match &callee_args.guard {
                    Some(g) => quote!({ #(#guard_ref_stmts)* #g }),
                    None => quote!(true),
                };
                // Derived-rdy slot checks: set-writes minus consume-before-set.
                // Batch pushes (§3 ruling A) get the capacity check
                // below instead of the slot check.
                let mut checks: Vec<TokenStream2> = Vec::new();
                let mut seen_checks: Vec<(String, ElemKind)> = Vec::new();
                for (field, elem) in &derived.set_writes {
                    if derived
                        .batch_checks
                        .iter()
                        .any(|(f, e, _, _)| f == field && e == elem)
                    {
                        continue;
                    }
                    if derived
                        .consume_before_set
                        .iter()
                        .any(|(f, e)| f == field && e == elem)
                    {
                        continue;
                    }
                    if seen_checks.contains(&(field.clone(), *elem)) {
                        continue;
                    }
                    seen_checks.push((field.clone(), *elem));
                    let f_ident = format_ident!("{}", field);
                    let check = match elem {
                        ElemKind::Whole => {
                            quote!(::ratchet::SlotCheck::__cl_all_free(&self.#f_ident))
                        }
                        ElemKind::Index(i) => {
                            quote!(::ratchet::SlotCheck::__cl_all_free(&self.#f_ident[#i]))
                        }
                        ElemKind::Family => {
                            let idx_ident =
                                format_ident!("{}", family_param.as_ref().unwrap());
                            quote!(::ratchet::SlotCheck::__cl_all_free(&self.#f_ident[#idx_ident]))
                        }
                    };
                    checks.push(check);
                }
                // Batch capacity checks (§3 ruling A): room for the
                // pushes before any dominating drain, capacity for
                // each later drain-separated segment. One push site
                // and no drain is the usual shape: `len() < N`.
                for (field, elem, initial, segment_max) in &derived.batch_checks {
                    let f_ident = format_ident!("{}", field);
                    let access = match elem {
                        ElemKind::Whole => quote!(self.#f_ident),
                        ElemKind::Index(i) => quote!(self.#f_ident[#i]),
                        ElemKind::Family => {
                            let idx_ident =
                                format_ident!("{}", family_param.as_ref().unwrap());
                            quote!(self.#f_ident[#idx_ident])
                        }
                    };
                    if *initial > 0 {
                        checks.push(quote!(
                            ::ratchet::SlotCheck::__cl_has_room(&#access, #initial)
                        ));
                    }
                    if *segment_max > 0 {
                        checks.push(quote!(
                            ::ratchet::SlotCheck::__cl_capacity_at_least(
                                &#access,
                                #segment_max
                            )
                        ));
                    }
                }
                // Checked-helper calls (§2 single-field form): whether
                // the helper set-writes the named field is known only
                // from its descriptor, so the derived-rdy slot check
                // is decided at runtime by charging a scratch summary.
                for (field, elem, desc) in &derived.helper_calls {
                    let f_ident = format_ident!("{}", field);
                    let elem_tokens = elem.tokens();
                    let slot_access = match elem {
                        ElemKind::Whole => quote!(self.#f_ident),
                        ElemKind::Index(i) => quote!(self.#f_ident[#i]),
                        ElemKind::Family => {
                            let idx_ident =
                                format_ident!("{}", family_param.as_ref().unwrap());
                            quote!(self.#f_ident[#idx_ident])
                        }
                    };
                    let slot_check =
                        quote!(::ratchet::SlotCheck::__cl_all_free(&#slot_access));
                    checks.push(quote!({
                        let mut __cl_scratch = ::ratchet::Summary::new();
                        #desc(&mut __cl_scratch, #field, #elem_tokens);
                        // Batch pushes through the helper (§3 ruling
                        // A): room for the helper's push sites, or
                        // capacity if it drains before pushing on
                        // every path. Slot sets keep the slot check.
                        let __cl_pushes = __cl_scratch
                            .batch_pushes
                            .iter()
                            .filter(|__r| __r.field == #field)
                            .count();
                        let __cl_freed = __cl_scratch
                            .consume_before_set
                            .iter()
                            .any(|__r| __r.field == #field);
                        if __cl_pushes > 0 {
                            if __cl_freed {
                                ::ratchet::SlotCheck::__cl_capacity_at_least(
                                    &#slot_access,
                                    __cl_pushes,
                                )
                            } else {
                                ::ratchet::SlotCheck::__cl_has_room(
                                    &#slot_access,
                                    __cl_pushes,
                                )
                            }
                        } else {
                            !__cl_scratch
                                .set_writes
                                .iter()
                                .any(|__r| __r.field == #field)
                                || __cl_freed
                                || #slot_check
                        }
                    }));
                }
                let derived_check = if checks.is_empty() {
                    quote!(true)
                } else {
                    quote!(#(#checks)&&*)
                };

                // Caller argument type: family index hidden.
                let call_args: &[(Ident, Type)] = if callee_args.family {
                    &args[1..]
                } else {
                    &args[..]
                };
                let arg_ty: TokenStream2 = caller_arg_ty(
                    &call_args.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>(),
                );
                let call_arg_exprs: Vec<TokenStream2> = match call_args.len() {
                    0 => Vec::new(),
                    1 => vec![quote!(__args)],
                    _ => (0..call_args.len())
                        .map(|i| {
                            let idx = syn::Index::from(i);
                            quote!(__args.#idx)
                        })
                        .collect(),
                };

                let trace_meta = method_trace_meta_tokens(
                    call_args,
                    &arg_ty,
                    &ret_ty,
                    &trace_bound_params(&item_impl.generics),
                );
                if callee_args.family {
                    let idx_ident = format_ident!("{}", family_param.as_ref().unwrap());
                    out_methods.push(quote!(
                        #[doc(hidden)]
                        #[cfg_attr(ratchet_driver, ratchet_cl::action_guard)]
                        pub fn #guard_fn(&self, #idx_ident: usize) -> bool {
                            #guard_expr_tokens
                        }
                        #[doc(hidden)]
                        #[cfg_attr(ratchet_driver, ratchet_cl::action_rdy)]
                        pub fn #rdy_fn(&self, #idx_ident: usize) -> bool {
                            self.#guard_fn(#idx_ident) && #derived_check
                        }
                        pub fn #ref_fn(
                            #idx_ident: usize,
                        ) -> ::ratchet::MethodRef<Self, #arg_ty, #ret_ty> {
                            let summary = #summary;
                            let idx_rdy = #idx_ident;
                            let idx_call = #idx_ident;
                            ::ratchet::MethodRef::new(
                                #mname_str,
                                ::std::option::Option::Some(#idx_ident),
                                summary,
                                #vis_tokens,
                                ::std::rc::Rc::new(move |rc| rc.borrow().#rdy_fn(idx_rdy)),
                                ::std::rc::Rc::new(move |rc, __args| {
                                    rc.borrow_mut().#mname(idx_call, #(#call_arg_exprs),*)
                                }),
                                #trace_meta,
                            )
                        }
                    ));
                } else {
                    out_methods.push(quote!(
                        #[doc(hidden)]
                        #[cfg_attr(ratchet_driver, ratchet_cl::action_guard)]
                        pub fn #guard_fn(&self) -> bool {
                            #guard_expr_tokens
                        }
                        #[doc(hidden)]
                        #[cfg_attr(ratchet_driver, ratchet_cl::action_rdy)]
                        pub fn #rdy_fn(&self) -> bool {
                            self.#guard_fn() && #derived_check
                        }
                        pub fn #ref_fn() -> ::ratchet::MethodRef<Self, #arg_ty, #ret_ty> {
                            let summary = #summary;
                            ::ratchet::MethodRef::new(
                                #mname_str,
                                ::std::option::Option::None,
                                summary,
                                #vis_tokens,
                                ::std::rc::Rc::new(|rc| rc.borrow().#rdy_fn()),
                                ::std::rc::Rc::new(|rc, __args| {
                                    rc.borrow_mut().#mname(#(#call_arg_exprs),*)
                                }),
                                #trace_meta,
                            )
                        }
                    ));
                }
            }
            MethodKind::Latency => {
                let (cycles, variant) = latency_args
                    .clone()
                    .unwrap_or((1, "pipelined".to_string()));
                let kind_ident = if variant == "pipelined" {
                    format_ident!("Pipelined")
                } else {
                    format_ident!("Multicycle")
                };
                let summary = derived.summary_tokens();
                registrations.push(quote!({
                    let __info = ::ratchet::LatencyInfo {
                        cycles: #cycles,
                        kind: ::ratchet::LatencyKind::#kind_ident,
                    };
                    let __state = ::std::rc::Rc::new(::std::cell::RefCell::new(
                        ::ratchet::LatencyState::<#ret_ty>::new(__info),
                    ));
                    ::ratchet::latency::latency_register(
                        &*rc.borrow() as *const Self as usize,
                        #mname_str,
                        __state.clone(),
                    );
                    let mut __summary = #summary;
                    __summary.field_writes.push(
                        ::ratchet::latency::LatencyInfo::state_field(#mname_str),
                    );
                    let mut __guard = ::ratchet::Summary::new();
                    __guard.field_reads.push(
                        ::ratchet::latency::LatencyInfo::state_field(#mname_str),
                    );
                    reg.method(
                        comp,
                        #mname_str,
                        __summary,
                        __guard,
                        ::std::option::Option::Some(::ratchet::Vis::Pipe),
                        false,
                        #divmod_toks,
                        #notes_toks,
                    );
                    let __advance_state = __state.clone();
                    let __clear_state = __state.clone();
                    reg.latency_raw(
                        comp,
                        #mname_str,
                        __info,
                        ::std::rc::Rc::new(move || __advance_state.borrow_mut().advance()),
                        ::std::rc::Rc::new(move || __clear_state.borrow_mut().clear()),
                        &*__state.borrow() as *const ::ratchet::LatencyState<#ret_ty> as u64,
                    );
                }));
            }
            MethodKind::Pure => {}
        }
    }

    if let Some(first) = errors.into_iter().next() {
        return Err(first);
    }

    let generics = &item_impl.generics;
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    let self_ty = &item_impl.self_ty;
    let impl_attrs = &item_impl.attrs;
    let shims: Vec<TokenStream2> = implements
        .iter()
        .map(|ifc| {
            quote!(
                impl #impl_generics #ifc for #self_ty #where_clause {
                    #(#callee_sigs)*
                }
            )
        })
        .collect();
    let interface_regs: Vec<TokenStream2> = implements
        .iter()
        .map(|ifc| {
            quote!(
                reg.interfaces(comp, <Self as #ifc>::__cl_contracts());
            )
        })
        .collect();

    Ok(quote!(
        #(#impl_attrs)*
        impl #impl_generics #self_ty #where_clause {
            #(#out_methods)*
        }

        #(#shims)*

        impl #impl_generics ::ratchet::ClActions for #self_ty #where_clause {
            fn cl_register_actions(
                rc: ::std::rc::Rc<::std::cell::RefCell<Self>>,
                reg: &mut ::ratchet::Registrar,
                comp: usize,
            ) {
                #(#all_check_refs)*
                #(#registrations)*
                #(#interface_regs)*
            }
        }
    ))
}

// ============================ #[cl_pure] ============================

/// `#[cl_pure]` on a module or an impl block (§2 purity ruling, audit
/// fix A(a)): every function inside is checked — no `static`, no
/// thread-local, no `unsafe`, no interior-mutability types in
/// signatures or locals. Parameters are by value or shared reference,
/// or exactly one `&mut` parameter (the §2 single-field form). Beside
/// every checked function the macro emits a summary-descriptor
/// function `__cl_summary_<name>` deriving, from the checked body,
/// the operation kinds applied through that parameter; generated
/// summary code at a call site `pure::f(&mut self.field, ...)`
/// invokes it to charge those parts to the calling action. Calls
/// inside checked code may target sibling functions, `pure::...`
/// paths, `Self::...`, or associated functions on types whose impl
/// is in the same module; anything else must carry the `pure`
/// segment, exactly as in CL bodies.

/// Checked-code context: sibling functions in the same module and
/// types whose inherent impl is in the same module (their associated
/// functions may be called bare inside the module; from a CL body
/// they still need the `pure::` spelling).
#[derive(Default)]
pub struct PureCtx {
    siblings: Vec<String>,
    impl_types: Vec<String>,
    // Method names of inherent impls in scope, so a capitalized
    // associated helper (`Self::Make(...)`) resolves to its summary
    // descriptor instead of being read as a tuple-variant
    // constructor (`Self::At(...)`).
    impl_methods: Vec<String>,
}

/// What a checked helper does through its tracked parameter(s),
/// derived from its body: operation kinds plus nested checked-helper
/// descriptor paths (helper passing its parameter onward).
#[derive(Default)]
struct PureFnInfo {
    ops: Vec<&'static str>,
    // push() sites through the tracked parameter (§3 ruling A):
    // the descriptor emits one HelperOp::Push per site so derived
    // rdy counts room for all of them.
    push_count: usize,
    nested: Vec<TokenStream2>,
    // Descriptor paths of every checked-helper call in the body
    // (value-returning included), referenced from this function's
    // descriptor so the checked-ness chain is transitive (§2).
    refs: Vec<TokenStream2>,
}

fn descriptor_fn(vis: &Visibility, name: &Ident, info: &PureFnInfo) -> TokenStream2 {
    let desc_name = format_ident!("__cl_summary_{}", name);
    let mut ops: Vec<TokenStream2> = info
        .ops
        .iter()
        // TryConsume is an internal derivation mark (it already
        // charged Consume); it is not a HelperOp. Push is expanded
        // per site below.
        .filter(|op| **op != "TryConsume" && **op != "Push")
        .map(|op| {
            let op_ident = format_ident!("{}", op);
            quote!(::ratchet::HelperOp::#op_ident)
        })
        .collect();
    for _ in 0..info.push_count {
        ops.push(quote!(::ratchet::HelperOp::Push));
    }
    let nested = &info.nested;
    let refs = &info.refs;
    quote!(
        #[doc(hidden)]
        #[allow(non_snake_case)]
        #[cfg_attr(ratchet_driver, ratchet_cl::descriptor)]
        #vis fn #desc_name(
            __cl_s: &mut ::ratchet::Summary,
            __cl_field: &str,
            __cl_elem: ::ratchet::Elem,
        ) {
            #(let _ = #refs
                as fn(&mut ::ratchet::Summary, &str, ::ratchet::Elem);)*
            __cl_s.charge_helper(__cl_field, __cl_elem, &[#(#ops),*]);
            #(#nested(__cl_s, __cl_field, __cl_elem);)*
        }
    )
}

/// `use` inside a #[cl_pure] module: type re-exports only
/// (`pub use super::Token;`, `use ratchet::{Next, Pending};`).
/// Re-exporting a function (`pub use std::fs::read;`) would let an
/// unchecked body answer to a `pure::` spelling; glob imports hide
/// what is imported. Both are rejected. A lowercase leaf is a
/// function/const/module, a capitalized leaf is a type — the same
/// syntactic convention as call paths.
fn check_pure_use(tree: &syn::UseTree) -> syn::Result<()> {
    match tree {
        syn::UseTree::Path(p) => check_pure_use(&p.tree),
        syn::UseTree::Name(n) => {
            if HANDLE_TYPES.contains(&n.ident.to_string().as_str()) {
                Err(Error::new_spanned(
                    n,
                    "interface-only access (§3): wiring type re-exported into a \
                     #[cl_pure] module; helpers take plain values or one own-field \
                     reference, never a subcomponent handle or caller interface",
                ))
            } else if is_capitalized(&n.ident.to_string())
                || n.ident == "const_lit"
            {
                // Type re-exports, plus the `const_lit!` macro
                // (§1 Const<T>): its expansion is an inline const
                // block, checked by rustc, not unchecked code
                // answering to a `pure::` spelling.
                Ok(())
            } else {
                Err(Error::new_spanned(
                    n,
                    "purity (§2): re-exporting a function/const/module from a \
                     #[cl_pure] module would let unchecked code answer to a \
                     `pure::` spelling; only type re-exports are allowed",
                ))
            }
        }
        syn::UseTree::Rename(r) => {
            if HANDLE_TYPES.contains(&r.ident.to_string().as_str()) {
                Err(Error::new_spanned(
                    r,
                    "interface-only access (§3): wiring type re-exported into a \
                     #[cl_pure] module under an alias; helpers take plain values \
                     or one own-field reference, never a subcomponent handle or \
                     caller interface",
                ))
            } else if is_capitalized(&r.ident.to_string())
                && is_capitalized(&r.rename.to_string())
            {
                Ok(())
            } else {
                Err(Error::new_spanned(
                    r,
                    "purity (§2): renamed re-export in a #[cl_pure] module must \
                     rename a type to a type name",
                ))
            }
        }
        syn::UseTree::Group(g) => {
            for t in &g.items {
                check_pure_use(t)?;
            }
            Ok(())
        }
        syn::UseTree::Glob(g) => Err(Error::new_spanned(
            g,
            "purity (§2): glob import in a #[cl_pure] module hides what is imported",
        )),
    }
}

pub fn expand_pure(module: &syn::ItemMod) -> syn::Result<TokenStream2> {
    let Some((_, items)) = &module.content else {
        return Err(Error::new_spanned(
            module,
            "#[cl_pure] requires an inline module body so every function is macro-visible (§2)",
        ));
    };
    check_attrs(&module.attrs)?;
    let mut ctx = PureCtx::default();
    for item in items {
        match item {
            syn::Item::Fn(f) => ctx.siblings.push(f.sig.ident.to_string()),
            syn::Item::Impl(imp) if imp.trait_.is_none() => {
                if let Type::Path(p) = &*imp.self_ty {
                    if let Some(seg) = p.path.segments.last() {
                        ctx.impl_types.push(seg.ident.to_string());
                    }
                }
                for it in &imp.items {
                    if let ImplItem::Fn(m) = it {
                        ctx.impl_methods.push(m.sig.ident.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    let mut out_items: Vec<TokenStream2> = Vec::new();
    for item in items {
        let item_attrs: &[Attribute] = match item {
            syn::Item::Fn(f) => &f.attrs,
            syn::Item::Mod(m) => &m.attrs,
            syn::Item::Impl(i) => &i.attrs,
            syn::Item::Use(u) => &u.attrs,
            syn::Item::Type(t) => &t.attrs,
            syn::Item::Const(c) => &c.attrs,
            syn::Item::Struct(st) => &st.attrs,
            syn::Item::Enum(e) => &e.attrs,
            _ => &[],
        };
        check_attrs(item_attrs)?;
        match item {
            syn::Item::Fn(f) => {
                let info = check_pure_fn(f, &ctx)?;
                let mut f_out = f.clone();
                f_out
                    .attrs
                    .push(syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::pure)]));
                out_items.push(f_out.to_token_stream());
                out_items.push(descriptor_fn(&f.vis, &f.sig.ident, &info));
            }
            syn::Item::Mod(m) => {
                if m.content.is_some() {
                    // Nested module: checked (and descriptors emitted)
                    // with its own sibling context.
                    out_items.push(expand_pure(m)?);
                } else {
                    return Err(Error::new_spanned(
                        m,
                        "#[cl_pure]: nested module must be inline so its functions are macro-visible (§2)",
                    ));
                }
            }
            syn::Item::Impl(imp) => {
                out_items.push(expand_pure_impl(imp, &ctx)?);
            }
            syn::Item::Static(s) => {
                return Err(Error::new_spanned(
                    s,
                    "purity (§2): `static` in a #[cl_pure] module is a mutable global; \
                     pure helpers have no state",
                ));
            }
            syn::Item::Macro(m) => {
                return Err(Error::new_spanned(
                    m,
                    "purity (§2): macro invocation/definition in a #[cl_pure] module; \
                     a macro expansion is unchecked code (thread-local state included)",
                ));
            }
            syn::Item::Use(u) => {
                check_pure_use(&u.tree)?;
                out_items.push(item.to_token_stream());
            }
            syn::Item::Type(t) => {
                if let Some(w) = handle_types_in(&t.ty.to_token_stream()).into_iter().next() {
                    return Err(Error::new_spanned(
                        t,
                        format!(
                            "interface-only access (§3): wiring type `{w}` in #[cl_pure] \
                             type alias; helpers take plain values or one own-field \
                             reference, never a subcomponent handle or caller interface"
                        ),
                    ));
                }
                if let Some(b) = banned_type_in(&t.ty.to_token_stream()) {
                    return Err(Error::new_spanned(
                        t,
                        format!(
                            "purity (§2): interior-mutability type `{b}` in #[cl_pure] type alias"
                        ),
                    ));
                }
                if type_has_dispatch(&t.ty) {
                    return Err(Error::new_spanned(
                        t,
                        "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer type alias                          in #[cl_pure] module",
                    ));
                }
                out_items.push(item.to_token_stream());
            }
            syn::Item::Const(c) => {
                if let Some(w) = handle_types_in(&c.ty.to_token_stream()).into_iter().next() {
                    return Err(Error::new_spanned(
                        c,
                        format!(
                            "interface-only access (§3): wiring type `{w}` in #[cl_pure] \
                             const; wiring is construct-time only"
                        ),
                    ));
                }
                if let Some(b) = banned_type_in(&c.ty.to_token_stream()) {
                    return Err(Error::new_spanned(
                        c,
                        format!(
                            "purity (§2): interior-mutability type `{b}` in #[cl_pure] const"
                        ),
                    ));
                }
                if type_has_dispatch(&c.ty) {
                    return Err(Error::new_spanned(
                        c,
                        "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer const                          in #[cl_pure] module",
                    ));
                }
                // The initializer runs unchecked unless walked: only
                // sibling/pure:: calls and value construction survive
                // the same walk as a function body.
                let mut walk = PureWalk {
                    ctx: &ctx,
                    tracked: Vec::new(),
                    info: PureFnInfo::default(),
                    op_seq: Vec::new(),
                    order: 0,
                };
                walk.expr(&c.expr, false)?;
                out_items.push(item.to_token_stream());
            }
            syn::Item::Struct(s) => {
                for field in &s.fields {
                    if let Some(w) =
                        handle_types_in(&field.ty.to_token_stream()).into_iter().next()
                    {
                        return Err(Error::new_spanned(
                            field,
                            format!(
                                "interface-only access (§3): wiring type `{w}` in \
                                 #[cl_pure] type; helper data types are plain data, \
                                 never a subcomponent handle or caller interface"
                            ),
                        ));
                    }
                    if let Some(b) = banned_type_in(&field.ty.to_token_stream()) {
                        return Err(Error::new_spanned(
                            field,
                            format!(
                                "purity (§2): interior-mutability type `{b}` in #[cl_pure] type"
                            ),
                        ));
                    }
                    if type_has_dispatch(&field.ty) {
                        return Err(Error::new_spanned(
                            field,
                            "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer field                              in #[cl_pure] type",
                        ));
                    }
                }
                out_items.push(item.to_token_stream());
            }
            syn::Item::Enum(e) => {
                for variant in &e.variants {
                    for field in &variant.fields {
                        if let Some(w) =
                            handle_types_in(&field.ty.to_token_stream()).into_iter().next()
                        {
                            return Err(Error::new_spanned(
                                field,
                                format!(
                                    "interface-only access (§3): wiring type `{w}` in \
                                     #[cl_pure] type; helper data types are plain data, \
                                     never a subcomponent handle or caller interface"
                                ),
                            ));
                        }
                        if let Some(b) = banned_type_in(&field.ty.to_token_stream()) {
                            return Err(Error::new_spanned(
                                field,
                                format!(
                                    "purity (§2): interior-mutability type `{b}` in #[cl_pure] type"
                                ),
                            ));
                        }
                        if type_has_dispatch(&field.ty) {
                            return Err(Error::new_spanned(
                                field,
                                "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer field \
                                 in #[cl_pure] type",
                            ));
                        }
                    }
                }
                out_items.push(item.to_token_stream());
            }
            other => {
                return Err(Error::new_spanned(
                    other,
                    "purity (§2): this item kind is not allowed in a #[cl_pure] module; \
                     only checked fns/impls, plain-data types, consts, type aliases, \
                     nested inline modules, and type re-exports are macro-visible",
                ));
            }
        }
    }
    let attrs = &module.attrs;
    let vis = &module.vis;
    let name = &module.ident;
    Ok(quote!(
        #(#attrs)*
        #vis mod #name {
            #(#out_items)*
        }
    ))
}

/// `#[cl_pure]` on a standalone impl block (audit fix A(a)): every
/// method is checked like a module function, and a summary descriptor
/// is emitted as an associated function beside each method, so a CL
/// body can call `pure::Msg::decode(...)` with `Msg` re-exported
/// through a `#[cl_pure]` module.
pub fn expand_pure_impl(imp: &ItemImpl, ctx: &PureCtx) -> syn::Result<TokenStream2> {
    check_attrs(&imp.attrs)?;
    if imp.trait_.is_some() {
        return Err(Error::new_spanned(
            imp,
            "purity (§2): #[cl_pure] applies to inherent impl blocks; trait impl \
             methods are dispatched through the trait, not a checked path",
        ));
    }
    let mut ctx = PureCtx {
        siblings: ctx.siblings.clone(),
        impl_types: ctx.impl_types.clone(),
        impl_methods: ctx.impl_methods.clone(),
    };
    for it in &imp.items {
        if let ImplItem::Fn(m) = it {
            ctx.impl_methods.push(m.sig.ident.to_string());
        }
    }
    if let Type::Path(p) = &*imp.self_ty {
        if let Some(seg) = p.path.segments.last() {
            let name = seg.ident.to_string();
            if !ctx.impl_types.contains(&name) {
                ctx.impl_types.push(name);
            }
        }
    }
    let mut out_items: Vec<TokenStream2> = Vec::new();
    for it in &imp.items {
        match it {
            ImplItem::Fn(m) => {
                let fake = syn::ItemFn {
                    attrs: m.attrs.clone(),
                    vis: m.vis.clone(),
                    sig: m.sig.clone(),
                    block: Box::new(m.block.clone()),
                };
                let info = check_pure_fn(&fake, &ctx)?;
                let mut m_out = m.clone();
                m_out
                    .attrs
                    .push(syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::pure)]));
                out_items.push(syn::ImplItem::Fn(m_out).to_token_stream());
                out_items.push(descriptor_fn(&m.vis, &m.sig.ident, &info));
            }
            ImplItem::Const(c) => {
                if let Some(w) = handle_types_in(&c.ty.to_token_stream()).into_iter().next() {
                    return Err(Error::new_spanned(
                        c,
                        format!(
                            "interface-only access (§3): wiring type `{w}` in #[cl_pure] \
                             const; wiring is construct-time only"
                        ),
                    ));
                }
                if let Some(b) = banned_type_in(&c.ty.to_token_stream()) {
                    return Err(Error::new_spanned(
                        c,
                        format!(
                            "purity (§2): interior-mutability type `{b}` in #[cl_pure] const"
                        ),
                    ));
                }
                if type_has_dispatch(&c.ty) {
                    return Err(Error::new_spanned(
                        c,
                        "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer const \
                         in #[cl_pure] impl",
                    ));
                }
                let mut walk = PureWalk {
                    ctx: &ctx,
                    tracked: Vec::new(),
                    info: PureFnInfo::default(),
                    op_seq: Vec::new(),
                    order: 0,
                };
                walk.expr(&c.expr, false)?;
                out_items.push(it.to_token_stream());
            }
            ImplItem::Type(t) => {
                if let Some(w) = handle_types_in(&t.ty.to_token_stream()).into_iter().next() {
                    return Err(Error::new_spanned(
                        t,
                        format!(
                            "interface-only access (§3): wiring type `{w}` in #[cl_pure] \
                             associated type; helpers take plain values or one \
                             own-field reference, never a subcomponent handle or \
                             caller interface"
                        ),
                    ));
                }
                if let Some(b) = banned_type_in(&t.ty.to_token_stream()) {
                    return Err(Error::new_spanned(
                        t,
                        format!(
                            "purity (§2): interior-mutability type `{b}` in #[cl_pure] associated type"
                        ),
                    ));
                }
                if type_has_dispatch(&t.ty) {
                    return Err(Error::new_spanned(
                        t,
                        "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer associated \
                         type in #[cl_pure] impl",
                    ));
                }
                out_items.push(it.to_token_stream());
            }
            other => {
                return Err(Error::new_spanned(
                    other,
                    "purity (§2): this item kind is not allowed in a #[cl_pure] impl; \
                     only checked methods, consts, and associated types are macro-visible",
                ));
            }
        }
    }
    let attrs = &imp.attrs;
    let generics = &imp.generics;
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    let self_ty = &imp.self_ty;
    Ok(quote!(
        #(#attrs)*
        impl #impl_generics #self_ty #where_clause {
            #(#out_items)*
        }
    ))
}

/// Check one checked function and derive what it does through its
/// tracked parameter: the single `&mut` parameter if it has one,
/// otherwise its shared-reference parameters (a descriptor is only
/// invoked for a `&mut self.field` call site, but a helper passing
/// its `&mut` parameter onward to a shared-reference helper must
/// still charge that helper's reads).
fn check_pure_fn(f: &syn::ItemFn, ctx: &PureCtx) -> syn::Result<PureFnInfo> {
    check_attrs(&f.attrs)?;
    // Interface-only access (§3): a checked helper never takes,
    // returns, or names a subcomponent handle / caller interface —
    // `pure::f(&mut self.child)` and `pure::f(&self.send)` are
    // direct access laundered through a helper. The call-site field
    // touch is also asserted in #[cl_impl]; this closes the helper
    // signature itself (alias-hidden forms: driver signature walk).
    {
        let mut sig_tokens = TokenStream2::new();
        for arg in &f.sig.inputs {
            if let syn::FnArg::Typed(t) = arg {
                sig_tokens.extend(t.ty.to_token_stream());
            }
        }
        if let syn::ReturnType::Type(_, ty) = &f.sig.output {
            sig_tokens.extend(ty.to_token_stream());
        }
        for (what, tokens) in [
            ("signature", sig_tokens),
            ("body", f.block.to_token_stream()),
        ] {
            let wiring = handle_types_in(&tokens);
            if !wiring.is_empty() {
                return Err(Error::new_spanned(
                    &f.sig,
                    format!(
                        "interface-only access (§3): wiring type `{}` in {what} of \
                         #[cl_pure] helper `{}`; helpers take plain values or one \
                         own-field reference — reach children through a #[caller] \
                         interface in the calling action, or read them from \
                         testbench code via borrow()",
                        wiring.join("/"),
                        f.sig.ident
                    ),
                ));
            }
        }
    }
    if f.sig.unsafety.is_some() {
        return Err(Error::new_spanned(
            &f.sig,
            "purity (§2): `unsafe fn` in #[cl_pure] code",
        ));
    }
    let mut mut_params: Vec<String> = Vec::new();
    let mut ref_params: Vec<String> = Vec::new();
    for arg in &f.sig.inputs {
        match arg {
            syn::FnArg::Receiver(r) => {
                if r.mutability.is_some() {
                    return Err(Error::new_spanned(
                        r,
                        "purity (§2): `&mut self` method in #[cl_pure] code; \
                         pure helpers take values, shared references, or one \
                         explicit `&mut` field parameter",
                    ));
                }
            }
            syn::FnArg::Typed(t) => {
                if type_has_dispatch(&t.ty) {
                    return Err(Error::new_spanned(
                        t,
                        "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer parameter \
                         in #[cl_pure] signature",
                    ));
                }
                if let Some(b) = banned_type_in(&t.ty.to_token_stream()) {
                    return Err(Error::new_spanned(
                        t,
                        format!(
                            "purity (§2): interior-mutability type `{b}` in #[cl_pure] signature"
                        ),
                    ));
                }
                if let Type::Reference(r) = &*t.ty {
                    if let syn::Pat::Ident(p) = &*t.pat {
                        if r.mutability.is_some() {
                            mut_params.push(p.ident.to_string());
                        } else {
                            ref_params.push(p.ident.to_string());
                        }
                    }
                }
            }
        }
    }
    if mut_params.len() > 1 {
        return Err(Error::new_spanned(
            &f.sig,
            "purity (§2): a #[cl_pure] function takes at most one `&mut` \
             parameter — the single field named at the call site \
             (`pure::f(&mut self.field, ...)`); two `&mut` parameters would \
             hide the second field's effects from the derived summary",
        ));
    }
    if let syn::ReturnType::Type(_, ty) = &f.sig.output {
        if type_has_dispatch(ty) {
            return Err(Error::new_spanned(
                ty,
                "purity (§2): dyn/fn-pointer/impl-Trait/raw-pointer return type \
                 in #[cl_pure] signature",
            ));
        }
        if let Some(b) = banned_type_in(&ty.to_token_stream()) {
            return Err(Error::new_spanned(
                ty,
                format!("purity (§2): interior-mutability type `{b}` in #[cl_pure] return type"),
            ));
        }
        if ty.to_token_stream().to_string().contains("& mut") {
            return Err(Error::new_spanned(
                ty,
                "purity (§2): a #[cl_pure] function may not return a `&mut` \
                 reference; the field reference must not escape the checked body",
            ));
        }
    }
    let tracked = if mut_params.is_empty() {
        ref_params
    } else {
        mut_params
    };
    let mut walk = PureWalk {
        ctx,
        tracked,
        info: PureFnInfo::default(),
        op_seq: Vec::new(),
        order: 0,
    };
    walk.block(&f.block, true)?;
    walk.finalize();
    Ok(walk.info)
}

struct PureWalk<'a> {
    ctx: &'a PureCtx,
    tracked: Vec<String>,
    info: PureFnInfo,
    // (op, top_level, order) for consume-before-set derivation.
    op_seq: Vec<(&'static str, bool, usize)>,
    order: usize,
}

impl PureWalk<'_> {
    fn push_op(&mut self, op: &'static str, top: bool) {
        if !self.info.ops.contains(&op) {
            self.info.ops.push(op);
        }
        self.order += 1;
        let order = self.order;
        self.op_seq.push((op, top, order));
    }

    fn finalize(&mut self) {
        // §3 consume-before-set inside the helper: a top-level
        // try_consume() dominating every set frees the slot on every
        // path, so the caller's derived rdy excludes it. Likewise a
        // top-level drain() dominating every push empties the batch
        // on every path (§3 ruling A).
        let sets: Vec<usize> = self
            .op_seq
            .iter()
            .filter(|(op, _, _)| *op == "Set" || *op == "Push")
            .map(|(_, _, o)| *o)
            .collect();
        // Only the try_consume/drain forms free unconditionally; a
        // plain consume() needs a guard validity test the helper
        // cannot see, so it is not excluded here.
        let freed = !sets.is_empty()
            && self.op_seq.iter().any(|(op, top, o)| {
                (*op == "TryConsume" || *op == "Drain")
                    && *top
                    && sets.iter().all(|s| o < s)
            });
        if freed && !self.info.ops.contains(&"ConsumeBeforeSet") {
            self.info.ops.push("ConsumeBeforeSet");
        }
    }

    fn is_tracked(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Path(p) => p
                .path
                .get_ident()
                .map(|i| self.tracked.iter().any(|t| t == &i.to_string()))
                .unwrap_or(false),
            Expr::Paren(p) => self.is_tracked(&p.expr),
            Expr::Group(g) => self.is_tracked(&g.expr),
            _ => false,
        }
    }

    /// Root identifier of a place expression (`out`, `*out`,
    /// `out.field`, `out[i]`), if it is rooted at a tracked parameter
    /// through field/index/deref steps only.
    fn tracked_root(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Field(f) => self.tracked_root(&f.base),
            Expr::Index(i) => self.tracked_root(&i.expr),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => {
                self.tracked_root(&u.expr)
            }
            Expr::Paren(p) => self.tracked_root(&p.expr),
            Expr::Group(g) => self.tracked_root(&g.expr),
            _ => self.is_tracked(expr),
        }
    }

    fn mentions_tracked(&self, tokens: &TokenStream2) -> bool {
        tokens.to_string().split_whitespace().any(|t| {
            self.tracked
                .iter()
                .any(|p| t == p || t.trim_matches(|c: char| !c.is_alphanumeric() && c != '_') == p)
        })
    }

    fn block(&mut self, block: &syn::Block, top: bool) -> syn::Result<()> {
        for stmt in &block.stmts {
            match stmt {
                syn::Stmt::Item(syn::Item::Static(s)) => {
                    return Err(Error::new_spanned(
                        s,
                        "purity (§2): `static` inside a #[cl_pure] function is a mutable \
                         global; pure helpers have no state",
                    ));
                }
                syn::Stmt::Item(item) => {
                    return Err(Error::new_spanned(
                        item,
                        "purity (§2): item declarations (fn/static/mod/use/type/const) \
                         inside a #[cl_pure] function are not macro-visible",
                    ));
                }
                syn::Stmt::Local(local) => {
                    if let syn::Pat::Type(pt) = &local.pat {
                        if let Some(b) = banned_type_in(&pt.ty.to_token_stream()) {
                            return Err(Error::new_spanned(
                                pt,
                                format!(
                                    "purity (§2): interior-mutability type `{b}` in #[cl_pure] local"
                                ),
                            ));
                        }
                    }
                    if let Some(init) = &local.init {
                        self.expr(&init.expr, top)?;
                        if let Some((_, diverge)) = &init.diverge {
                            self.expr(diverge, false)?;
                        }
                    }
                }
                syn::Stmt::Expr(e, _) => self.expr(e, top)?,
                syn::Stmt::Macro(m) => {
                    for e in check_macro(&m.mac)? {
                        self.expr(&e, false)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn expr(&mut self, expr: &Expr, top: bool) -> syn::Result<()> {
        // Banned type names anywhere in the expression (constructors,
        // casts, turbofish): RefCell::new(..) etc.
        if let Some(b) = banned_type_in(&expr.to_token_stream()) {
            return Err(Error::new_spanned(
                expr,
                format!("purity (§2): interior-mutability type `{b}` in #[cl_pure] code"),
            ));
        }
        match expr {
            Expr::Unsafe(u) => Err(Error::new_spanned(
                u,
                "purity (§2): `unsafe` block in a #[cl_pure] function",
            )),
            Expr::Call(c) => self.call(c, top),
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                if method == "probe_value" {
                    return Err(Error::new_spanned(
                        expr,
                        "probe payload (spec §1): `.probe_value()` in a #[cl_pure] helper reads a ProbeVal<T> tag back into design logic; probe payload is write/transform-only in design code and is read from testbench code only",
                    ));
                }
                if matches!(method.as_str(), "borrow" | "borrow_mut") {
                    return Err(Error::new_spanned(
                        expr,
                        format!(
                            "interface-only access (§3): `.{method}()` in a #[cl_pure] \
                             helper reaches a subcomponent directly; helpers take \
                             plain values or a single own-field reference — reach \
                             children through a #[caller] interface in the calling \
                             action, or read them from testbench code via borrow()"
                        ),
                    ));
                }
                let tracked_recv = self.tracked_root(&mc.receiver);
                if tracked_recv {
                    // Rooted at the tracked parameter through
                    // index/field/deref steps (`a[i].set(..)`,
                    // `(*batch).push(..)`): the op charges the
                    // tracked field exactly as the bare-parameter
                    // form does. (Exact-path-only matching left
                    // indexed batch/poison ops uncharged once the
                    // plain-local tier admitted their names.)
                    let op = match method.as_str() {
                        "set" => Some("Set"),
                        // Batch ops (§1 ruling A) through the tracked
                        // parameter, charged like their slot analogues.
                        "push" => Some("Push"),
                        "drain" | "clear" => Some("Drain"),
                        "len" | "is_empty" | "is_full" | "capacity" => {
                            Some("ControlTest")
                        }
                        "consume" => Some("Consume"),
                        "try_consume" => Some("TryConsume"),
                        "peek" => Some("Peek"),
                        "valid" => Some("ValidTest"),
                        "consumed" => Some("ConsumedTest"),
                        "peek_mut" => Some("PayloadWrite"),
                        "take" => Some("Take"),
                        "get" | "is_init" => Some("Get"),
                        _ if is_read_method(&method) => Some("Read"),
                        // Any other mutating container method rooted
                        // at the tracked parameter is a whole-field
                        // write charge, not an invisible mutation.
                        _ if is_local_mut_method(&method) => Some("Write"),
                        _ => None,
                    };
                    match op {
                        Some("TryConsume") => {
                            // Charges as a consume write, plus its own
                            // mark for consume-before-set derivation.
                            self.push_op("Consume", top);
                            self.push_op("TryConsume", top);
                        }
                        Some("Push") => {
                            self.info.push_count += 1;
                            self.push_op("Push", top);
                        }
                        Some(op) => self.push_op(op, top),
                        None => {
                            // Probe force/release/sample on a
                            // handle parameter (Q7): name it --
                            // force is a testbench action between
                            // ticks, never checked code.
                            if matches!(
                                method.as_str(),
                                "force" | "release" | "sample" | "forced"
                            ) {
                                return Err(Error::new_spanned(
                                    expr,
                                    format!(
                                        "probe force/release (spec probe layers Q7): `.{method}()` in checked code; force/release/sample are testbench actions between ticks via ProbeHandle, never inside an action, callee, guard, or pure helper"
                                    ),
                                ));
                            }
                            return Err(Error::new_spanned(
                                expr,
                                format!(
                                    "purity (§2): method `.{method}()` on the tracked \
                                     parameter in #[cl_pure] code is not a slot operation \
                                     or a whitelisted pure method"
                                ),
                            ));
                        }
                    }
                } else {
                    let root = root_path(&mc.receiver);
                    let static_root = matches!(&root, Some(segs) if segs.len() == 1 && is_screaming(&segs[0]));
                    if static_root {
                        return Err(Error::new_spanned(
                            expr,
                            "purity (§2): method call on a static/global in #[cl_pure] code",
                        ));
                    }
                    if !(is_read_method(&method) || is_local_mut_method(&method)) {
                        return Err(Error::new_spanned(
                            expr,
                            format!(
                                "purity (§2): method `.{method}()` in #[cl_pure] code is not \
                                 a whitelisted pure method; a method body is unchecked \
                                 code behind a receiver"
                            ),
                        ));
                    }
                    self.expr(&mc.receiver, false)?;
                }
                // Index expressions inside a tracked receiver
                // (`a[pure::idx()].set(..)`) are checked like any
                // other subexpression. (A plain receiver was
                // already walked whole above.)
                if tracked_recv {
                    let mut recv = &*mc.receiver;
                    loop {
                        match recv {
                            Expr::Index(ix) => {
                                self.expr(&ix.index, false)?;
                                recv = &ix.expr;
                            }
                            Expr::Field(f) => recv = &f.base,
                            Expr::Paren(p) => recv = &p.expr,
                            Expr::Group(g) => recv = &g.expr,
                            Expr::Unary(u) => recv = &u.expr,
                            _ => break,
                        }
                    }
                }
                for a in &mc.args {
                    self.call_arg(a, None)?;
                }
                Ok(())
            }
            Expr::Assign(a) => {
                if self.tracked_root(&a.left) {
                    self.push_op("Write", top);
                    if let Expr::Index(idx) = &*a.left {
                        self.expr(&idx.index, false)?;
                    }
                } else {
                    self.expr(&a.left, false)?;
                }
                self.expr(&a.right, false)
            }
            Expr::Binary(b) => {
                let is_assign = matches!(
                    b.op,
                    syn::BinOp::AddAssign(_)
                        | syn::BinOp::SubAssign(_)
                        | syn::BinOp::MulAssign(_)
                        | syn::BinOp::DivAssign(_)
                        | syn::BinOp::RemAssign(_)
                        | syn::BinOp::BitXorAssign(_)
                        | syn::BinOp::BitAndAssign(_)
                        | syn::BinOp::BitOrAssign(_)
                        | syn::BinOp::ShlAssign(_)
                        | syn::BinOp::ShrAssign(_)
                );
                if is_assign && self.tracked_root(&b.left) {
                    self.push_op("Read", top);
                    self.push_op("Write", top);
                } else {
                    self.expr(&b.left, false)?;
                }
                self.expr(&b.right, false)
            }
            Expr::Reference(r) => {
                if let Some(segs) = root_path(&r.expr) {
                    if !is_const_like_root(&segs) && (segs.len() > 1 || is_screaming(&segs[0])) {
                        return Err(Error::new_spanned(
                            expr,
                            "purity (§2): reference to a static/global in #[cl_pure] code",
                        ));
                    }
                }
                if self.tracked_root(&r.expr) {
                    // A reference to the tracked parameter escaping
                    // into a local / return / data structure: its
                    // later uses are invisible. Direct call arguments
                    // are intercepted in call_arg and never reach here.
                    if r.mutability.is_some() {
                        self.push_op("All", false);
                    } else {
                        self.push_op("Read", false);
                    }
                    Ok(())
                } else {
                    self.expr(&r.expr, false)
                }
            }
            Expr::Path(_) => {
                if let Some(e) = check_path_expr(expr) {
                    return Err(e);
                }
                if self.is_tracked(expr) {
                    // Bare parameter value (aliasing / moving the
                    // reborrow): later uses through the alias are
                    // invisible, charge conservatively. Call arguments
                    // and method receivers are intercepted earlier.
                    self.push_op("All", false);
                }
                Ok(())
            }
            Expr::Unary(u) => {
                if matches!(u.op, syn::UnOp::Deref(_)) && self.is_tracked(&u.expr) {
                    self.push_op("Read", top);
                    Ok(())
                } else {
                    self.expr(&u.expr, false)
                }
            }
            Expr::Block(b) => self.block(&b.block, false),
            Expr::If(i) => {
                self.expr(&i.cond, false)?;
                self.block(&i.then_branch, false)?;
                if let Some((_, e)) = &i.else_branch {
                    self.expr(e, false)?;
                }
                Ok(())
            }
            Expr::Match(m) => {
                self.expr(&m.expr, false)?;
                for arm in &m.arms {
                    if let Some((_, guard)) = &arm.guard {
                        self.expr(guard, false)?;
                    }
                    self.expr(&arm.body, false)?;
                }
                Ok(())
            }
            Expr::ForLoop(f) => {
                // Header executes once: see Deriver::walk_expr.
                self.expr(&f.expr, top)?;
                self.block(&f.body, false)
            }
            Expr::While(w) => {
                self.expr(&w.cond, false)?;
                self.block(&w.body, false)
            }
            Expr::Loop(l) => self.block(&l.body, false),
            Expr::Return(r) => match &r.expr {
                Some(e) => self.expr(e, false),
                None => Ok(()),
            },
            Expr::Tuple(t) => {
                for e in &t.elems {
                    self.expr(e, false)?;
                }
                Ok(())
            }
            Expr::Array(a) => {
                for e in &a.elems {
                    self.expr(e, false)?;
                }
                Ok(())
            }
            Expr::Repeat(r) => {
                self.expr(&r.expr, false)?;
                self.expr(&r.len, false)
            }
            Expr::Struct(s) => {
                for f in &s.fields {
                    self.expr(&f.expr, false)?;
                }
                if let Some(rest) = &s.rest {
                    self.expr(rest, false)?;
                }
                Ok(())
            }
            Expr::Field(f) => {
                if let Some(segs) = root_path(expr) {
                    if !is_const_like_root(&segs) && (segs.len() > 1 || is_screaming(&segs[0])) {
                        return Err(Error::new_spanned(
                            expr,
                            "purity (§2): field access rooted at a static/global \
                             path in #[cl_pure] code",
                        ));
                    }
                }
                if self.tracked_root(expr) {
                    self.push_op("Read", top);
                    Ok(())
                } else {
                    self.expr(&f.base, false)
                }
            }
            Expr::Index(i) => {
                if let Some(segs) = root_path(expr) {
                    if !is_const_like_root(&segs) && (segs.len() > 1 || is_screaming(&segs[0])) {
                        return Err(Error::new_spanned(
                            expr,
                            "purity (§2): index access rooted at a static/global \
                             path in #[cl_pure] code",
                        ));
                    }
                }
                if self.tracked_root(expr) {
                    self.push_op("Read", top);
                } else {
                    self.expr(&i.expr, false)?;
                }
                self.expr(&i.index, false)
            }
            Expr::Cast(c) => self.expr(&c.expr, false),
            Expr::Paren(p) => self.expr(&p.expr, top),
            Expr::Group(g) => self.expr(&g.expr, top),
            Expr::Try(t) => self.expr(&t.expr, false),
            Expr::Let(l) => self.expr(&l.expr, false),
            Expr::Closure(c) => {
                if self.mentions_tracked(&c.body.to_token_stream()) {
                    // A closure capturing the parameter may escape;
                    // charge conservatively as well as walking it.
                    self.push_op("All", false);
                }
                self.expr(&c.body, false)
            }
            Expr::Range(r) => {
                if let Some(e) = &r.start {
                    self.expr(e, false)?;
                }
                if let Some(e) = &r.end {
                    self.expr(e, false)?;
                }
                Ok(())
            }
            Expr::Macro(m) => {
                for e in check_macro(&m.mac)? {
                    self.expr(&e, false)?;
                }
                Ok(())
            }
            Expr::Async(a) => {
                let _ = a;
                Err(Error::new_spanned(
                    expr,
                    "purity (§2): async block in a #[cl_pure] function",
                ))
            }
            Expr::Await(_) => Err(Error::new_spanned(
                expr,
                "purity (§2): `.await` in a #[cl_pure] function",
            )),
            Expr::Yield(_) => Err(Error::new_spanned(
                expr,
                "purity (§2): `yield` in a #[cl_pure] function",
            )),
            _ => Ok(()),
        }
    }

    /// One call argument. If it passes the tracked parameter onward
    /// (`slot`, `&slot`, `&mut slot`, `&mut *slot`) to a checked
    /// helper, record that helper's descriptor as nested; the charge
    /// flows through. `desc` is `None` for non-helper calls
    /// (constructors, method calls), where passing the parameter is a
    /// plain read.
    fn call_arg(&mut self, arg: &Expr, desc: Option<TokenStream2>) -> syn::Result<()> {
        let passes_tracked = match arg {
            Expr::Reference(r) => self.tracked_root(&r.expr),
            _ => self.is_tracked(arg),
        };
        if passes_tracked {
            match desc {
                Some(d) => {
                    if !self.info.nested.iter().any(|n| n.to_string() == d.to_string()) {
                        self.info.nested.push(d);
                    }
                }
                None => self.push_op("Read", false),
            }
            Ok(())
        } else {
            self.expr(arg, false)
        }
    }

    fn call(&mut self, c: &syn::ExprCall, _top: bool) -> syn::Result<()> {
        // Resolve the call target to a descriptor path, if it is a
        // checked helper: sibling fn, `pure::...` path, `Self::...`,
        // or an associated fn on a type whose impl is in this module.
        let segs = call_path_segs(&c.func);
        let desc: Option<TokenStream2> = match &segs {
            // Known checked helpers first, capitalized or not: a
            // sibling fn, or an associated fn of an impl in scope
            // (`Self::Make(...)` is a helper, `Self::At(...)` below
            // is a variant — the impl's method list decides).
            Some(segs) if segs.len() == 1 && self.ctx.siblings.contains(&segs[0]) => {
                let d = format_ident!("__cl_summary_{}", segs[0]);
                Some(quote!(#d))
            }
            Some(segs)
                if segs.len() == 2
                    && (segs[0] == "Self" || self.ctx.impl_types.contains(&segs[0]))
                    && self.ctx.impl_methods.contains(&segs[1]) =>
            {
                let ty = format_ident!("{}", segs[0]);
                let d = format_ident!("__cl_summary_{}", segs[1]);
                Some(quote!(#ty::#d))
            }
            // Value constructor: tuple variant / tuple struct. No
            // descriptor; payload arguments are walked directly.
            // `pure::Make(...)` (one capitalized segment after the
            // pure segment) stays a helper call below.
            Some(segs)
                if is_constructor_segs(segs)
                    && !(segs.len() == 2 && segs[0] == "pure") =>
            {
                None
            }
            Some(segs)
                if segs.len() >= 2
                    && segs[..segs.len() - 1].iter().any(|s| s == "pure") =>
            {
                descriptor_path(&c.func)
            }
            Some(segs)
                if segs.len() == 2
                    && (segs[0] == "Self" || self.ctx.impl_types.contains(&segs[0])) =>
            {
                let ty = format_ident!("{}", segs[0]);
                let d = format_ident!("__cl_summary_{}", segs[1]);
                Some(quote!(#ty::#d))
            }
            _ => {
                if let Some(e) = check_call_target(&c.func) {
                    return Err(e);
                }
                None
            }
        };
        if let Some(d) = &desc {
            if !self.info.refs.iter().any(|r| r.to_string() == d.to_string()) {
                self.info.refs.push(d.clone());
            }
        }
        for a in &c.args {
            self.call_arg(a, desc.clone())?;
        }
        Ok(())
    }
}

// ============================ macro-error tests ============================
// Compile-fail mechanism (lightest that fits): the expand functions
// return Err, which the proc-macro entry points turn into
// to_compile_error(). Asserting the Err message here asserts the
// compile error a user sees, without a trybuild dependency.
#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    fn component_err(ts: TokenStream2) -> String {
        let comp: CompStruct = syn::parse2(ts).expect("parse component");
        expand_component(&comp)
            .err()
            .expect("expansion must fail")
            .to_string()
    }

    #[test]
    fn structured_summaries_match_registration_shape() {
        // Batch 5b: derive_impl_summaries is the structured
        // form of the registration data expand_impl emits.
        let imp: ItemImpl = syn::parse_quote!(
            impl C {
                #[callee(rdy = !self.req.valid(), vis = bypass)]
                pub fn enq(&mut self, v: u8) {
                    self.req.set(v);
                    self.out.push(v);
                }
                #[latency(3, pipelined)]
                pub fn alu(&self, v: u8) -> u8 {
                    v + 1
                }
                #[once]
                pub fn drain(&mut self) {
                    if self.req.valid() {
                        let _ = self.req.consume();
                    }
                }
            }
        );
        let sums = derive_impl_summaries(&imp).expect("derive summaries");
        assert_eq!(sums.len(), 3);
        let enq = &sums[0];
        assert_eq!(enq.kind, "callee");
        assert_eq!(enq.vis.as_deref(), Some("bypass"));
        assert!(enq.guard.is_some());
        assert_eq!(enq.guard_summary.valid_tests.len(), 1);
        assert_eq!(enq.summary.set_writes.len(), 2);
        assert_eq!(enq.summary.batch_pushes.len(), 1);
        assert_eq!(enq.summary.batch_checks.len(), 1);
        assert_eq!(enq.summary.batch_checks[0].initial, 1);
        let alu = &sums[1];
        assert_eq!(alu.kind, "latency");
        assert_eq!(alu.latency, Some((3, "pipelined".to_string())));
        assert_eq!(alu.vis.as_deref(), Some("pipe"));
        assert_eq!(alu.summary.field_writes, vec!["__latency_alu".to_string()]);
        assert_eq!(alu.guard_summary.field_reads, vec!["__latency_alu".to_string()]);
        let drain = &sums[2];
        assert_eq!(drain.summary.valid_tests.len(), 1);
        assert_eq!(drain.summary.consume_writes.len(), 1);
        // Summary tokens render the registration block.
        let toks = enq.summary.summary_tokens().to_string();
        assert!(toks.contains("set_writes"), "{toks}");
        assert!(toks.contains("batch_pushes"), "{toks}");
    }

    #[test]
    fn pure_fn_ops_structured() {
        let f: syn::ItemFn = syn::parse_quote!(
            pub fn step(slot: &mut Pending<u8>, v: u8) {
                if slot.valid() {
                    let _ = slot.consume();
                }
                slot.set(v);
            }
        );
        let ops = derive_pure_fn_ops(&f, &[], &[], &[]).expect("pure ops");
        assert!(ops.ops.iter().any(|o| o == "ValidTest"), "{ops:?}");
        assert!(ops.ops.iter().any(|o| o == "Set"), "{ops:?}");
    }

    #[test]
    fn totality_axiom_marker_validation() {
        // Tier 2 totality / axiom markers: bare
        // #[never_panics] / #[total] on callee/once/commit,
        // #[axiom] (bare or name = "...") on callee with
        // ensures. Everything else refuses by name at macro
        // time; markers are stripped from the expansion.
        let ok = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[callee]
                    #[total]
                    #[requires(true)]
                    #[ensures(ok)]
                    pub fn enq(&mut self, v: u8) {
                        self.req.set(v);
                    }
                    #[callee]
                    #[axiom(name = "ffi_echo")]
                    #[never_panics]
                    #[ensures(ok)]
                    pub fn ffi(&mut self, v: u8) {
                        self.req.set(v);
                    }
                    #[once]
                    #[never_panics]
                    pub fn drain(&mut self) {}
                    #[commit]
                    #[total]
                    pub fn up(&mut self) {}
                }
            ),
        )
        .expect("totality/axiom expansion ok")
        .to_string();
        for marker in ["never_panics", "total", "axiom"] {
            assert!(!ok.contains(marker), "marker {marker} stripped: {ok}");
        }
        let cases: Vec<(TokenStream2, &str)> = vec![
            (
                quote!(impl C {
                    #[once]
                    #[axiom]
                    #[ensures(ok)]
                    pub fn go(&mut self) {}
                }),
                "#[axiom] contracts apply to #[callee] methods only",
            ),
            (
                quote!(impl C {
                    #[callee]
                    #[axiom]
                    pub fn go(&mut self) {}
                }),
                "#[axiom] needs an #[ensures]",
            ),
            (
                quote!(impl C {
                    #[total]
                    pub fn helper(&mut self) {}
                }),
                "not pure helpers",
            ),
            (
                quote!(impl C {
                    #[callee]
                    #[total(3)]
                    pub fn go(&mut self) {}
                }),
                "#[total] takes no arguments or variant",
            ),
            (
                quote!(impl C {
                    #[callee]
                    #[total]
                    #[total]
                    pub fn go(&mut self) {}
                }),
                "duplicate #[total]",
            ),
            (
                quote!(impl C {
                    #[callee]
                    #[axiom(name = "not a name!")]
                    #[ensures(ok)]
                    pub fn go(&mut self) {}
                }),
                "not a flat listing name",
            ),
        ];
        for (ts, needle) in cases {
            let msg = expand_impl_item(quote!(), ts)
                .err()
                .unwrap_or_else(|| panic!("must refuse ({needle})"))
                .to_string();
            assert!(msg.contains(needle), "{needle}: {msg}");
            assert!(msg.contains("named refusal"), "{msg}");
        }
        // Outside #[cl_impl] the marker macros validate
        // argument shape and pass the item through.
        expand_totality_attr_item("total", quote!(), quote!(fn f() {}))
            .expect("bare total passes through");
        let msg = expand_totality_attr_item("total", quote!(3), quote!(fn f() {}))
            .err()
            .expect("total with arguments refuses")
            .to_string();
        assert!(
            msg.contains("#[total] takes no arguments or variant"),
            "{msg}"
        );
        expand_totality_attr_item(
            "total",
            quote!(variant = x),
            quote!(fn f() {}),
        )
        .expect("total variant passes through");
        // Variant-marked pure helper inside #[cl_impl] is
        // accepted (loop marker only) and stripped.
        let ok = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[total(variant = sig)]
                    pub fn helper(&mut self) {}
                }
            ),
        )
        .expect("variant helper expansion ok")
        .to_string();
        assert!(!ok.contains("variant"), "marker stripped: {ok}");
        expand_totality_attr_item(
            "axiom",
            quote!(name = "ffi_echo"),
            quote!(fn f() {}),
        )
        .expect("named axiom passes through");
    }

    #[test]
    fn probe_field_parse_and_errors() {
        // Probe layers (§1 Q6/Q9): separate computed field,
        // flat layer string, Probe<T> type, no defaults.
        let comp: CompStruct = syn::parse2(quote!(
            pub struct C {
                #[state(default = 0)]
                pub pc: u64,
                pub base: u64,
                #[probe(layer = "debug", expr = self.pc + self.base)]
                pub pc_probe: Probe<u64>,
            }
        ))
        .expect("parse component");
        let out = expand_component(&comp)
            .expect("probe expansion ok")
            .to_string();
        assert!(out.contains("__cl_probe_pc_probe"), "{out}");
        assert!(out.contains("field_probe"), "{out}");
        assert!(out.contains("Probe"), "{out}");

        for (ts, needle) in [
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(expr = self.pc)]
                        pub p: Probe<u64>,
                    }
                ),
                "layer",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(layer = "debug")]
                        pub p: Probe<u64>,
                    }
                ),
                "expr",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(layer = "de bug", expr = self.pc)]
                        pub p: Probe<u64>,
                    }
                ),
                "flat",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(layer = "debug", expr = self.pc)]
                        pub p: u64,
                    }
                ),
                "Probe<T>",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(layer = "debug", expr = self.pc, default = 0)]
                        pub p: Probe<u64>,
                    }
                ),
                "probe",
            ),
        ] {
            // Parse-time and expansion-time errors both surface
            // as the compile error a user sees.
            let msg = match syn::parse2::<CompStruct>(ts) {
                Ok(comp) => expand_component(&comp)
                    .err()
                    .expect("expansion must fail")
                    .to_string(),
                Err(e) => e.to_string(),
            };
            assert!(msg.contains(needle), "{needle}: {msg}");
        }
    }

    #[test]
    fn ghost_field_and_update_errors() {
        // Tier 2 ghost state: field marker + class code 7,
        // default required, wiring types refused.
        let comp: CompStruct = syn::parse2(quote!(
            pub struct C {
                #[state(default = 0)]
                pub count: u32,
                #[ghost(default = 0)]
                pub hist: i64,
            }
        ))
        .expect("parse component");
        let out = expand_component(&comp)
            .expect("ghost expansion ok")
            .to_string();
        assert!(out.contains("field_ghost"), "{out}");
        assert!(out.contains("__CL_FIELD_CLASS_hist : u8 = 7"), "{out}");
        assert!(out.contains("Ghost"), "{out}");
        for (ts, needle) in [
            (
                quote!(
                    pub struct C {
                        #[ghost]
                        pub hist: i64,
                    }
                ),
                "requires default",
            ),
            (
                quote!(
                    pub struct C {
                        #[ghost(default = 0)]
                        pub hist: Pending<u8>,
                    }
                ),
                "ghost",
            ),
            (
                quote!(
                    pub struct C {
                        #[ghost(default = 0, layer = "x")]
                        pub hist: i64,
                    }
                ),
                "unknown #[ghost] argument",
            ),
        ] {
            let msg = match syn::parse2::<CompStruct>(ts) {
                Ok(comp) => expand_component(&comp)
                    .err()
                    .expect("expansion must fail")
                    .to_string(),
                Err(e) => e.to_string(),
            };
            assert!(msg.contains(needle), "{needle}: {msg}");
        }
        // ghost! in a callee body: summary carries no touch
        // for the ghost field; the class assertion requires
        // class 7. A plain read of the field asserts class
        // != 7 (compile error naming ghost state).
        let out = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[callee]
                    pub fn inc(&mut self) {
                        ghost!(self.hist += 1);
                    }
                }
            ),
        )
        .expect("ghost update expansion ok")
        .to_string();
        assert!(out.contains("__CL_IFC_inc_hist_ghost"), "{out}");
        assert!(out.contains("== 7"), "{out}");
        let out = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[callee]
                    pub fn peek_hist(&mut self) -> i64 {
                        self.hist
                    }
                }
            ),
        )
        .expect("read expansion ok (const assertion fires)")
        .to_string();
        assert!(out.contains("!= 7"), "{out}");
        assert!(out.contains("ghost"), "{out}");
        // ghost! in a pure method / guard: named error.
        let msg = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    pub fn helper(&mut self) {
                        ghost!(self.hist += 1);
                    }
                }
            ),
        )
        .err()
        .expect("pure ghost must fail")
        .to_string();
        assert!(msg.contains("pure method"), "{msg}");
        // Slot effect inside ghost! RHS: named error.
        let msg = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[callee]
                    pub fn inc(&mut self) {
                        ghost!(self.hist = self.req.consume() as i64);
                    }
                }
            ),
        )
        .err()
        .expect("ghost RHS effect must fail")
        .to_string();
        assert!(msg.contains("ghost! RHS calls"), "{msg}");
        // Value spec signature: integer return accepted,
        // non-scalar refused by name.
        expand_spec_item(quote!(
            pub fn room(count: u32, cap: u32) -> u32 { cap - count }
        ))
        .expect("value spec ok");
        let msg = expand_spec_item(quote!(
            pub fn bad(x: u32) -> f32 { x as f32 }
        ))
        .err()
        .expect("bad spec return must fail")
        .to_string();
        assert!(msg.contains("value spec"), "{msg}");
    }

    #[test]
    fn stateful_probe_parse_update_and_read_ban() {
        // Stateful probe: ProbeState<T> storage, class code 8,
        // driver marker field_probe_state, reset hook.
        let comp: CompStruct = syn::parse2(quote!(
            pub struct C {
                #[state(default = 0)]
                pub pc: u64,
                #[probe(state, layer = "perf", default = 0)]
                pub cycles: ProbeState<u64>,
            }
        ))
        .expect("parse component");
        let out = expand_component(&comp)
            .expect("stateful probe expansion ok")
            .to_string();
        assert!(out.contains("field_probe_state"), "{out}");
        assert!(out.contains("__CL_FIELD_CLASS_cycles : u8 = 8"), "{out}");
        assert!(out.contains("ProbeState"), "{out}");
        assert!(out.contains("__cl_reset_to"), "{out}");
        assert!(out.contains("probe_state : true"), "{out}");

        for (ts, needle) in [
            (
                quote!(
                    pub struct C {
                        #[probe(state, layer = "perf")]
                        pub cycles: ProbeState<u64>,
                    }
                ),
                "requires default",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(state, layer = "perf", default = 0, expr = self.pc)]
                        pub cycles: ProbeState<u64>,
                    }
                ),
                "stateful probe",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(state, rw, layer = "perf", default = 0, target = self.pc)]
                        pub cycles: ProbeState<u64>,
                    }
                ),
                "stateful probe",
            ),
            (
                quote!(
                    pub struct C {
                        #[probe(layer = "perf", default = 0)]
                        pub cycles: ProbeState<u64>,
                    }
                ),
                "state flag",
            ),
            (
                quote!(
                    pub struct C {
                        #[probe(state, layer = "perf", default = 0)]
                        pub cycles: Probe<u64>,
                    }
                ),
                "ProbeState<T>",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(layer = "perf", expr = self.pc)]
                        pub cycles: ProbeState<u64>,
                    }
                ),
                "Probe<T>",
            ),
        ] {
            let msg = match syn::parse2::<CompStruct>(ts) {
                Ok(comp) => expand_component(&comp)
                    .err()
                    .expect("expansion must fail")
                    .to_string(),
                Err(e) => e.to_string(),
            };
            assert!(msg.contains(needle), "{needle}: {msg}");
        }

        // probe! in a callee: class assertion requires class
        // 8, summary carries no field touch for the
        // accumulator (sink, like ghost!).
        let out = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[callee]
                    pub fn bump(&mut self) {
                        probe!(self.cycles += 1);
                    }
                }
            ),
        )
        .expect("probe update expansion ok")
        .to_string();
        assert!(out.contains("__CL_IFC_bump_cycles_probe_update"), "{out}");
        assert!(out.contains("== 8"), "{out}");

        // Plain read of the accumulator: const assertion bans
        // class 8 (write-only in design code).
        let out = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[callee]
                    pub fn peek(&mut self) -> u64 {
                        self.cycles.get()
                    }
                }
            ),
        )
        .expect("read expansion ok (const assertion fires)")
        .to_string();
        assert!(out.contains("!= 8"), "{out}");
        assert!(out.contains("stateful probe"), "{out}");

        // RHS reading a computed probe / another accumulator /
        // ghost: probe_rhs assertion over that field.
        let out = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[once]
                    pub fn step(&mut self) {
                        probe!(self.cycles += self.pc_probe);
                    }
                }
            ),
        )
        .expect("rhs expansion ok (const assertion fires)")
        .to_string();
        assert!(out.contains("__CL_IFC_step_pc_probe_probe_rhs"), "{out}");

        // probe! in a pure method / guard: named error.
        let msg = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    pub fn helper(&mut self) {
                        probe!(self.cycles += 1);
                    }
                }
            ),
        )
        .err()
        .expect("pure probe must fail")
        .to_string();
        assert!(msg.contains("pure method"), "{msg}");
        assert!(msg.contains("probe!"), "{msg}");

        // Slot effect inside probe! RHS: named error.
        let msg = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[callee]
                    pub fn bump(&mut self) {
                        probe!(self.cycles = self.req.consume());
                    }
                }
            ),
        )
        .err()
        .expect("probe RHS effect must fail")
        .to_string();
        assert!(msg.contains("probe! RHS calls"), "{msg}");

        // Macro expansion: layer gate wraps the update, and a
        // self-read of the target rewrites to the current
        // value (max accumulation form).
        let out = expand_probe_macro(quote!(self.peak = self.peak.max(v)))
            .expect("probe macro ok")
            .to_string();
        assert!(out.contains("__cl_probe_layer_on"), "{out}");
        assert!(out.contains("__cl_probe_set"), "{out}");
        assert!(out.contains("__cl_probe_current"), "{out}");
        let out = expand_probe_macro(quote!(self.cycles += 1))
            .expect("probe macro ok")
            .to_string();
        assert!(out.contains("__cl_probe_add"), "{out}");
        // Bad form / op: named refusal.
        let msg = expand_probe_macro(quote!(self.cycles))
            .err()
            .expect("bare probe must fail")
            .to_string();
        assert!(msg.contains("probe! form"), "{msg}");
        let msg = expand_probe_macro(quote!(self.cycles /= 2))
            .err()
            .expect("div-assign probe must fail")
            .to_string();
        assert!(msg.contains("probe!"), "{msg}");
    }

    #[test]
    fn probe_val_read_banned_construction_admitted() {
        // Probe payload (spec §1): .probe_value() in a checked
        // body is a named macro error; ProbeVal::new and
        // wrapping transforms are admitted write/transform.
        let msg = expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[once]
                    pub fn step(&mut self) {
                        self.acc_next.set(self.seq_ctr.probe_value());
                    }
                }
            ),
        )
        .err()
        .expect("probe_value read must fail")
        .to_string();
        assert!(msg.contains("probe payload"), "{msg}");
        assert!(msg.contains("probe_value"), "{msg}");

        expand_impl_item(
            quote!(),
            quote!(
                impl C {
                    #[once]
                    pub fn step(&mut self) {
                        let tag = ProbeVal::new(7u64);
                        self.seq_ctr_next.set(tag.wrapping_add(1));
                        self.seq_ctr_next.set(tag.wrapping_sub(1));
                    }
                }
            ),
        )
        .expect("probe payload construction/transform admitted");

        // State defaults: counter and array forms.
        let comp: CompStruct = syn::parse2(quote!(
            pub struct C {
                #[state(default = ProbeVal::new(0))]
                pub seq_ctr: ProbeVal<u64>,
                #[state(default = [ProbeVal::new(0); 4])]
                pub entry_seqnum: [ProbeVal<u64>; 4],
            }
        ))
        .expect("parse component");
        expand_component(&comp).expect("probe payload state defaults ok");
    }

    #[test]
    fn rw_probe_parse_and_errors() {
        // Force/release (Q7): rw + target on storage fields.
        let comp: CompStruct = syn::parse2(quote!(
            pub struct C {
                #[state(default = 0)]
                pub pc: u64,
                #[next]
                pub pc_next: Next<u64>,
                #[pending(vis = bypass)]
                pub redir: Pending<u64>,
                #[probe(rw, layer = "debug", target = self.pc)]
                pub pc_force: Probe<u64>,
                #[probe(rw, layer = "debug", target = self.redir)]
                pub redir_force: Probe<u64>,
            }
        ))
        .expect("parse component");
        let out = expand_component(&comp)
            .expect("rw probe expansion ok")
            .to_string();
        assert!(out.contains("__cl_force_set"), "{out}");
        assert!(out.contains("pc_force"), "{out}");

        for (ts, needle) in [
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(rw, layer = "debug", expr = self.pc + 1)]
                        pub p: Probe<u64>,
                    }
                ),
                "not invertible",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(layer = "debug", target = self.pc)]
                        pub p: Probe<u64>,
                    }
                ),
                "requires the rw flag",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(rw, layer = "debug")]
                        pub p: Probe<u64>,
                    }
                ),
                "requires target",
            ),
            (
                quote!(
                    pub struct C {
                        pub base: u64,
                        #[probe(rw, layer = "debug", target = self.base)]
                        pub p: Probe<u64>,
                    }
                ),
                "not forceable",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(rw, layer = "debug", target = self.pc + 1)]
                        pub p: Probe<u64>,
                    }
                ),
                "direct storage place",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u32,
                        #[probe(rw, layer = "debug", target = self.pc)]
                        pub p: Probe<u64>,
                    }
                ),
                "must have type",
            ),
            (
                quote!(
                    pub struct C {
                        #[pending]
                        pub batch: PendingBatch<u64, 4>,
                        #[probe(rw, layer = "debug", target = self.batch)]
                        pub p: Probe<u64>,
                    }
                ),
                "PendingBatch",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(rw, layer = "debug", target = self.pc)]
                        pub p: Probe<u64>,
                        #[probe(rw, layer = "perf", target = self.pc)]
                        pub q: Probe<u64>,
                    }
                ),
                "one force owner",
            ),
            (
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub pc: u64,
                        #[probe(rw, layer = "debug", target = self.nope)]
                        pub p: Probe<u64>,
                    }
                ),
                "names no field",
            ),
        ] {
            let msg = match syn::parse2::<CompStruct>(ts) {
                Ok(comp) => expand_component(&comp)
                    .err()
                    .expect("expansion must fail")
                    .to_string(),
                Err(e) => e.to_string(),
            };
            assert!(msg.contains(needle), "{needle}: {msg}");
        }
    }

    #[test]
    fn mismatched_next_shape_rejected() {
        let msg = component_err(quote!(
            pub struct C {
                #[state(default = [0; 8])]
                pub regs: [i64; 8],
                #[next]
                pub regs_next: Next<[i64; 4]>,
            }
        ));
        assert!(msg.contains("regs_next") && msg.contains("regs"), "{msg}");
        assert!(msg.contains("never a silent non-pairing"), "{msg}");
    }

    #[test]
    fn next_pairing_wrong_class_rejected() {
        let msg = component_err(quote!(
            pub struct C {
                #[pending]
                pub req: Pending<u64>,
                #[next]
                pub req_next: Next<u64>,
            }
        ));
        assert!(msg.contains("req_next"), "{msg}");
    }

    #[test]
    fn array_next_pairs_and_standalone_next_ok() {
        let comp: CompStruct = syn::parse2(quote!(
            pub struct C {
                #[state(default = [0; 8])]
                pub regs: [i64; 8],
                #[next]
                pub regs_next: Next<[i64; 8]>,
                #[next]
                pub staging_next: Next<u64>,
            }
        ))
        .expect("parse");
        let out = expand_component(&comp).expect("expansion ok").to_string();
        assert!(out.contains("regs_next"), "{out}");
    }

    #[test]
    fn interior_mutability_state_field_rejected() {
        let msg = component_err(quote!(
            pub struct C {
                #[state(default = std::cell::RefCell::new(0))]
                pub x: std::cell::RefCell<u64>,
            }
        ));
        assert!(msg.contains("RefCell"), "{msg}");
    }

    #[test]
    fn interior_mutability_pending_payload_rejected() {
        let msg = component_err(quote!(
            pub struct C {
                #[pending]
                pub req: Pending<std::rc::Rc<u64>>,
            }
        ));
        assert!(msg.contains("Rc"), "{msg}");
    }

    fn impl_err(ts: TokenStream2) -> String {
        let item: ItemImpl = syn::parse2(ts).expect("parse impl");
        expand_impl(&item)
            .err()
            .expect("expansion must fail")
            .to_string()
    }

    #[test]
    fn unannotated_free_function_call_rejected() {
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    self.x_next.set(helper(self.x));
                }
            }
        ));
        assert!(msg.contains("pure::foo"), "{msg}");
    }

    #[test]
    fn pure_path_and_assoc_calls_accepted() {
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    self.x_next.set(pure::inc(self.x));
                    let _ = pure::Msg::decode(self.x);
                    let _ = Some(self.x);
                    let _ = Ok::<u64, ()>(self.x);
                    let _ = Err::<(), u64>(self.x);
                }
            }
        ))
        .expect("parse");
        expand_impl(&item).expect("expansion ok");
    }

    #[test]
    fn bare_assoc_decode_rejected() {
        // Audit fix A(a): a capitalized type path is no longer exempt;
        // associated functions need the pure:: spelling (checked impl).
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    self.x_next.set(Msg::decode(self.x));
                }
            }
        ));
        assert!(msg.contains("pure::Msg::decode"), "{msg}");
    }

    #[test]
    fn bare_assoc_helper_mut_rejected() {
        // The exact A(a) hole: Msg::helper(&mut self.val_next) was a
        // legal spelling with an unchecked body and underived summary.
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    Msg::accumulate(&mut self.val_next, self.x);
                }
            }
        ));
        assert!(msg.contains("pure::"), "{msg}");
    }

    #[test]
    fn pure_helper_mut_call_records_descriptor() {
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    pure::accumulate(&mut self.val_next, self.x);
                }
            }
        ))
        .expect("parse");
        let out = expand_impl(&item).expect("expansion ok").to_string();
        assert!(out.contains("__cl_summary_accumulate"), "{out}");
        assert!(out.contains("val_next"), "{out}");
    }

    #[test]
    fn tuple_variant_and_tuple_struct_construction_accepted() {
        // Payload enums in tuple spelling, tuple structs, qualified
        // and generic forms, in callee/guard/once/commit bodies.
        // No summary descriptor is referenced for a constructor,
        // including through a `pure::` re-export of the type.
        let out = impl_out(quote!(
            impl C {
                #[callee(vis = bypass, rdy = self.n < 100 && Point(1, 2).0 == 1)]
                pub fn recv(&mut self, x: u64) {
                    self.req.set(x);
                    let _c = Cursor::At(x as usize);
                    let _u = types::Deep::Idle;
                }
                #[once]
                pub fn up(&mut self) {
                    let _a = Cursor::Pair(self.n, self.n);
                    let _b = Point(self.n, self.n);
                    let _c = types::Point(self.n, self.n);
                    let _d = types::Deep::At(self.n);
                    let _e: Generic<u64> = Generic::Full(self.n);
                    let _f = pure::Cursor::At(self.n as usize);
                    let _g = Cursor::Parked;
                    let _h = <Cursor>::At(self.n as usize);
                }
                #[commit]
                pub fn apply(&mut self) {
                    let _c = Cursor::At(3);
                }
            }
        ));
        assert!(!out.contains("__cl_summary_At"), "{out}");
        assert!(!out.contains("__cl_summary_Pair"), "{out}");
    }

    #[test]
    fn constructor_payload_still_checked() {
        // Payload expressions are walked like struct-literal fields:
        // an unannotated helper, a static path, and a stray
        // `&mut self.field` inside a constructor payload reject
        // exactly as they do anywhere else in the body.
        for ts in [
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = Cursor::At(helper(self.n) as usize);
                    }
                }
            ),
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = Cursor::At(config::counter as usize);
                    }
                }
            ),
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = Wrap(&mut self.val_next);
                    }
                }
            ),
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = Cursor::AT(self.n as usize);
                    }
                }
            ),
        ] {
            let msg = impl_err(ts);
            assert!(
                msg.contains("pure::")
                    || msg.contains("static/function")
                    || msg.contains("single-field"),
                "{msg}"
            );
        }
        // Wiring payload: reading a handle field into a constructor
        // emits the interface-only touch assertion (TODO 1).
        let out = impl_out(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let _c = Wrap(self.child.clone());
                }
            }
        ));
        assert!(out.contains("__CL_IFC_up_child_touch"), "{out}");
    }

    #[test]
    fn pure_tuple_variant_and_self_variant_accepted() {
        let m: syn::ItemMod = syn::parse2(quote!(
            pub mod pure {
                pub fn make(x: u64) -> Cursor { Cursor::At(x as usize) }
                pub fn pair(x: u64) -> Cursor { Cursor::Pair(x, x) }
                pub fn point(x: u64) -> Point { Point(x, x) }
                pub fn deep(x: u64) -> Deep { types::Deep::At(x) }
            }
        ))
        .expect("parse mod");
        let out = expand_pure(&m).expect("expansion ok").to_string();
        assert!(!out.contains("__cl_summary_At"), "{out}");

        // `Self::At(...)` in a #[cl_pure] impl is a variant, not a
        // helper: no descriptor reference. A capitalized associated
        // helper in the same impl keeps its descriptor.
        let imp: ItemImpl = syn::parse2(quote!(
            impl Cursor {
                pub fn seated(x: u64) -> Cursor { Self::At(x as usize) }
                pub fn Seated(x: u64) -> Cursor { Self::At(x as usize) }
                pub fn via(x: u64) -> Cursor { Self::Seated(x) }
            }
        ))
        .expect("parse impl");
        let out = expand_pure_impl(&imp, &PureCtx::default())
            .expect("expansion ok")
            .to_string();
        assert!(!out.contains("__cl_summary_At"), "{out}");
        assert!(out.contains("__cl_summary_Seated"), "{out}");
    }

    #[test]
    fn stray_mut_self_field_rejected() {
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let r = &mut self.val_next;
                    r.set(self.x);
                }
            }
        ));
        assert!(msg.contains("single-field"), "{msg}");
    }

    #[test]
    fn const_mint_forge_spellings_rejected() {
        // Const<T> (§1): no public constructor from a plain value.
        // Every spelled mint in a checked body is a named forge
        // error; the legal mints are self.cfg_<field>() and
        // const_lit!(...).
        for ts in [
            quote! {
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = Const::from_cfg(self.x);
                    }
                }
            },
            quote! {
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = Const::from(self.x);
                    }
                }
            },
            quote! {
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = ratchet::Const::__cl_mint(self.x);
                    }
                }
            },
            quote! {
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = const_lit!(self.x);
                    }
                }
            },
        ] {
            let msg = impl_err(ts);
            assert!(
                msg.contains("onst") && msg.contains("cfg_"),
                "{msg}"
            );
        }
        // The same forge inside a #[cl_pure] helper.
        let msg = pure_err(quote! {
            pub mod pure {
                pub fn forge(x: u64) -> Const<u64> { Const::from_cfg(x) }
            }
        });
        assert!(msg.contains("Const"), "{msg}");
    }

    #[test]
    fn const_read_summary_and_assertion_emitted() {
        // self.cfg_shift() charges a const read (non-touching) and
        // emits the plain-only class assertion; const_lit! is a
        // whitelisted macro whose argument is walked.
        let out = impl_out(quote! {
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let k = self.cfg_shift() + const_lit!(1u64);
                    self.x_next.set(k.get());
                }
            }
        });
        assert!(out.contains("const_reads"), "{out}");
        assert!(out.contains("__CL_IFC_up_shift_const"), "{out}");
        assert!(
            !out.contains("field_reads . push (\"shift\""),
            "const read must not charge a field read: {out}"
        );
    }

    #[test]
    fn cfg_accessors_generated_for_plain_fields_only() {
        let comp: CompStruct = syn::parse2(quote! {
            pub struct C {
                #[state(default = 0)]
                pub x: u64,
                pub shift: u64,
                pub mode: Mode,
                #[const_cfg]
                pub opt_mode: Mode,
                pub coeffs: [i32; 4],
                pub child: CompHandle<Leaf>,
                pub frozen: Vec<u64>,
                pub stored: Const<u64>,
            }
        })
        .expect("parse");
        let out = expand_component(&comp).expect("expansion ok").to_string();
        assert!(out.contains("fn cfg_shift"), "{out}");
        // Concrete named type: no accessor by default (Copy is
        // unprovable in the macro; generating one would break
        // existing models with non-Copy plain fields).
        assert!(!out.contains("fn cfg_mode"), "named field: {out}");
        assert!(out.contains("fn cfg_opt_mode"), "#[const_cfg] opt-in: {out}");
        assert!(out.contains("fn cfg_coeffs"), "{out}");
        assert!(out.contains("fn cfg_stored"), "{out}");
        assert!(!out.contains("fn cfg_x"), "state field: {out}");
        assert!(!out.contains("fn cfg_child"), "handle field: {out}");
        assert!(!out.contains("fn cfg_frozen"), "Vec field: {out}");
        // Generic config parameter: accessor with deferring bound.
        let comp: CompStruct = syn::parse2(quote! {
            pub struct G<P> {
                pub cfg: P,
                pub stored: Const<P>,
            }
        })
        .expect("parse generic");
        let out = expand_component(&comp).expect("expansion ok").to_string();
        assert!(out.contains("fn cfg_cfg"), "generic field: {out}");
        assert!(out.contains("fn cfg_stored"), "generic stored: {out}");
        // #[const_cfg] on wiring is a named error.
        let comp: CompStruct = syn::parse2(quote! {
            pub struct W {
                #[const_cfg]
                pub child: CompHandle<Leaf>,
            }
        })
        .expect("parse wiring");
        let err = expand_component(&comp).err().expect("must reject").to_string();
        assert!(err.contains("wiring"), "{err}");
    }

    fn pure_err(ts: TokenStream2) -> String {
        let m: syn::ItemMod = syn::parse2(ts).expect("parse mod");
        expand_pure(&m)
            .err()
            .expect("expansion must fail")
            .to_string()
    }

    #[test]
    fn pure_module_static_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                static mut COUNTER: u64 = 0;
                pub fn inc(x: u64) -> u64 { x + 1 }
            }
        ));
        assert!(msg.contains("static"), "{msg}");
    }

    #[test]
    fn pure_module_static_inside_fn_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn inc(x: u64) -> u64 {
                    static COUNTER: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    x + 1
                }
            }
        ));
        assert!(msg.contains("static"), "{msg}");
    }

    #[test]
    fn pure_module_thread_local_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                thread_local! {
                    static COUNTER: u64 = 0;
                }
                pub fn inc(x: u64) -> u64 { x + 1 }
            }
        ));
        assert!(msg.contains("thread-local"), "{msg}");
    }

    #[test]
    fn pure_module_refcell_local_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn inc(x: u64) -> u64 {
                    let c = std::cell::RefCell::new(x);
                    *c.borrow() + 1
                }
            }
        ));
        assert!(msg.contains("RefCell"), "{msg}");
    }

    #[test]
    fn pure_module_single_mut_param_accepted_with_descriptor() {
        // §2 single-field form (audit fix A(a)): exactly one &mut
        // parameter, ops derived from the checked body into a
        // summary descriptor beside the function.
        let m: syn::ItemMod = syn::parse2(quote!(
            pub mod pure {
                pub fn accumulate(out: &mut Next<u64>, v: u64) {
                    out.set(v + 1);
                }
                pub fn bump(slot: &mut Pending<u64>) {
                    if slot.valid() {
                        *slot.peek_mut() += 1;
                    }
                }
            }
        ))
        .expect("parse");
        let out = expand_pure(&m).expect("expansion ok").to_string();
        assert!(out.contains("__cl_summary_accumulate"), "{out}");
        assert!(out.contains("HelperOp :: Set"), "{out}");
        assert!(out.contains("__cl_summary_bump"), "{out}");
        assert!(out.contains("HelperOp :: PayloadWrite"), "{out}");
        assert!(out.contains("HelperOp :: ValidTest"), "{out}");
    }

    #[test]
    fn pure_module_two_mut_params_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn f(a: &mut u64, b: &mut u64) { *a = *b; }
            }
        ));
        assert!(msg.contains("one `&mut`"), "{msg}");
    }

    #[test]
    fn pure_impl_accepted_with_descriptor() {
        let imp: ItemImpl = syn::parse2(quote!(
            impl Msg {
                pub fn decode(x: u64) -> u64 { x * 2 }
                pub fn accumulate(out: &mut Next<u64>, v: u64) {
                    out.set(Self::decode(v));
                }
            }
        ))
        .expect("parse");
        let out = expand_pure_impl(&imp, &PureCtx::default())
            .expect("expansion ok")
            .to_string();
        assert!(out.contains("__cl_summary_decode"), "{out}");
        assert!(out.contains("__cl_summary_accumulate"), "{out}");
        assert!(out.contains("HelperOp :: Set"), "{out}");
    }

    #[test]
    fn pure_impl_impure_body_rejected() {
        let imp: ItemImpl = syn::parse2(quote!(
            impl Msg {
                pub fn decode(x: u64) -> u64 {
                    static COUNTER: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    x + 1
                }
            }
        ))
        .expect("parse");
        let msg = expand_pure_impl(&imp, &PureCtx::default())
            .err()
            .expect("expansion must fail")
            .to_string();
        assert!(msg.contains("static"), "{msg}");
    }

    #[test]
    fn pure_impl_mut_self_rejected() {
        let imp: ItemImpl = syn::parse2(quote!(
            impl Msg {
                pub fn bump(&mut self) {}
            }
        ))
        .expect("parse");
        let msg = expand_pure_impl(&imp, &PureCtx::default())
            .err()
            .expect("expansion must fail")
            .to_string();
        assert!(msg.contains("&mut self"), "{msg}");
    }

    #[test]
    fn pure_module_unsafe_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn inc(x: u64) -> u64 { unsafe { x + 1 } }
            }
        ));
        assert!(msg.contains("unsafe"), "{msg}");
    }

    #[test]
    fn pure_module_clean_accepted() {
        let m: syn::ItemMod = syn::parse2(quote!(
            pub mod pure {
                pub fn inc(x: u64) -> u64 { double(x) + 1 }
                fn double(x: u64) -> u64 { x * 2 }
            }
        ))
        .expect("parse");
        expand_pure(&m).expect("expansion ok");
    }

    // ---- fully-enforced purity: residual-hole closures ----

    #[test]
    fn value_pure_call_references_descriptor() {
        // Descriptor for every pure:: call: an unannotated `mod pure`
        // has no __cl_summary_inc, so the emitted body fails to
        // compile for value-returning helpers too.
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    self.x_next.set(pure::inc(self.x));
                    let _ = pure::Msg::decode(self.x);
                }
            }
        ))
        .expect("parse");
        let out = expand_impl(&item).expect("expansion ok").to_string();
        assert!(out.contains("__cl_summary_inc"), "{out}");
        assert!(out.contains("__cl_summary_decode"), "{out}");
    }

    #[test]
    fn pure_reexport_fn_rejected_type_accepted() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub use std::fs::read;
            }
        ));
        assert!(msg.contains("re-exporting a function"), "{msg}");
        let msg = pure_err(quote!(
            pub mod pure {
                pub use std::fs::*;
            }
        ));
        assert!(msg.contains("glob"), "{msg}");
        let m: syn::ItemMod = syn::parse2(quote!(
            pub mod pure {
                use ratchet::{Next, Pending};
                pub use super::Token;
                pub fn inc(x: u64) -> u64 { x + 1 }
            }
        ))
        .expect("parse");
        expand_pure(&m).expect("type re-exports ok");
    }

    #[test]
    fn macro_in_body_rejected_assert_accepted() {
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let _ = evil!();
                }
            }
        ));
        assert!(msg.contains("not whitelisted"), "{msg}");
        // vec! / format! materialize heap temporaries: rejected
        // with the same friendly error (driver rejects the local).
        for body in [quote!(let _ = vec![1u64];), quote!(let _ = format!("x"); )] {
            let msg = impl_err(quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        #body
                    }
                }
            ));
            assert!(msg.contains("not whitelisted"), "{msg}");
        }
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    assert!(self.x > 0);
                    assert_eq!(self.x, 1);
                    self.x_next.set(self.x);
                }
            }
        ))
        .expect("parse");
        expand_impl(&item).expect("whitelisted macros ok");
    }

    #[test]
    fn macro_in_pure_fn_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn inc(x: u64) -> u64 { evil!(x) }
            }
        ));
        assert!(msg.contains("not whitelisted"), "{msg}");
    }

    #[test]
    fn static_and_unchecked_path_in_body_rejected() {
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    self.x_next.set(COUNTER.fetch_add(1, Ordering::SeqCst));
                }
            }
        ));
        assert!(msg.contains("static/global"), "{msg}");
        // A path ending in a lowercase segment is a static/function
        // value read and rejects syntactically.
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let _ = config::counter;
                }
            }
        ));
        assert!(msg.contains("unchecked code"), "{msg}");
    }

    #[test]
    fn const_paths_in_body_accepted() {
        // Multi-segment / associated const paths are value reads;
        // const-vs-static resolution (and const-initializer
        // purity) is the driver's MIR walk, like a single-segment
        // SCREAMING name.
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let _a = crate::foo::BAR;
                    let _b = config::MAX;
                    let _c = std::f64::consts::PI;
                    let _d = Self::MAX;
                    let _e = Foo::<8>::MASK;
                    let _f = crate::foo::TABLE[1];
                    let _g = crate::foo::CFG.mask;
                    let _h = <Foo<8> as Mask>::MASK;
                }
            }
        ))
        .expect("parse");
        expand_impl(&item).expect("const paths ok");
        let m: syn::ItemMod = syn::parse2(quote!(
            pub mod pure {
                pub fn masked(x: u64) -> u64 {
                    x & crate::foo::BAR & crate::Foo::<8>::MASK
                }
            }
        ))
        .expect("parse");
        expand_pure(&m).expect("const paths in pure helper ok");
    }

    #[test]
    fn payload_method_in_body_rejected_whitelist_accepted() {
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let m = Msg { v: 3 };
                    self.x_next.set(m.evil());
                }
            }
        ));
        assert!(msg.contains("not a slot/interface"), "{msg}");
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let a = self.x.wrapping_add(1).min(10).max(0);
                    let b: u64 = (0..3).map(|i| i + a).fold(0u64, |acc, v| acc + v);
                    let c = Some(b).unwrap_or(0);
                    let mut v = [a, b, c];
                    v.reverse();
                    self.x_next.set(v.len() as u64);
                }
            }
        ))
        .expect("parse");
        expand_impl(&item).expect("whitelisted methods ok");
    }

    #[test]
    fn local_batch_poison_construction_and_ops_accepted() {
        // SV P4 emitter lowers local PendingBatch/Poison values
        // (packed occupancy/init); the purity whitelist admits
        // minting and operating on them as fixed-size temporaries
        // in action bodies, guards' bodies, component pure
        // methods, and #[cl_pure] helpers.
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[callee(rdy = {
                    let mut g: PendingBatch<u64, 4> = PendingBatch::new();
                    g.push(0);
                    self.batch.len() + g.len() < 5
                })]
                pub fn recv(&mut self, v: u64) -> u64 {
                    let mut b: PendingBatch<u64, 4> = PendingBatch::new();
                    b.push(v);
                    let mut c = PendingBatch::<u64, 2>::default();
                    c.push(b[0]);
                    let mut d: PendingBatch<u64, 2> = Default::default();
                    d.push(c[0]);
                    let mut e: PendingBatch<u64, 2> =
                        ratchet::PendingBatch::new();
                    e.push(d[0]);
                    let meta = b.len() as u64
                        + b.capacity() as u64
                        + if b.is_empty() { 1 } else { 0 }
                        + if b.is_full() { 2 } else { 0 }
                        + if e.is_full() { 4 } else { 0 };
                    let slice_sum = b.as_slice()[0];
                    let iter_sum = b
                        .iter()
                        .copied()
                        .fold(0u64, |acc, x| acc.wrapping_add(x));
                    let mut drained = b.drain();
                    let first = drained.next().unwrap_or(0);
                    let rest = drained.count() as u64;
                    c.clear();
                    let mut p: Poison<u64> = Poison::uninit();
                    let was_init = p.is_init();
                    p.set(v.wrapping_add(1));
                    let mut a = [Poison::<u64>::uninit(), Poison::uninit()];
                    a[0].set(p.get());
                    a[1].set(if a[0].is_init() { a[0].get() } else { 0 });
                    self.batch.push(v);
                    meta + slice_sum + iter_sum + first + rest
                        + if was_init { 8 } else { 0 }
                        + a[1].get()
                }
                #[once]
                pub fn up(&mut self) {
                    let mut b: PendingBatch<u64, 2> = PendingBatch::new();
                    b.push(self.x);
                    for v in b.drain() {
                        self.x_next.set(v);
                    }
                    let mut p = Poison::<u64>::uninit();
                    p.set(self.x);
                    if p.is_init() {
                        self.x_next.set(p.get());
                    }
                }
                pub fn helper(&self, v: u64) -> u64 {
                    let mut b: PendingBatch<u64, 2> = PendingBatch::new();
                    b.push(v);
                    let mut p: Poison<u64> = Poison::uninit();
                    p.set(b[0]);
                    p.get()
                }
            }
        ))
        .expect("parse");
        expand_impl(&item).expect("local batch/poison in bodies ok");

        // #[cl_pure] helpers mint, return, and operate on locals,
        // including indexed tracked-parameter element ops.
        let m: syn::ItemMod = syn::parse2(quote!(
            pub mod pure {
                pub fn empty_batch() -> PendingBatch<u64, 4> {
                    PendingBatch::new()
                }
                pub fn poison_array() -> [Poison<u64>; 2] {
                    [Poison::uninit(), Poison::uninit()]
                }
                pub fn digest(v: u64) -> u64 {
                    let mut b = empty_batch();
                    b.push(v);
                    let mut a = poison_array();
                    a[0].set(b[0]);
                    let mut d = b.drain();
                    d.next().unwrap_or(0) + a[0].get()
                        + if a[1].is_init() { 1 } else { 0 }
                        + if b.is_full() { 2 } else { 0 }
                        + b.capacity() as u64
                }
                pub fn fill(a: &mut [Poison<u64>; 2], v: u64) -> u64 {
                    a[0].set(v);
                    a[1].set(a[0].get());
                    if a[1].is_init() { a[1].get() } else { 0 }
                }
                pub fn drain_all(b: &mut PendingBatch<u64, 4>) -> u64 {
                    let n = b.len() as u64 + b.capacity() as u64
                        + if b.is_full() { 1 } else { 0 };
                    b.drain().fold(n, |acc, x| acc.wrapping_add(x))
                }
            }
        ))
        .expect("parse mod");
        let out = expand_pure(&m).expect("local batch/poison in pure ok").to_string();
        // Indexed tracked ops charge the tracked field (Set/Get),
        // they do not fall through the plain-local tier uncharged.
        assert!(out.contains("HelperOp :: Set"), "{out}");
        assert!(out.contains("HelperOp :: Get"), "{out}");
        assert!(out.contains("HelperOp :: Drain"), "{out}");
        assert!(out.contains("HelperOp :: ControlTest"), "{out}");
    }

    #[test]
    fn local_batch_poison_escape_spellings_still_rejected() {
        // Widening construction does not admit escape/storage
        // channels: heap boxing, Vec minting, statics, and
        // unchecked associated constructors stay rejected by name.
        for body in [
            "let mut b: PendingBatch<u64, 2> = PendingBatch::new(); \
             b.push(self.x); let _boxed = Box::new(b);",
            "let mut b: PendingBatch<u64, 2> = PendingBatch::new(); \
             b.push(self.x); let mut v = Vec::new(); v.push(b);",
            "let mut p: Poison<u64> = Poison::uninit(); \
             p.set(self.x); SAVED.store(p.get());",
            "let _b = PendingBatch::evil();",
            "let _p = Poison::new();",
            "let _n = Next::new();",
            "let _s = Pending::new();",
        ] {
            let src = format!(
                "impl C {{ #[once] pub fn up(&mut self) {{ {body} }} }}"
            );
            let item: ItemImpl = syn::parse_str(&src).expect("parse");
            let msg = expand_impl(&item).expect_err("must reject").to_string();
            assert!(
                msg.contains("purity"),
                "{body}: {msg}"
            );
        }
        // Same in a #[cl_pure] helper.
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn f(v: u64) -> u64 {
                    let mut b: PendingBatch<u64, 2> = PendingBatch::new();
                    b.push(v);
                    let _boxed = Box::new(b);
                    v
                }
            }
        ));
        assert!(msg.contains("pure::foo"), "{msg}");
    }

    #[test]
    fn impure_closure_rejected() {
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let d: u64 = (0..3)
                        .map(|_| COUNTER.fetch_add(1, Ordering::SeqCst))
                        .fold(0u64, |acc, v| acc + v);
                    self.x_next.set(d);
                }
            }
        ));
        assert!(msg.contains("static/global"), "{msg}");
    }

    #[test]
    fn overflow_flipping_methods_rejected() {
        // abs/pow/sum/product flip meaning with the overflow-checks
        // profile and reach MIR as calls (spec §1); debug_assert is
        // compiled out in release. All rejected at the macro layer.
        for body in [
            "self.x_next.set(self.x.abs() as u64);",
            "self.x_next.set(self.x.pow(2));",
            "self.x_next.set([1u64, 2].iter().sum());",
            "self.x_next.set([1u64, 2].iter().product());",
        ] {
            let src = format!(
                "impl C {{ #[once] pub fn up(&mut self) {{ {body} }} }}"
            );
            let item: ItemImpl = syn::parse_str(&src).expect("parse");
            let msg = expand_impl(&item).expect_err("must reject").to_string();
            assert!(msg.contains("not a slot/interface"), "{body}: {msg}");
        }
        let msg = impl_err(quote! {
            impl C {
                #[once]
                pub fn up(&mut self) {
                    debug_assert!(self.x > 0);
                }
            }
        });
        assert!(msg.contains("whitelist"), "{msg}");
        // Overflow-free spellings stay usable.
        let item: ItemImpl = syn::parse2(quote! {
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let a = (-5i64).unsigned_abs();
                    let b = 3u64.abs_diff(9);
                    let c = (-5i64).checked_abs().unwrap_or(0) as u64;
                    let d = 2u64.checked_pow(3).unwrap_or(0);
                    self.x_next.set(a + b + c + d);
                }
            }
        })
        .expect("parse");
        expand_impl(&item).expect("overflow-free spellings ok");
    }

    #[test]
    fn pure_fn_payload_method_and_static_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn f(m: Msg) -> u64 { m.evil() }
            }
        ));
        assert!(msg.contains("not a whitelisted pure method"), "{msg}");
        let msg = pure_err(quote!(
            pub mod pure {
                pub fn f(x: u64) -> u64 {
                    x + COUNTER.fetch_add(1, Ordering::SeqCst)
                }
            }
        ));
        assert!(msg.contains("static/global"), "{msg}");
    }

    #[test]
    fn dyn_and_fn_pointer_fields_rejected() {
        let msg = component_err(quote!(
            pub struct C {
                pub d: Box<dyn Trait>,
            }
        ));
        assert!(msg.contains("dyn/fn-pointer"), "{msg}");
        let msg = component_err(quote!(
            pub struct C {
                pub f: fn() -> u64,
            }
        ));
        assert!(msg.contains("dyn/fn-pointer"), "{msg}");
    }

    #[test]
    fn default_call_rejected() {
        let msg = component_err(quote!(
            pub struct C {
                #[state(default = Hidden::new(0))]
                pub x: Hidden,
            }
        ));
        assert!(msg.contains("value construction"), "{msg}");
    }

    #[test]
    fn pure_helper_writes_state_rejected() {
        let msg = impl_err(quote!(
            impl C {
                pub fn helper(&mut self) {
                    self.x = 1;
                }
                #[once]
                pub fn up(&mut self) {
                    self.helper();
                }
            }
        ));
        assert!(msg.contains("writes component fields"), "{msg}");
    }

    #[test]
    fn item_and_banned_type_in_body_rejected() {
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    static COUNTER: u64 = 0;
                    self.x_next.set(COUNTER);
                }
            }
        ));
        assert!(msg.contains("item declarations"), "{msg}");
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let c = std::cell::RefCell::new(self.x);
                    self.x_next.set(*c.borrow());
                }
            }
        ));
        assert!(msg.contains("RefCell"), "{msg}");
    }

    #[test]
    fn unknown_attribute_on_checked_item_rejected() {
        let msg = impl_err(quote!(
            impl C {
                #[evil_attr]
                #[once]
                pub fn up(&mut self) {
                    self.x_next.set(self.x);
                }
            }
        ));
        assert!(msg.contains("whitelisted"), "{msg}");
        let msg = component_err(quote!(
            #[evil_attr]
            pub struct C {
                #[state(default = 0)]
                pub x: u64,
            }
        ));
        assert!(msg.contains("whitelisted"), "{msg}");
    }

    #[test]
    fn pure_const_and_alias_holes_rejected() {
        let msg = pure_err(quote!(
            pub mod pure {
                pub const X: u64 = evil();
            }
        ));
        assert!(msg.contains("pure::foo"), "{msg}");
        let msg = pure_err(quote!(
            pub mod pure {
                pub type Hidden = std::cell::RefCell<u64>;
            }
        ));
        assert!(msg.contains("RefCell"), "{msg}");
        let msg = pure_err(quote!(
            pub mod pure {
                pub type F = fn() -> u64;
            }
        ));
        assert!(msg.contains("dyn/fn-pointer"), "{msg}");
    }

    // ---- interface-only subcomponent access (§3) ----

    fn impl_out(ts: TokenStream2) -> String {
        let item: ItemImpl = syn::parse2(ts).expect("parse impl");
        expand_impl(&item).expect("expansion ok").to_string()
    }

    #[test]
    fn wiring_in_classified_storage_rejected() {
        // Handle as state, caller as pending payload, plain Caller
        // (never registered), handle in a caller interface's
        // argument type: wiring is not data.
        for ts in [
            quote!(
                pub struct C {
                    #[state(default = 0)]
                    pub child: CompHandle<Child>,
                }
            ),
            quote!(
                pub struct C {
                    #[pending]
                    pub req: Pending<Caller<u64, ()>>,
                }
            ),
            quote!(
                pub struct C {
                    pub send: Caller<u64, ()>,
                }
            ),
            quote!(
                pub struct C {
                    #[caller]
                    pub send: Caller<CompHandle<Child>, ()>,
                }
            ),
        ] {
            let msg = component_err(ts);
            assert!(msg.contains("interface-only access"), "{msg}");
        }
    }

    #[test]
    fn hierarchy_link_and_caller_fields_classified() {
        let comp: CompStruct = syn::parse2(quote!(
            pub struct Top {
                #[caller]
                pub send: Caller<u64, ()>,
                pub child: CompHandle<Child>,
                pub children: [CompHandle<Child>; 2],
                pub maybe: Option<CompHandle<Child>>,
                pub cfg: Config,
                #[state(default = 0)]
                pub n: u64,
            }
        ))
        .expect("parse");
        let out = expand_component(&comp).expect("expansion ok").to_string();
        for name in [
            "__CL_FIELD_CLASS_send",
            "__CL_FIELD_CLASS_child",
            "__CL_FIELD_CLASS_children",
            "__CL_FIELD_CLASS_maybe",
            "__CL_FIELD_CLASS_cfg",
            "__CL_FIELD_CLASS_n",
        ] {
            assert!(out.contains(name), "{name} missing: {out}");
        }
    }

    #[test]
    fn action_touch_forms_emit_interface_assertions() {
        // Each banned channel becomes a const assertion against the
        // field-class constant: direct handle read/clone, handle
        // array shape, caller clone, call through a non-caller
        // field, helper reference to a handle field, deep path
        // through a handle-containing root, guard touch.
        let cases: Vec<(TokenStream2, &str)> = vec![
            (
                quote!(
                    impl C {
                        #[once]
                        pub fn up(&mut self) {
                            let _h = self.child.clone();
                            self.seen_next.set(1);
                        }
                    }
                ),
                "__CL_IFC_up_child_touch",
            ),
            (
                quote!(
                    impl C {
                        #[once]
                        pub fn up(&mut self) {
                            self.seen_next.set(self.children.len() as u64);
                        }
                    }
                ),
                "__CL_IFC_up_children_control",
            ),
            (
                quote!(
                    impl C {
                        #[once]
                        pub fn up(&mut self) {
                            let _c = self.send.clone();
                        }
                    }
                ),
                "__CL_IFC_up_send_touch",
            ),
            (
                quote!(
                    impl C {
                        #[once]
                        pub fn up(&mut self) {
                            let _ = self.child.try_call(1);
                        }
                    }
                ),
                "__CL_IFC_up_child_call",
            ),
            (
                quote!(
                    impl C {
                        #[once]
                        pub fn up(&mut self) {
                            pure::poke(&mut self.child);
                        }
                    }
                ),
                "__CL_IFC_up_child_touch",
            ),
            (
                quote!(
                    impl C {
                        #[once]
                        pub fn up(&mut self) {
                            pure::peek(&self.send);
                        }
                    }
                ),
                "__CL_IFC_up_send_touch",
            ),
            (
                quote!(
                    impl C {
                        #[once]
                        pub fn up(&mut self) {
                            let _h = self.wrap.child.clone();
                        }
                    }
                ),
                "__CL_IFC_up_wrap_touch",
            ),
            (
                quote!(
                    impl C {
                        #[callee(rdy = self.child_count > 0)]
                        pub fn recv(&mut self, v: u64) {
                            self.req.set(v);
                        }
                    }
                ),
                "__CL_IFC_recv_child_count_touch",
            ),
        ];
        for (ts, needle) in cases {
            let out = impl_out(ts);
            assert!(out.contains(needle), "{needle} missing: {out}");
            assert!(out.contains("interface-only access"), "{out}");
            assert!(out.contains("query"), "{out}");
        }
    }

    #[test]
    fn legal_caller_forms_emit_call_and_control_assertions() {
        // Caller call/try_call/rdy, caller-array shape read, plain
        // config deep path, and own-state struct field stay legal:
        // expansion succeeds and asserts the caller class for the
        // call form only.
        let out = impl_out(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    if self.send.len() == 2 && self.send[0].rdy() {
                        let _ = self.send[0].try_call(self.cfg.depth);
                        self.send[1].call(self.held.payload);
                    }
                }
            }
        ));
        assert!(out.contains("__CL_IFC_up_send_call"), "{out}");
        assert!(out.contains("__CL_IFC_up_send_control"), "{out}");
        assert!(out.contains("__CL_IFC_up_cfg_touch"), "{out}");
        assert!(out.contains("__CL_IFC_up_held_touch"), "{out}");
    }

    #[test]
    fn borrow_and_handle_methods_in_action_rejected() {
        for ts in [
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        self.seen_next.set(self.child.borrow().n);
                    }
                }
            ),
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        self.child.borrow_mut().n = 1;
                    }
                }
            ),
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        self.seen_next.set(self.child.id() as u64);
                    }
                }
            ),
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        if self.send.is_bound() {
                            let _ = self.send.try_call(1);
                        }
                    }
                }
            ),
        ] {
            let msg = impl_err(ts);
            assert!(msg.contains("interface-only access"), "{msg}");
            assert!(
                msg.contains("borrow()") || msg.contains("call/try_call/rdy"),
                "{msg}"
            );
        }
    }

    #[test]
    fn wiring_named_in_action_signature_or_body_rejected() {
        for ts in [
            quote!(
                impl C {
                    #[callee]
                    pub fn recv(&mut self, h: CompHandle<Child>) {
                        self.req.set(1);
                    }
                }
            ),
            quote!(
                impl C {
                    #[callee]
                    pub fn give(&mut self) -> Caller<u64, ()> {
                        self.req.set(1);
                    }
                }
            ),
            quote!(
                impl C {
                    #[once]
                    pub fn up(&mut self) {
                        let _c = Caller::<u64, ()>::unbound();
                    }
                }
            ),
            quote!(
                impl C {
                    pub fn helper(&self, h: &CompHandle<Child>) -> u64 {
                        self.n
                    }
                }
            ),
        ] {
            let msg = impl_err(ts);
            assert!(msg.contains("interface-only access"), "{msg}");
        }
    }

    #[test]
    fn guard_caller_call_rejected() {
        let msg = impl_err(quote!(
            impl C {
                #[callee(rdy = self.send.rdy())]
                pub fn recv(&mut self, v: u64) {
                    self.req.set(v);
                }
            }
        ));
        assert!(msg.contains("interface-only access"), "{msg}");
        assert!(msg.contains("guard"), "{msg}");
    }

    #[test]
    fn pure_helper_wiring_rejected() {
        for ts in [
            quote!(
                pub mod pure {
                    pub fn f(h: &CompHandle<Child>) -> u64 { 1 }
                }
            ),
            quote!(
                pub mod pure {
                    pub fn f(c: &mut Caller<u64, ()>) { }
                }
            ),
            quote!(
                pub mod pure {
                    pub fn f(x: u64) -> Caller<u64, ()> { x }
                }
            ),
            quote!(
                pub mod pure {
                    pub struct Wrap { pub child: CompHandle<Child> }
                }
            ),
            quote!(
                pub mod pure {
                    pub use super::CompHandle;
                    pub fn f(x: u64) -> u64 { x }
                }
            ),
            quote!(
                pub mod pure {
                    pub fn f(h: Hidden) -> u64 { h.borrow().n }
                }
            ),
        ] {
            let msg = pure_err(ts);
            assert!(msg.contains("interface-only access"), "{msg}");
        }
    }

    // ---- SV P0 synth subset (macro layer) ----

    fn synth_component_err(attr: TokenStream2, ts: TokenStream2) -> String {
        expand_component_item(attr, ts)
            .err()
            .expect("expansion must fail")
            .to_string()
    }

    #[test]
    fn synth_usize_and_float_storage_rejected() {
        for (ty, needle) in [(quote!(usize), "usize"), (quote!(f64), "f64")] {
            let msg = synth_component_err(
                quote!(synth),
                quote!(
                    pub struct C {
                        #[state(default = 0)]
                        pub x: #ty,
                    }
                ),
            );
            assert!(msg.contains("synth subset") && msg.contains(needle), "{msg}");
        }
        // Pending payload and caller port types are checked too.
        let msg = synth_component_err(
            quote!(synth),
            quote!(
                pub struct C {
                    #[pending]
                    pub req: Pending<usize>,
                }
            ),
        );
        assert!(msg.contains("usize"), "{msg}");
        let msg = synth_component_err(
            quote!(blackbox),
            quote!(
                pub struct C {
                    #[caller]
                    pub send: Caller<f32, ()>,
                }
            ),
        );
        assert!(msg.contains("f32"), "{msg}");
        // Unmarked: the same fields are legal CL.
        expand_component_item(
            quote!(),
            quote!(
                pub struct C {
                    #[state(default = 0)]
                    pub x: usize,
                    #[state(default = 0.0)]
                    pub y: f64,
                }
            ),
        )
        .expect("unmarked component expands");
        // Handle fields are hierarchy links, exempt from the scan.
        expand_component_item(
            quote!(synth),
            quote!(
                pub struct C {
                    pub child: CompHandle<Child>,
                    #[state(default = 0)]
                    pub x: u32,
                }
            ),
        )
        .expect("synth top with handle field expands");
    }

    #[test]
    fn component_registration_metadata() {
        // Batch 5b/5c structured registration: field table,
        // caller/probe records and hook ops as data.
        let reg = derive_component_registration(
            quote!(synth),
            quote!(
                pub struct C {
                    #[state(default = 0)]
                    pub x: u32,
                    #[next]
                    pub x_next: Next<u32>,
                    #[pending(vis = bypass)]
                    pub req: Pending<u64>,
                    #[pending]
                    pub batch: PendingBatch<u64, 4>,
                    #[caller]
                    pub send: Caller<u64, ()>,
                    #[caller]
                    pub lat: [LatencyCaller<u64, u64>; 2],
                    #[probe(layer = "dbg", expr = self.x)]
                    pub x_probe: Probe<u32>,
                    #[probe(rw, layer = "dbg", target = self.x)]
                    pub x_force: Probe<u32>,
                    pub cfg_v: u32,
                }
            ),
        )
        .expect("registration derives");
        assert_eq!(reg.name, "C");
        assert_eq!(reg.synth, "synth");
        assert_eq!(reg.fields.len(), 9);
        assert_eq!(reg.fields[1].paired_state.as_deref(), Some("x"));
        assert_eq!(reg.fields[2].vis.as_deref(), Some("bypass"));
        assert!(reg.fields[3].batch);
        assert_eq!(reg.fields[4].caller_kind.as_deref(), Some("caller"));
        assert_eq!(reg.fields[5].caller_kind.as_deref(), Some("latency"));
        assert_eq!(reg.fields[5].shape, "array");
        assert!(!reg.fields[4].trace && !reg.fields[6].trace);
        assert!(reg.fields[0].trace);
        assert_eq!(reg.caller_fields, vec!["send", "lat"]);
        assert_eq!(reg.plain_fields, vec!["cfg_v"]);
        assert_eq!(reg.probes.len(), 2);
        assert_eq!(reg.probes[0].layer, "dbg");
        assert!(!reg.probes[0].rw);
        assert!(reg.probes[1].rw);
        assert_eq!(reg.probes[1].target.as_deref(), Some("x"));
        assert_eq!(reg.probes[1].target_kind.as_deref(), Some("state"));
        assert!(!reg.probes[1].apply_at_end);
        let ops = |v: &[HookOp]| {
            v.iter()
                .map(|h| format!("{}:{}", h.op, h.field))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ops(&reg.reset),
            vec![
                "reset_default:x",
                "invalidate:x_next",
                "invalidate:req",
                "invalidate:batch"
            ]
        );
        assert_eq!(ops(&reg.auto_commit), vec!["auto_commit:x_next"]);
        assert_eq!(reg.auto_commit[0].paired.as_deref(), Some("x"));
        assert_eq!(
            ops(&reg.clear),
            vec!["clear_next:x_next", "clear_consumed:req", "clear_consumed:batch"]
        );
        // Interface contracts as data.
        let tr: syn::ItemTrait = syn::parse_quote!(
            pub trait QueueIfc<T> {
                #[callee(vis = bypass, sets = 1, calls = 0)]
                fn enq(&mut self, msg: T);
            }
        );
        let contracts = derive_interface_contracts(&tr).expect("contracts derive");
        assert_eq!(contracts.len(), 1);
        assert_eq!(contracts[0].interface, "QueueIfc");
        assert_eq!(contracts[0].method, "enq");
        assert_eq!(
            contracts[0].bound,
            vec![
                ("vis".to_string(), "bypass".to_string()),
                ("sets".to_string(), "1".to_string()),
                ("calls".to_string(), "0".to_string()),
            ]
        );
    }

    #[test]
    fn synth_marker_recorded_and_unknown_arg_rejected() {
        let out = expand_component_item(
            quote!(synth),
            quote!(
                pub struct C {
                    #[state(default = 0)]
                    pub x: u32,
                }
            ),
        )
        .expect("synth expands")
        .to_string();
        assert!(out.contains("__CL_SYNTH : u8 = 1"), "{out}");
        assert!(out.contains("ratchet_cl :: synth"), "{out}");
        assert!(out.contains("SynthClass :: Synth"), "{out}");
        let msg = synth_component_err(
            quote!(fast),
            quote!(pub struct C { #[state(default = 0)] pub x: u32 }),
        );
        assert!(msg.contains("unknown #[cl_component] argument"), "{msg}");
        let msg = synth_component_err(
            quote!(synth, blackbox),
            quote!(pub struct C { #[state(default = 0)] pub x: u32 }),
        );
        assert!(msg.contains("at most one"), "{msg}");
    }

    #[test]
    fn synth_body_findings_emit_const_assertions() {
        // `?`, unbounded while, match guard, float
        // literal: each becomes a const assertion gated on
        // __CL_SYNTH == 1 (the impl macro cannot see the marker).
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[callee]
                pub fn f(&mut self, v: Option<u64>) -> Option<u64> {
                    let x = v?;
                    Some(x)
                }
                #[once]
                pub fn up(&mut self) {
                    while self.x > 0 {
                        self.x -= 1;
                    }
                    while self.flag {
                        self.x -= 1;
                    }
                    let y = match self.x {
                        0 => 1,
                        n if n > 3 => 2,
                        _ => 3,
                    };
                    let z = 1.5;
                }
            }
        ))
        .expect("parse impl");
        let out = expand_impl(&item).expect("expansion ok").to_string();
        for needle in [
            "__CL_SYNTH_f_0",
            "__CL_SYNTH_up_0",
            "unbounded `while`",
            "match guard",
            "float literal",
        ] {
            assert!(out.contains(needle), "missing {needle}: {out}");
        }
        // Bounded while produced no finding: exactly the findings
        // above (while-unbounded, guard, float = 3). Direct action
        // recursion is already banned by the §2 call restriction;
        // helper recursion reachable from synth is the driver's
        // call-graph check (fixture synth-recursion).
        assert!(out.contains("__CL_SYNTH_up_2"), "{out}");
        assert!(!out.contains("__CL_SYNTH_up_3"), "{out}");
    }

    #[test]
    fn synth_data_dependent_for_range_finding() {
        // Data-dependent range bounds are a named subset
        // exclusion (static unroll only); const ranges, const
        // generics, and batch drain views produce no finding.
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    for i in 0..self.n {
                        self.x += i as u64;
                    }
                    for i in 0..4 {
                        self.x += i as u64;
                    }
                    for i in 0..N {
                        self.x += i as u64;
                    }
                    for i in 0..MAX_ENTRIES {
                        self.x += i as u64;
                    }
                    for v in self.batch.drain() {
                        self.x += v;
                    }
                    while self.flag {
                        self.x -= 1;
                    }
                }
            }
        ))
        .expect("parse impl");
        let out = expand_impl(&item).expect("expansion ok").to_string();
        assert!(out.contains("data-dependent `for` range bound"), "{out}");
        assert!(out.contains("unbounded `while`"), "{out}");
        // Exactly two findings (data range + unbounded while).
        assert!(out.contains("__CL_SYNTH_up_1"), "{out}");
        assert!(!out.contains("__CL_SYNTH_up_2"), "{out}");
    }

    #[test]
    fn synth_callee_port_type_assertion_and_family_exempt() {
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[callee]
                pub fn f(&mut self, v: usize) { self.x = v as u32; }
                #[callee(family)]
                pub fn g(&mut self, idx: usize, v: u64) { self.req[idx].set(v); }
            }
        ))
        .expect("parse impl");
        let out = expand_impl(&item).expect("expansion ok").to_string();
        assert!(out.contains("__CL_SYNTH_PORT_f"), "{out}");
        assert!(!out.contains("__CL_SYNTH_PORT_g"), "{out}");
        assert!(out.contains("action_callee_family"), "{out}");
    }

    #[test]
    fn divmod_sites_and_assert_note_collected() {
        let item: ItemImpl = syn::parse2(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let q = self.x / 3;
                    let r = self.x % self.d;
                    assert!(self.send.try_call(q).is_some());
                    self.y = q + r;
                }
            }
        ))
        .expect("parse impl");
        let out = expand_impl(&item).expect("expansion ok").to_string();
        assert!(out.contains("DivModOp :: Div"), "{out}");
        assert!(out.contains("DivModOp :: Mod"), "{out}");
        assert!(out.contains("divisor_const : Some (true)"), "{out}");
        assert!(out.contains("divisor_const : Some (false)"), "{out}");
        assert!(out.contains("side-effecting assert"), "{out}");
    }
}

// ============================ waveform tracing (§9.1) ============================
//
// Code generation for FST trace metadata: per-field describe/sample
// closures (from `#[cl_component]`), per-callee argument/return
// metadata (from `#[cl_impl]`), and the `#[derive(ClTrace)]`
// expansion for payload structs/enums.
//
// Dispatch rule (see `ratchet::trace` module docs): a type that
// implements `TraceValue` flattens to leaves; anything else is one
// opaque raw-image signal. The macros emit wrapper dispatch
// (`TraceWrap<T>`), which resolves to the specific impl when one
// exists and to the opaque fallback otherwise — except for a generic
// parameter carrying a syntactic `TraceValue` bound, which the macro
// can see and dispatches directly.

/// Generic parameter names carrying a `TraceValue` bound (in the
/// parameter list or the where clause).
fn trace_bound_params(generics: &Generics) -> Vec<String> {
    let mut out = Vec::new();
    let has_bound = |bounds: &Punctuated<syn::TypeParamBound, Token![+]>| {
        bounds.iter().any(|b| {
            matches!(b, syn::TypeParamBound::Trait(t)
                if t.path.segments.last().is_some_and(|s| s.ident == "TraceValue"))
        })
    };
    for p in &generics.params {
        if let syn::GenericParam::Type(t) = p {
            if has_bound(&t.bounds) {
                out.push(t.ident.to_string());
            }
        }
    }
    if let Some(w) = &generics.where_clause {
        for pred in &w.predicates {
            if let syn::WherePredicate::Type(pt) = pred {
                if has_bound(&pt.bounds) {
                    if let Type::Path(p) = &pt.bounded_ty {
                        if let Some(id) = p.path.get_ident() {
                            out.push(id.to_string());
                        }
                    }
                }
            }
        }
    }
    out
}

/// If `ty` is `Name<U>` (any path ending in `Name`), return U.
fn inner_of(ty: &Type, name: &str) -> Option<Type> {
    if let Type::Path(p) = ty {
        if let Some(seg) = p.path.segments.last() {
            if seg.ident == name {
                if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                    for a in &args.args {
                        if let syn::GenericArgument::Type(t) = a {
                            return Some(t.clone());
                        }
                    }
                }
            }
        }
    }
    None
}

/// Element type of an array / vec field type.
fn elem_of(ty: &Type) -> Option<Type> {
    match ty {
        Type::Array(a) => Some((*a.elem).clone()),
        _ => inner_of(ty, "Vec"),
    }
}

fn is_bound_param(ty: &Type, bound: &[String]) -> bool {
    matches!(ty, Type::Path(p) if p.path.get_ident()
        .is_some_and(|id| bound.iter().any(|b| b == &id.to_string())))
}

/// Describe-dispatch statement for type `ty` at `path` into `out`.
fn describe_dispatch(
    ty: &Type,
    bound: &[String],
    path: &TokenStream2,
    out: &TokenStream2,
) -> TokenStream2 {
    if is_bound_param(ty, bound) {
        quote!(<#ty as ::ratchet::TraceValue>::trace_describe(#path, #out);)
    } else {
        quote!({
            use ::ratchet::TraceDescribeDispatch as _;
            // Describe dispatch is type-level: the receiver is a
            // fabricated reference to uninitialized storage and
            // describe impls must not dereference it (see
            // ratchet::trace). This is what lets a payload type
            // with no #[derive(ClTrace)] fall back to one opaque
            // signal instead of failing to compile.
            let __cl_buf =
                ::std::boxed::Box::new(::std::mem::MaybeUninit::<#ty>::uninit());
            let __cl_r: &#ty = unsafe { &*__cl_buf.as_ptr() };
            __cl_r.trace_describe_dispatch(#path, #out);
        })
    }
}

/// Sample-dispatch statement; `value` is an expression of type `&ty`.
fn sample_dispatch(
    ty: &Type,
    bound: &[String],
    value: &TokenStream2,
    out: &TokenStream2,
) -> TokenStream2 {
    if is_bound_param(ty, bound) {
        quote!(<#ty as ::ratchet::TraceValue>::trace_sample(#value, #out);)
    } else {
        quote!({
            use ::ratchet::TraceSampleDispatch as _;
            (#value).trace_sample_dispatch(#out);
        })
    }
}

/// Sample an `Option<&ty>` (stale payload): the value if present,
/// x-filled leaves otherwise.
fn sample_opt_dispatch(
    ty: &Type,
    bound: &[String],
    opt: &TokenStream2,
    out: &TokenStream2,
) -> TokenStream2 {
    let describe = describe_dispatch(
        ty,
        bound,
        &quote!(&mut __cl_p),
        &quote!(&mut __cl_defs),
    );
    let sample = sample_dispatch(ty, bound, &quote!(__cl_v), out);
    quote!(
        match #opt {
            ::std::option::Option::Some(__cl_v) => { #sample }
            ::std::option::Option::None => {
                let mut __cl_defs: ::std::vec::Vec<::ratchet::TraceSignalDef> =
                    ::std::vec::Vec::new();
                let mut __cl_p: ::std::vec::Vec<::std::string::String> =
                    ::std::vec![::std::string::String::from("x")];
                #describe
                for __cl_d in __cl_defs {
                    #out.push(::ratchet::leaf_x(__cl_d.width));
                }
            }
        }
    )
}

/// One-bit leaf definition at the current path (valid/consumed/init).
fn bit_def(path: &TokenStream2, out: &TokenStream2) -> TokenStream2 {
    quote!(
        #out.push(::ratchet::TraceSignalDef {
            path: #path.clone(),
            width: 1,
            kind: ::ratchet::TraceKind::Bit,
            enum_names: ::std::option::Option::None,
        });
    )
}

/// Describe/sample bodies for one slot-like element (pending / next /
/// poison) whose path segment is already pushed, or for a plain
/// value element. `elem` is the element type; `access` is an
/// expression for the element place (sample side).
fn slot_describe(
    class: FieldClassKind,
    elem: &Type,
    bound: &[String],
    path: &TokenStream2,
    out: &TokenStream2,
    // Capacity expression for a batch element (§9.1 ruling A): the
    // entry count is a registration-time value, read off the live
    // component in the describe closure.
    cap_expr: Option<&TokenStream2>,
) -> TokenStream2 {
    match class {
        FieldClassKind::Pending if inner_of(elem, "PendingBatch").is_some() => {
            // Batch (§9.1): `<name>.len` (occupancy, width enough for
            // the capacity) plus `<name>.entries[i]` payload per
            // capacity slot, stale beyond len, x before first write.
            let inner = inner_of(elem, "PendingBatch").unwrap();
            let entry = describe_dispatch(&inner, bound, path, out);
            let cap = cap_expr.expect("batch describe needs capacity");
            quote!(
                {
                    let __cl_cap = #cap;
                    let __cl_w =
                        (usize::BITS - __cl_cap.leading_zeros()).max(1);
                    #path.push(::std::string::String::from("len"));
                    #out.push(::ratchet::TraceSignalDef {
                        path: #path.clone(),
                        width: __cl_w,
                        kind: ::ratchet::TraceKind::Logic,
                        enum_names: ::std::option::Option::None,
                    });
                    #path.pop();
                    for __cl_i in 0..__cl_cap {
                        #path.push(::std::format!("entries[{}]", __cl_i));
                        #entry
                        #path.pop();
                    }
                }
            )
        }
        FieldClassKind::Pending => {
            let inner = inner_of(elem, "Pending").unwrap_or_else(|| elem.clone());
            let payload = describe_dispatch(&inner, bound, path, out);
            let valid = bit_def(path, out);
            let consumed = bit_def(path, out);
            quote!(
                #path.push(::std::string::String::from("valid"));
                #valid
                #path.pop();
                #path.push(::std::string::String::from("consumed"));
                #consumed
                #path.pop();
                #path.push(::std::string::String::from("payload"));
                #payload
                #path.pop();
            )
        }
        FieldClassKind::Next => {
            let inner = inner_of(elem, "Next").unwrap_or_else(|| elem.clone());
            let value = describe_dispatch(&inner, bound, path, out);
            let valid = bit_def(path, out);
            quote!(
                #path.push(::std::string::String::from("valid"));
                #valid
                #path.pop();
                #path.push(::std::string::String::from("value"));
                #value
                #path.pop();
            )
        }
        _ => {
            // State/plain: Poison<T> gets init + value; anything else
            // dispatches as a plain value.
            if let Some(inner) = inner_of(elem, "Poison") {
                let value = describe_dispatch(&inner, bound, path, out);
                let init = bit_def(path, out);
                quote!(
                    #path.push(::std::string::String::from("init"));
                    #init
                    #path.pop();
                    #path.push(::std::string::String::from("value"));
                    #value
                    #path.pop();
                )
            } else {
                describe_dispatch(elem, bound, path, out)
            }
        }
    }
}

fn slot_sample(
    class: FieldClassKind,
    elem: &Type,
    bound: &[String],
    access: &TokenStream2,
    out: &TokenStream2,
) -> TokenStream2 {
    match class {
        FieldClassKind::Pending if inner_of(elem, "PendingBatch").is_some() => {
            let inner = inner_of(elem, "PendingBatch").unwrap();
            let entry = sample_opt_dispatch(
                &inner,
                bound,
                &quote!((#access).__cl_trace_entry(__cl_i)),
                out,
            );
            quote!(
                {
                    let __cl_cap = (#access).capacity();
                    let __cl_w =
                        (usize::BITS - __cl_cap.leading_zeros()).max(1);
                    #out.push(::ratchet::trace::leaf_bits(
                        (#access).len() as u128,
                        __cl_w,
                    ));
                    for __cl_i in 0..__cl_cap {
                        #entry
                    }
                }
            )
        }
        FieldClassKind::Pending => {
            let inner = inner_of(elem, "Pending").unwrap_or_else(|| elem.clone());
            let payload =
                sample_opt_dispatch(&inner, bound, &quote!((#access).__cl_trace_payload()), out);
            quote!(
                #out.push(::ratchet::leaf_bool((#access).valid()));
                #out.push(::ratchet::leaf_bool((#access).consumed()));
                #payload
            )
        }
        FieldClassKind::Next => {
            let inner = inner_of(elem, "Next").unwrap_or_else(|| elem.clone());
            let value =
                sample_opt_dispatch(&inner, bound, &quote!((#access).__cl_trace_payload()), out);
            quote!(
                #out.push(::ratchet::leaf_bool((#access).valid()));
                #value
            )
        }
        _ => {
            if let Some(inner) = inner_of(elem, "Poison") {
                let value = sample_opt_dispatch(
                    &inner,
                    bound,
                    &quote!((#access).__cl_trace_payload()),
                    out,
                );
                quote!(
                    #out.push(::ratchet::leaf_bool((#access).is_init()));
                    #value
                )
            } else {
                sample_dispatch(elem, bound, &quote!(&(#access)), out)
            }
        }
    }
}

/// Per-field trace metadata tokens for `#[cl_component]` registration.
/// `None` for caller fields (traced as interface signals at the
/// callee) and `CompHandle` plain fields (hierarchy links; the
/// target component traces as its own scope).
fn field_trace_tokens(f: &CompField, bound: &[String]) -> Option<TokenStream2> {
    if f.class == FieldClassKind::Caller {
        return None;
    }
    // Probe fields are not FST signals (§1/§9.1): the design
    // signals they compute from are traced as themselves; the
    // probe value is observable via ProbeHandle and named in the
    // design snapshot / KDB layer grouping.
    if f.class == FieldClassKind::Probe || f.class == FieldClassKind::Ghost {
        // Ghost fields are not FST signals (Tier 2): formal-
        // only history, readable by the test harness through
        // the field itself, never traced.
        return None;
    }
    if f.class == FieldClassKind::Plain && type_contains(&f.ty, "CompHandle") {
        return None;
    }
    let n = &f.name;
    let fname = f.name.to_string();
    let path = quote!(path);
    let out = quote!(out);
    let shape = shape_of(&f.ty);
    // Array state/plain values dispatch whole (array TraceValue /
    // opaque fallback), except arrays of slots/poison, which are
    // per-element. Vec fields are always per-element (length is a
    // registration-time value).
    let per_element = match shape {
        ShapeKind::Single => false,
        ShapeKind::Vec => true,
        ShapeKind::Array => {
            matches!(f.class, FieldClassKind::Pending | FieldClassKind::Next)
                || elem_of(&f.ty).is_some_and(|e| inner_of(&e, "Poison").is_some())
        }
    };
    let (describe_body, sample_body) = if per_element {
        let elem = elem_of(&f.ty).unwrap_or_else(|| f.ty.clone());
        let cap_expr = quote!(rc.borrow().#n[__cl_i].capacity());
        let d = slot_describe(f.class, &elem, bound, &path, &out, Some(&cap_expr));
        let s = slot_sample(f.class, &elem, bound, &quote!(__cl_elem), &out);
        (
            quote!(
                let __cl_len = rc.borrow().#n.len();
                for __cl_i in 0..__cl_len {
                    path.push(::std::format!("{}[{}]", #fname, __cl_i));
                    #d
                    path.pop();
                }
            ),
            quote!(
                let __cl_comp = rc.borrow();
                for __cl_elem in __cl_comp.#n.iter() {
                    #s
                }
            ),
        )
    } else {
        let cap_expr = quote!(rc.borrow().#n.capacity());
        let d = slot_describe(f.class, &f.ty, bound, &path, &out, Some(&cap_expr));
        let s = slot_sample(f.class, &f.ty, bound, &quote!(__cl_comp.#n), &out);
        (
            quote!(
                path.push(::std::string::String::from(#fname));
                #d
                path.pop();
            ),
            quote!(
                let __cl_comp = rc.borrow();
                #s
            ),
        )
    };
    let class_tokens = match f.class {
        FieldClassKind::State => quote!(::ratchet::FieldClass::State),
        FieldClassKind::Pending => quote!(::ratchet::FieldClass::Pending),
        FieldClassKind::Next => quote!(::ratchet::FieldClass::Next),
        FieldClassKind::Caller => quote!(::ratchet::FieldClass::Caller),
        FieldClassKind::Plain => quote!(::ratchet::FieldClass::Plain),
        FieldClassKind::Probe => quote!(::ratchet::FieldClass::Probe),
                FieldClassKind::Ghost => quote!(::ratchet::FieldClass::Ghost),
    };
    Some(quote!(::ratchet::FieldTrace {
        name: ::std::string::String::from(#fname),
        class: #class_tokens,
        describe: ::std::rc::Rc::new({
            let rc = rc.clone();
            move |path: &mut ::std::vec::Vec<::std::string::String>,
                  out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>| {
                #describe_body
            }
        }),
        sample: ::std::rc::Rc::new({
            let rc = rc.clone();
            move |out: &mut ::std::vec::Vec<::ratchet::TraceLeaf>| {
                #sample_body
            }
        }),
    }))
}

/// Argument/return trace metadata tokens for one callee method.
/// `call_args` excludes the family index; `arg_ty` is the caller
/// argument type (`()`, the single type, or a tuple).
fn method_trace_meta_tokens(
    call_args: &[(Ident, Type)],
    arg_ty: &TokenStream2,
    ret_ty: &Type,
    bound: &[String],
) -> TokenStream2 {
    let path = quote!(path);
    let out = quote!(out);
    let mut arg_describe = TokenStream2::new();
    for (aname, aty) in call_args {
        let aname_s = aname.to_string();
        let d = describe_dispatch(aty, bound, &path, &out);
        arg_describe.extend(quote!(
            path.push(::std::string::String::from(#aname_s));
            #d
            path.pop();
        ));
    }
    let ret_is_unit = type_key(ret_ty) == "()";
    let ret_describe = if ret_is_unit {
        TokenStream2::new()
    } else {
        let d = describe_dispatch(ret_ty, bound, &path, &out);
        quote!(
            path.push(::std::string::String::from("ret"));
            #d
            path.pop();
        )
    };
    let mut arg_sample = TokenStream2::new();
    match call_args.len() {
        0 => {}
        1 => {
            arg_sample = sample_dispatch(&call_args[0].1, bound, &quote!(__cl_args), &out);
        }
        _ => {
            for (i, (_, aty)) in call_args.iter().enumerate() {
                let idx = syn::Index::from(i);
                let s = sample_dispatch(aty, bound, &quote!(&__cl_args.#idx), &out);
                arg_sample.extend(s);
            }
        }
    }
    let ret_sample = if ret_is_unit {
        TokenStream2::new()
    } else {
        sample_dispatch(ret_ty, bound, &quote!(__cl_ret), &out)
    };
    quote!(::ratchet::MethodTraceMeta {
        arg_describe: ::std::rc::Rc::new(
            move |path: &mut ::std::vec::Vec<::std::string::String>,
                  out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>| {
                #arg_describe
            },
        ),
        ret_describe: ::std::rc::Rc::new(
            move |path: &mut ::std::vec::Vec<::std::string::String>,
                  out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>| {
                #ret_describe
            },
        ),
        arg_sample: ::std::rc::Rc::new(
            move |__cl_args: &#arg_ty,
                  out: &mut ::std::vec::Vec<::ratchet::TraceLeaf>| {
                #arg_sample
            },
        ),
        ret_sample: ::std::rc::Rc::new(
            move |__cl_ret: &#ret_ty,
                  out: &mut ::std::vec::Vec<::ratchet::TraceLeaf>| {
                #ret_sample
            },
        ),
    })
}

// ---------- #[derive(ClTrace)] ----------

/// Macro-time division guard check for sva! arithmetic
/// predicates (Tier 2): every `/`/`%` denominator must be a
/// nonzero constant or syntactically guarded nonzero in the
/// same predicate (`d != 0 && x / d == q`,
/// `d == 0 || x / d == q`). Unguarded dynamic division and
/// const-zero divisors refuse by name at macro time; the
/// formal property parser enforces the identical rule.
fn check_sva_division_guards(text: &str) -> Result<(), String> {
    // SV expression forms (bitwise/ternary/select/sized
    // literal) do not syn-parse; the runtime expression
    // parser refuses unguarded division by name there.
    let expr: Expr = match syn::parse_str(text) {
        Ok(expr) => expr,
        Err(_) => return Ok(()),
    };
    fn text_of(e: &Expr) -> String {
        e.to_token_stream().to_string()
    }
    fn const_val(e: &Expr) -> Option<i128> {
        match e {
            Expr::Lit(l) => match &l.lit {
                syn::Lit::Int(v) => v.base10_parse::<i128>().ok(),
                _ => None,
            },
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => {
                const_val(&u.expr).map(|v| -v)
            }
            Expr::Paren(p) => const_val(&p.expr),
            Expr::Group(g) => const_val(&g.expr),
            _ => None,
        }
    }
    fn test_denom(e: &Expr, nonzero: bool) -> Option<String> {
        match e {
            Expr::Paren(p) => test_denom(&p.expr, nonzero),
            Expr::Group(g) => test_denom(&g.expr, nonzero),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Not(_)) => {
                test_denom(&u.expr, !nonzero)
            }
            Expr::Binary(b) => {
                use syn::BinOp::*;
                match (b.op, nonzero) {
                    (Ne(_), true) | (Eq(_), false) => {
                        if const_val(&b.right) == Some(0) {
                            Some(text_of(&b.left))
                        } else if const_val(&b.left) == Some(0) {
                            Some(text_of(&b.right))
                        } else {
                            None
                        }
                    }
                    (Gt(_), true) if const_val(&b.right) == Some(0) => {
                        Some(text_of(&b.left))
                    }
                    (Lt(_), true) if const_val(&b.left) == Some(0) => {
                        Some(text_of(&b.right))
                    }
                    (Ge(_), true) if const_val(&b.right) == Some(1) => {
                        Some(text_of(&b.left))
                    }
                    (Le(_), true) if const_val(&b.left) == Some(1) => {
                        Some(text_of(&b.right))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
    fn collect(e: &Expr, out: &mut Vec<String>) {
        match e {
            Expr::Paren(p) => collect(&p.expr, out),
            Expr::Group(g) => collect(&g.expr, out),
            Expr::Unary(u) => collect(&u.expr, out),
            Expr::Binary(b) => {
                let nonzero = match b.op {
                    syn::BinOp::And(_) => Some(true),
                    syn::BinOp::Or(_) => Some(false),
                    _ => None,
                };
                if let Some(nonzero) = nonzero {
                    for side in [&b.left, &b.right] {
                        if let Some(d) = test_denom(side, nonzero) {
                            if !out.contains(&d) {
                                out.push(d);
                            }
                        }
                    }
                }
                collect(&b.left, out);
                collect(&b.right, out);
            }
            Expr::Call(c) => {
                for a in &c.args {
                    collect(a, out);
                }
            }
            _ => {}
        }
    }
    fn walk(e: &Expr, guards: &[String]) -> Result<(), String> {
        match e {
            Expr::Binary(b) => {
                if matches!(b.op, syn::BinOp::Div(_) | syn::BinOp::Rem(_)) {
                    match const_val(&b.right) {
                        Some(0) => {
                            return Err(
                                "sva!: division by const zero in arithmetic predicate (named refusal)"
                                    .to_string(),
                            )
                        }
                        Some(_) => {}
                        None if guards.contains(&text_of(&b.right)) => {}
                        None => {
                            return Err(format!(
                                "sva!: unguarded dynamic division by `{}` in arithmetic predicate: guard the denominator nonzero in the predicate (d != 0 && x / d == q) or use a const divisor (named refusal)",
                                text_of(&b.right)
                            ))
                        }
                    }
                }
                walk(&b.left, guards)?;
                walk(&b.right, guards)
            }
            Expr::Unary(u) => walk(&u.expr, guards),
            Expr::Paren(p) => walk(&p.expr, guards),
            Expr::Group(g) => walk(&g.expr, guards),
            Expr::Cast(c) => walk(&c.expr, guards),
            Expr::Field(f) => walk(&f.base, guards),
            Expr::Index(ix) => {
                walk(&ix.expr, guards)?;
                walk(&ix.index, guards)
            }
            Expr::Call(c) => {
                for a in &c.args {
                    walk(a, guards)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    let mut guards = Vec::new();
    collect(&expr, &mut guards);
    walk(&expr, &guards)
}

/// Expand `#[derive(ClTrace)]` on a struct or enum: `TraceValue`
/// impl flattening fields to leaves (enums: tag leaf plus per-variant
/// payload sections, inactive sections x-filled), plus the dispatch
/// impls that make wrapper dispatch find it. Generic type parameters
/// gain a `TraceValue` bound in the generated impls.
pub fn expand_trace_derive(input: &syn::DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    let bound: Vec<String> = input
        .generics
        .params
        .iter()
        .filter_map(|p| match p {
            syn::GenericParam::Type(t) => Some(t.ident.to_string()),
            _ => None,
        })
        .collect();
    let mut generics = input.generics.clone();
    for p in &mut generics.params {
        if let syn::GenericParam::Type(t) = p {
            let already = t.bounds.iter().any(|b| {
                matches!(b, syn::TypeParamBound::Trait(tr)
                    if tr.path.segments.last().is_some_and(|s| s.ident == "TraceValue"))
            });
            if !already {
                t.bounds.push(syn::parse_quote!(::ratchet::TraceValue));
            }
        }
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let path = quote!(path);
    let out = quote!(out);

    // Field list helper: (segment, type, sample access on `self`,
    // pattern binding name) for named/tuple fields.
    let fields_of = |fields: &syn::Fields| -> Vec<(String, Type, TokenStream2, Ident)> {
        match fields {
            syn::Fields::Named(named) => named
                .named
                .iter()
                .map(|f| {
                    let id = f.ident.clone().unwrap();
                    (id.to_string(), f.ty.clone(), quote!(&self.#id), id)
                })
                .collect(),
            syn::Fields::Unnamed(unnamed) => unnamed
                .unnamed
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let idx = syn::Index::from(i);
                    (
                        i.to_string(),
                        f.ty.clone(),
                        quote!(&self.#idx),
                        format_ident!("__cl_f{}", i),
                    )
                })
                .collect(),
            syn::Fields::Unit => Vec::new(),
        }
    };
    let describe_fields = |fields: &[(String, Type, TokenStream2, Ident)]| {
        let mut body = TokenStream2::new();
        for (seg, ty, _, _) in fields {
            let d = describe_dispatch(ty, &bound, &path, &out);
            body.extend(quote!(
                path.push(::std::string::String::from(#seg));
                #d
                path.pop();
            ));
        }
        body
    };

    let (describe_body, sample_body) = match &input.data {
        syn::Data::Struct(data) => {
            let fields = fields_of(&data.fields);
            let describe = describe_fields(&fields);
            let mut sample = TokenStream2::new();
            for (_, ty, access, _) in &fields {
                sample.extend(sample_dispatch(ty, &bound, access, &out));
            }
            (describe, sample)
        }
        syn::Data::Enum(data) => {
            let variants: Vec<&syn::Variant> = data.variants.iter().collect();
            let tag_width = {
                let n = variants.len().max(1);
                let mut w = 1u32;
                while (1usize << w) < n {
                    w += 1;
                }
                w
            };
            let names: Vec<String> =
                variants.iter().map(|v| v.ident.to_string()).collect();
            let mut describe = quote!(
                out.push(::ratchet::TraceSignalDef {
                    path: path.clone(),
                    width: #tag_width,
                    kind: ::ratchet::TraceKind::Enum,
                    enum_names: ::std::option::Option::Some(
                        ::std::vec![#(::std::string::String::from(#names)),*],
                    ),
                });
            );
            for v in &variants {
                let fields = fields_of(&v.fields);
                if fields.is_empty() {
                    continue;
                }
                let vname = v.ident.to_string();
                let d = describe_fields(&fields);
                describe.extend(quote!(
                    path.push(::std::string::String::from(#vname));
                    #d
                    path.pop();
                ));
            }
            // Tag sample: variant index in declaration order.
            let mut tag_arms = TokenStream2::new();
            for (i, v) in variants.iter().enumerate() {
                let vname = &v.ident;
                let pat = match &v.fields {
                    syn::Fields::Named(_) => quote!(Self::#vname { .. }),
                    syn::Fields::Unnamed(_) => quote!(Self::#vname(..)),
                    syn::Fields::Unit => quote!(Self::#vname),
                };
                let idx = i as u128;
                tag_arms.extend(quote!(#pat => #idx,));
            }
            let mut sample = quote!(
                out.push(::ratchet::trace::leaf_bits(
                    match self { #tag_arms },
                    #tag_width,
                ));
            );
            for v in &variants {
                let fields = fields_of(&v.fields);
                if fields.is_empty() {
                    continue;
                }
                let vname = &v.ident;
                let vname_s = vname.to_string();
                let pat = match &v.fields {
                    syn::Fields::Named(_) => {
                        let ids: Vec<&Ident> =
                            fields.iter().map(|f| &f.3).collect();
                        quote!(Self::#vname { #(#ids),* })
                    }
                    syn::Fields::Unnamed(_) => {
                        let ids: Vec<&Ident> =
                            fields.iter().map(|f| &f.3).collect();
                        quote!(Self::#vname(#(#ids),*))
                    }
                    syn::Fields::Unit => quote!(Self::#vname),
                };
                let mut active = TokenStream2::new();
                for (_, ty, _, binding) in &fields {
                    // Match ergonomics: bindings are &field-type.
                    active.extend(sample_dispatch(ty, &bound, &quote!(#binding), &out));
                }
                let d = describe_fields(&fields);
                sample.extend(quote!(
                    if let #pat = self {
                        #active
                    } else {
                        let mut __cl_defs: ::std::vec::Vec<::ratchet::TraceSignalDef> =
                            ::std::vec::Vec::new();
                        let mut __cl_path: ::std::vec::Vec<::std::string::String> =
                            ::std::vec![::std::string::String::from(#vname_s)];
                        let path = &mut __cl_path;
                        {
                            let out = &mut __cl_defs;
                            #d
                        }
                        for __cl_d in __cl_defs {
                            out.push(::ratchet::leaf_x(__cl_d.width));
                        }
                    }
                ));
            }
            (describe, sample)
        }
        syn::Data::Union(_) => {
            return Err(Error::new_spanned(
                name,
                "#[derive(ClTrace)] does not support unions; trace the value as opaque or wrap it in a struct",
            ));
        }
    };

    // SV packed layout (P0): the same derive that flattens a payload
    // for tracing also derives its `SvLayout`, so synth payload
    // structs/enums have layout facts without a second derive.
    // `None` when any field layout is unknown (usize/float field,
    // foreign type) — the subset checks reject those in synth
    // storage; unmarked payloads are unaffected.
    let mut sv_generics = input.generics.clone();
    for param in &mut sv_generics.params {
        if let syn::GenericParam::Type(t) = param {
            let already = t.bounds.iter().any(|b| {
                matches!(b, syn::TypeParamBound::Trait(tr)
                    if tr.path.segments.last().is_some_and(|s| s.ident == "SvLayout"))
            });
            if !already {
                t.bounds.push(syn::parse_quote!(::ratchet::SvLayout));
            }
        }
    }
    let (sv_impl_generics, sv_ty_generics, sv_where_clause) =
        sv_generics.split_for_impl();
    let name_str = name.to_string();
    // Compact form (array helpers + probe macro in
    // ratchet::sv): the vec!/.to_string()/block-per-field
    // form cost ~2 s of the Nova cl_types stub crate build
    // (211 impls, 1,285 fields). Values identical.
    let sv_layout_body: TokenStream2 = match &input.data {
        syn::Data::Struct(data) => {
            let fields = fields_of(&data.fields);
            let parts: Vec<TokenStream2> = fields
                .iter()
                .map(|(seg, ty, _, _)| {
                    quote!((#seg, ::ratchet::__cl_layout_probe!(#ty)?))
                })
                .collect();
            quote!(::ratchet::sv::struct_layout(#name_str, [#(#parts),*]))
        }
        syn::Data::Enum(data) => {
            let parts: Vec<TokenStream2> = data
                .variants
                .iter()
                .map(|v| {
                    let vname = v.ident.to_string();
                    let fields = fields_of(&v.fields);
                    if fields.is_empty() {
                        quote!((#vname, ::std::option::Option::None))
                    } else if fields.len() == 1 {
                        let ty = &fields[0].1;
                        quote!((#vname, ::std::option::Option::Some(
                            ::ratchet::__cl_layout_probe!(#ty)?
                        )))
                    } else {
                        let tys: Vec<&Type> =
                            fields.iter().map(|f| &f.1).collect();
                        let elems: Vec<TokenStream2> = tys
                            .iter()
                            .map(|ty| quote!(::ratchet::__cl_layout_probe!(#ty)?))
                            .collect();
                        quote!((#vname, ::std::option::Option::Some(
                            ::ratchet::sv::tuple_layout([#(#elems),*])
                        )))
                    }
                })
                .collect();
            quote!(::ratchet::sv::enum_layout(#name_str, [#(#parts),*]))
        }
        syn::Data::Union(_) => quote!(::std::option::Option::None),
    };

    Ok(quote!(
        impl #sv_impl_generics ::ratchet::SvLayout for #name #sv_ty_generics #sv_where_clause {
            #[inline]
            fn sv_layout() -> ::std::option::Option<::ratchet::TypeLayout> {
                #sv_layout_body
            }
        }
        impl #impl_generics ::ratchet::TraceValue for #name #ty_generics #where_clause {
            #[inline]
            fn trace_describe(
                path: &mut ::std::vec::Vec<::std::string::String>,
                out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>,
            ) {
                #describe_body
            }
            fn trace_sample(&self, out: &mut ::std::vec::Vec<::ratchet::TraceLeaf>) {
                #sample_body
            }
        }
        impl #impl_generics ::ratchet::TraceDescribeDispatch
            for &#name #ty_generics #where_clause
        {
            fn trace_describe_dispatch(
                self,
                path: &mut ::std::vec::Vec<::std::string::String>,
                out: &mut ::std::vec::Vec<::ratchet::TraceSignalDef>,
            ) {
                <#name #ty_generics as ::ratchet::TraceValue>::trace_describe(path, out);
            }
        }
        impl #impl_generics ::ratchet::TraceSampleDispatch
            for &#name #ty_generics #where_clause
        {
            fn trace_sample_dispatch(
                self,
                out: &mut ::std::vec::Vec<::ratchet::TraceLeaf>,
            ) {
                <#name #ty_generics as ::ratchet::TraceValue>::trace_sample(self, out);
            }
        }
    ))
}

// ============================ item entry points ============================
// Token-stream-in / token-stream-out wrappers used by the proc-macro
// shell (`ratchet-macros`). A future compiler driver would call the
// `expand_*` functions above on already-parsed items instead.

/// Expand a `#[cl_component]` struct item. `attr` carries the
/// optional `synth` / `blackbox` marker (D1/D8).
/// Parse `synth|blackbox|implements = Type, ...` (§3 API/impl).
fn parse_component_attr(
    attr: TokenStream2,
) -> syn::Result<(Option<&'static str>, Vec<Type>)> {
    let mut synth = None;
    let mut implements = Vec::new();
    if attr.is_empty() {
        return Ok((synth, implements));
    }
    syn::parse::Parser::parse2(
        |input: ParseStream| {
            while !input.is_empty() {
                let ident: Ident = input.parse()?;
                match ident.to_string().as_str() {
                    "synth" | "blackbox" => {
                        if synth.is_some() {
                            return Err(Error::new_spanned(
                                &ident,
                                "#[cl_component] takes at most one of `synth` / `blackbox`",
                            ));
                        }
                        synth = Some(if ident == "synth" { "synth" } else { "blackbox" });
                    }
                    "implements" => {
                        input.parse::<Token![=]>()?;
                        implements.push(input.parse::<Type>()?);
                    }
                    other => {
                        return Err(Error::new_spanned(
                            &ident,
                            format!(
                                "unknown #[cl_component] argument `{other}` (expected `synth`, `blackbox`, or `implements = Ifc<T>`, D1/D8, §3)"
                            ),
                        ));
                    }
                }
                if input.peek(Token![,]) {
                    input.parse::<Token![,]>()?;
                }
            }
            Ok(())
        },
        attr,
    )?;
    Ok((synth, implements))
}

pub fn expand_component_item(
    attr: TokenStream2,
    item: TokenStream2,
) -> syn::Result<TokenStream2> {
    let mut comp: CompStruct = syn::parse2(item)?;
    let (synth, implements) = parse_component_attr(attr)?;
    match synth {
        Some("synth") => comp.synth = SynthKind::Synth,
        Some(_) => comp.synth = SynthKind::Blackbox,
        None => {}
    }
    comp.implements = implements;
    expand_component(&comp)
}

/// Expand a `#[cl_impl]` impl-block item, optionally with
/// `implements = Ifc<T>` (§3 API/impl).
pub fn expand_impl_item(attr: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let item_impl: ItemImpl = syn::parse2(item)?;
    let (synth, implements) = parse_component_attr(attr)?;
    if synth.is_some() {
        return Err(Error::new(
            proc_macro2::Span::call_site(),
            "#[cl_impl] takes only `implements = Ifc<T>` (§3 API/impl); synth/blackbox belong on #[cl_component]",
        ));
    }
    expand_impl_with(&item_impl, &implements)
}

/// Expand a `#[derive(ClTrace)]` struct/enum item.
pub fn expand_trace_derive_item(item: TokenStream2) -> syn::Result<TokenStream2> {
    let input: syn::DeriveInput = syn::parse2(item)?;
    expand_trace_derive(&input)
}

/// Expand a `#[cl_pure]` module or impl-block item.
pub fn expand_pure_item(item: TokenStream2) -> syn::Result<TokenStream2> {
    if let Ok(module) = syn::parse2::<syn::ItemMod>(item.clone()) {
        expand_pure(&module)
    } else if let Ok(imp) = syn::parse2::<ItemImpl>(item) {
        expand_pure_impl(&imp, &PureCtx::default())
    } else {
        Err(Error::new(
            proc_macro2::Span::call_site(),
            "#[cl_pure] applies to an inline module or an impl block, so every \
             function is macro-visible (§2)",
        ))
    }
}

/// Expand a stateful probe update
/// `probe!(self.<field> = <expr>)` (also `+=`/`-=`/`*=`): the
/// only design-code write to a `#[probe(state, ..)]`
/// `ProbeState<T>` field. Expands to a layer-gated hidden
/// update call — a disabled layer skips the update without
/// evaluating the RHS — and rewrites a bare `self.<field>`
/// spelling inside the RHS to the accumulator's current value
/// (`probe!(self.peak = self.peak.max(v))`), the one
/// design-code read of a stateful probe. The derive expander
/// validates the form inside `#[cl_impl]` (target class, pure
/// RHS, no schedule touches); SV/formal emission strip the
/// statement from source text.
pub fn expand_probe_macro(input: TokenStream2) -> syn::Result<TokenStream2> {
    let expr: Expr = syn::parse2(input)?;
    let (lhs, rhs, method) = match &expr {
        Expr::Assign(a) => (&a.left, &a.right, "__cl_probe_set"),
        Expr::Binary(b) => {
            let method = match b.op {
                syn::BinOp::AddAssign(_) => "__cl_probe_add",
                syn::BinOp::SubAssign(_) => "__cl_probe_sub",
                syn::BinOp::MulAssign(_) => "__cl_probe_mul",
                _ => {
                    return Err(Error::new_spanned(
                        &expr,
                        "probe! form is probe!(self.<probe-state-field> = <expr>) \
                         (also +=/-=/*=): a single whole-field assignment \
                         (stateful probe, spec §1)",
                    ))
                }
            };
            (&b.left, &b.right, method)
        }
        _ => {
            return Err(Error::new_spanned(
                &expr,
                "probe! form is probe!(self.<probe-state-field> = <expr>) \
                 (also +=/-=/*=): a single whole-field assignment \
                 (stateful probe, spec §1)",
            ))
        }
    };
    let field = match &**lhs {
        Expr::Field(f) => match (&*f.base, &f.member) {
            (Expr::Path(p), syn::Member::Named(id)) if p.path.is_ident("self") => {
                id.clone()
            }
            _ => {
                return Err(Error::new_spanned(
                    lhs,
                    "probe! target must be a whole stateful probe field \
                     self.<field> (element/field-of-field probe updates are \
                     outside the stateful probe surface; named refusal)",
                ))
            }
        },
        _ => {
            return Err(Error::new_spanned(
                lhs,
                "probe! target must be a whole stateful probe field \
                 self.<field> (named refusal)",
            ))
        }
    };
    // Rewrite `self.<field>` in the RHS to the current value.
    fn rewrite_current(ts: TokenStream2, field: &str) -> TokenStream2 {
        let toks: Vec<proc_macro2::TokenTree> = ts.into_iter().collect();
        let mut out = TokenStream2::new();
        let mut i = 0;
        while i < toks.len() {
            let is_self_field = i + 2 < toks.len()
                && matches!(&toks[i], proc_macro2::TokenTree::Ident(id) if id == "self")
                && matches!(&toks[i + 1], proc_macro2::TokenTree::Punct(p) if p.as_char() == '.')
                && matches!(&toks[i + 2], proc_macro2::TokenTree::Ident(id) if id.to_string().trim_start_matches("r#") == field);
            if is_self_field {
                out.extend(toks[i..=i + 2].iter().cloned());
                out.extend(quote!(.__cl_probe_current()));
                i += 3;
                continue;
            }
            match &toks[i] {
                proc_macro2::TokenTree::Group(g) => {
                    out.extend([proc_macro2::TokenTree::Group(
                        proc_macro2::Group::new(
                            g.delimiter(),
                            rewrite_current(g.stream(), field),
                        ),
                    )]);
                }
                t => out.extend([t.clone()]),
            }
            i += 1;
        }
        out
    }
    let rhs = rewrite_current(rhs.to_token_stream(), &field.to_string());
    let method = format_ident!("{}", method);
    Ok(quote!({
        if self.#field.__cl_probe_layer_on() {
            self.#field.#method(#rhs)
        }
    }))
}

// ============================ formal attributes ============================
// `#[invariant(prop)]`, `#[assert_prop(name, prop)]`,
// `#[assume_prop(name, prop)]`, `#[cover_prop(name, prop)]` on a
// component struct (above `#[cl_component]`, so this expander sees
// the raw struct). The expander census-validates property leaves
// at macro time: every leaf root must be a component field or an
// event declared in an `events(a, b)` clause between the name and
// the property. An unvalidatable leaf is a hard compile error,
// never silently dropped. The item is emitted unchanged; the
// formal crate reads the attributes from source text (the D10
// route ratchet-sv uses) and re-validates against the encoded
// leaf census at bind time.

const FORMAL_COMBINATORS: &[&str] = &[
    "forall",
    "exists",
    "next",
    "delay",
    "delay_range",
    "eventually",
    "until",
    "overlap",
    "nonoverlap",
    "disable_if",
    "always",
    "events",
];

pub fn expand_formal_attr_item(
    kind: &str,
    attr: TokenStream2,
    item: TokenStream2,
) -> syn::Result<TokenStream2> {
    // Census: field names of the struct item.
    let input: syn::DeriveInput = syn::parse2(item.clone())?;
    let mut census: Vec<String> = Vec::new();
    if let syn::Data::Struct(s) = &input.data {
        if let syn::Fields::Named(named) = &s.fields {
            for f in &named.named {
                if let Some(id) = &f.ident {
                    census.push(id.to_string());
                }
            }
        }
    }
    if census.is_empty() {
        return Err(Error::new(
            proc_macro2::Span::call_site(),
            format!("#[{kind}] applies to a component struct with named fields"),
        ));
    }
    // Collect leaf idents from the attribute tokens: idents that
    // are not combinators, not the property name (first ident of
    // a named property), and not field-access tails (`x.valid`:
    // `valid` follows a dot). `events(a, b)` declares event
    // leaves, which join the census.
    let toks: Vec<proc_macro2::TokenTree> = attr.clone().into_iter().collect();
    let mut flat: Vec<proc_macro2::TokenTree> = Vec::new();
    fn flatten(toks: &[proc_macro2::TokenTree], out: &mut Vec<proc_macro2::TokenTree>) {
        for t in toks {
            match t {
                proc_macro2::TokenTree::Group(g) => {
                    out.push(proc_macro2::TokenTree::Ident(syn::Ident::new(
                        "__formal_lparen",
                        proc_macro2::Span::call_site(),
                    )));
                    flatten(&g.stream().into_iter().collect::<Vec<_>>(), out);
                    out.push(proc_macro2::TokenTree::Ident(syn::Ident::new(
                        "__formal_rparen",
                        proc_macro2::Span::call_site(),
                    )));
                }
                other => out.push(other.clone()),
            }
        }
    }
    flatten(&toks, &mut flat);
    let mut declared_events: Vec<String> = Vec::new();
    let mut i = 0;
    while i < flat.len() {
        if let proc_macro2::TokenTree::Ident(id) = &flat[i] {
            if id.to_string() == "events" {
                // collect idents until matching close paren
                let mut depth = 0i32;
                let mut j = i + 1;
                while j < flat.len() {
                    match &flat[j] {
                        proc_macro2::TokenTree::Ident(p)
                            if p.to_string() == "__formal_lparen" =>
                        {
                            depth += 1
                        }
                        proc_macro2::TokenTree::Ident(p)
                            if p.to_string() == "__formal_rparen" =>
                        {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        proc_macro2::TokenTree::Ident(e) if depth >= 1 => {
                            declared_events.push(e.to_string())
                        }
                        _ => {}
                    }
                    j += 1;
                }
                i = j;
            }
        }
        i += 1;
    }
    let named = kind != "invariant";
    let mut seen_first_ident = false;
    let mut prev_was_dot = false;
    // Tier 2 bounded quantification: the ident after
    // `forall(` / `exists(` is a bound variable; it joins
    // the census for the rest of the attribute (the formal
    // crate refuses shadowing/dynamic ranges by name).
    let mut bound_vars: Vec<String> = Vec::new();
    let mut expect_bound_var = false;
    for (idx, t) in flat.iter().enumerate() {
        match t {
            proc_macro2::TokenTree::Ident(id) => {
                let name = id.to_string();
                if named && !seen_first_ident {
                    seen_first_ident = true;
                    prev_was_dot = false;
                    continue;
                }
                seen_first_ident = true;
                // Tier 1 spec call: ident followed by '(' is a
                // #[spec] reference; the formal crate verifies
                // the spec exists and expands it. Argument
                // leaves are still census-checked below.
                let is_spec_call = matches!(
                    flat.get(idx + 1),
                    Some(proc_macro2::TokenTree::Ident(m))
                        if m.to_string() == "__formal_lparen"
                ) && !FORMAL_COMBINATORS.contains(&name.as_str());
                if expect_bound_var {
                    bound_vars.push(name.clone());
                    expect_bound_var = false;
                    prev_was_dot = false;
                    continue;
                }
                if name == "forall" || name == "exists" {
                    expect_bound_var = true;
                }
                if prev_was_dot
                    || is_spec_call
                    || name.starts_with("__formal_")
                    || FORMAL_COMBINATORS.contains(&name.as_str())
                    || bound_vars.contains(&name)
                    || name == "self"
                    || name == "true"
                    || name == "false"
                {
                    prev_was_dot = false;
                    continue;
                }
                if !census.contains(&name) && !declared_events.contains(&name) {
                    return Err(Error::new_spanned(
                        id,
                        format!(
                            "#[{kind}] leaf `{name}` is not a component field or declared event (census: {}; declare interface events with events(...))",
                            census.join(", ")
                        ),
                    ));
                }
                prev_was_dot = false;
            }
            proc_macro2::TokenTree::Punct(p) => {
                prev_was_dot = p.as_char() == '.';
            }
            _ => {
                prev_was_dot = false;
            }
        }
    }
    Ok(item)
}

// ============================ sva! DSL ============================
// SVA-style macro DSL (primary assertion surface; combinators in
// ratchet-formal::prop are the programmatic API underneath, both
// lower to the identical Prop AST). Canonical clock spelling is
// `@(posedge clk)` — near-verbatim SVA is the point of the
// surface; it is checked against the component's single tick and
// anything else is a hard error. Leaf census is declared with a
// `census(a, b, ...);` statement and validated at macro time:
// unknown leaf = compile error naming the leaf. SVA breadth
// (2026-12-25): cycle-bounded goto `p[->n within bound]`,
// non-consecutive `p[=n within bound]` (IEEE `[->m:n]`
// occurrence range since 2026-12-27), `a intersect b`,
// `e throughout seq`,
// `a within b`, `first_match(seq)`. Unbounded goto
// `p[->n]` / `p[->n:$]` (2026-12-26) is liveness
// (Prop::GotoUnbounded). Repetition completion
// (2026-12-27): consecutive repetition range
// `p[*m:n]` / `p[*0]` / `p[*m:$]` / `p[*]` / `p[+]`,
// unbounded delay concatenation `a ##[*] b` /
// `a ##[+] b` / `a ##[m:$] b`, unbounded
// non-consecutive `p[=n]` / `p[=n:$]`, and sequence
// `a and b` / `a or b` (match-end semantics; property
// `and`/`or` over property operands refuses by name).
// Concatenation chains build left-associative
// Prop::Concat, so `a ##1 b ##1 c` ends c two cycles
// after a. Named-refusal catalogue
// (2026-12-27 SVA syntax audit): every IEEE 1800
// construct outside the fragment refuses naming the
// construct and the supported alternative (keyword
// table + construct/trailing checks in SvaParser;
// tests/sva_refusals.rs is the differential table).
// Not IEEE syntax-equivalent: near-verbatim for the
// single-clock concurrent fragment only.

/// One sequence/property formal port (IEEE 1800
/// 16.12/16.13): `sequence s`, `property p`, typed data
/// `int x`, or untyped `x`, each with an optional
/// default actual. Expansion is token substitution of
/// the actual (parenthesized unless a leaf path), then
/// the ordinary property parse -- so every route
/// (evaluator/SMT/monitor/native) sees the identical
/// AST an inline spelling would build.
#[derive(Clone)]
struct SvaFormal {
    name: String,
    kind: &'static str,
    default: Option<Vec<proc_macro2::TokenTree>>,
}

/// A named sequence/property declaration with ports and
/// local variables. Locals are `(name, init)`; a match
/// item `(seq, x = expr)` captures at the match end
/// and a use lowers to `__ratchet_past(expr, delta)`
/// (PropExpr::Past) by symbolic-offset delta
/// cancellation or bounded variable-length alternative
/// expansion (see transform_locals).
#[derive(Clone)]
struct SvaDecl {
    property: bool,
    formals: Vec<SvaFormal>,
    locals: Vec<(String, Option<Vec<proc_macro2::TokenTree>>)>,
    body: Vec<proc_macro2::TokenTree>,
}

/// A checker declaration template (IEEE 1800 17):
/// formals + body tokens + the declaration-time scope
/// (census / sequences / specs / lets / parameters /
/// clocking blocks / earlier checkers). A declaration
/// that is never instantiated in the block emits its
/// statements wrapped in `Prop::InChecker` (native
/// checker packaging, the pre-instantiation surface);
/// an instantiation expands the body by formal
/// substitution in the declaration scope (actuals
/// resolve in the instance scope), identical to the
/// inline spelling, and the declaration packaging is
/// suppressed -- declaration alone is inert in IEEE,
/// the instance is what executes, so emitting both
/// would double every statement natively.
#[derive(Clone)]
struct SvaChecker {
    formals: Vec<SvaFormal>,
    body: Vec<proc_macro2::TokenTree>,
    census: Vec<String>,
    sequences: std::collections::HashMap<String, SvaDecl>,
    specs: std::collections::HashMap<String, (Vec<String>, Vec<proc_macro2::TokenTree>)>,
    lets: std::collections::HashMap<String, SvaDecl>,
    params: std::collections::HashMap<String, i128>,
    clockings: std::collections::HashMap<String, (String, String)>,
    checkers: std::collections::HashMap<String, SvaChecker>,
}

/// Scope threaded into a nested sva! expansion
/// (checker body / checker instance body).
#[derive(Clone, Default)]
struct SvaContext {
    census: Vec<String>,
    sequences: std::collections::HashMap<String, SvaDecl>,
    specs: std::collections::HashMap<String, (Vec<String>, Vec<proc_macro2::TokenTree>)>,
    lets: std::collections::HashMap<String, SvaDecl>,
    params: std::collections::HashMap<String, i128>,
    clockings: std::collections::HashMap<String, (String, String)>,
    checkers: std::collections::HashMap<String, SvaChecker>,
    checker_stack: Vec<String>,
    default_clocking: Option<(String, String)>,
    default_disable: Option<Vec<proc_macro2::TokenTree>>,
}

struct SvaExpandOut {
    props: Vec<TokenStream2>,
    /// Checkers instantiated anywhere in this expansion
    /// (declaration packaging for these is suppressed
    /// by the scope that declared them).
    instantiated: std::collections::HashSet<String>,
}

struct SvaParser {
    toks: Vec<proc_macro2::TokenTree>,
    pos: usize,
    census: Vec<String>,
    sequences: std::collections::HashMap<String, SvaDecl>,
    /// Tier 1 spec declarations inside sva! :
    /// name -> (params, body tokens). The macro cannot see
    /// #[spec] functions elsewhere in the crate, so sva!
    /// specs are declared in-block with the same expansion
    /// semantics (substitution, cycle/depth refusal).
    specs: std::collections::HashMap<String, (Vec<String>, Vec<proc_macro2::TokenTree>)>,
    /// In-block IEEE `let` declarations (2026-12-27):
    /// name -> declaration (formals + expression body,
    /// no locals). Expansion is formal substitution +
    /// ordinary parse, identical to the inline spelling
    /// in boolean/sequence/property and arithmetic
    /// position alike.
    lets: std::collections::HashMap<String, SvaDecl>,
    spec_stack: Vec<String>,
    /// In-block `parameter`/`localparam` constant
    /// declarations (2026-12-27 const-expr bounds):
    /// name -> macro-time evaluated value. Bounds may
    /// spell constant expressions over literals and
    /// these parameters; an undeclared identifier in a
    /// bound refuses by name (the macro cannot see Rust
    /// const items / const generics in scope).
    params: std::collections::HashMap<String, i128>,
    /// In-block clocking blocks (2026-12-27
    /// multi-clock authoring): name -> (edge, signal).
    /// `@cb` / `@(cb)` resolves to that clocking event;
    /// a non-`@(posedge clk)` event is authoring /
    /// native-SVA only (Prop::Clocked).
    clockings: std::collections::HashMap<String, (String, String)>,
}

impl SvaParser {
    fn peek(&self) -> Option<&proc_macro2::TokenTree> {
        self.toks.get(self.pos)
    }
    fn next(&mut self) -> Option<proc_macro2::TokenTree> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }
    fn peek_ident(&self, s: &str) -> bool {
        matches!(self.peek(), Some(proc_macro2::TokenTree::Ident(id)) if id.to_string() == s)
    }
    fn eat_ident(&mut self, s: &str) -> bool {
        if self.peek_ident(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_ident(&mut self, s: &str) -> syn::Result<()> {
        if self.eat_ident(s) {
            Ok(())
        } else if let Some(e) = self.construct_refusal() {
            Err(e)
        } else {
            Err(self.err(format!(
                "sva!: expected `{s}` in sva! DSL, got {:?} (named refusal)",
                self.peek().map(|t| t.to_string())
            )))
        }
    }
    fn peek_punct(&self, c: char) -> bool {
        matches!(self.peek(), Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == c)
    }
    fn eat_punct(&mut self, c: char) -> bool {
        if self.peek_punct(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_punct(&mut self, c: char) -> syn::Result<()> {
        if self.eat_punct(c) {
            Ok(())
        } else if let Some(e) = self.construct_refusal() {
            Err(e)
        } else {
            Err(self.err(format!(
                "sva!: expected `{c}` in sva! DSL, got {:?} (named refusal)",
                self.peek().map(|t| t.to_string())
            )))
        }
    }
    fn err(&self, msg: String) -> Error {
        let span = self
            .peek()
            .map(|t| t.span())
            .unwrap_or_else(proc_macro2::Span::call_site);
        Error::new(span, msg)
    }
    fn refused(&self, construct: &str) -> Error {
        self.err(format!(
            "sva!: `{construct}` is outside the supported fragment (refused, never dropped)"
        ))
    }
    /// Named-refusal catalogue (2026-12-27 SVA syntax
    /// audit): every IEEE 1800 construct outside the
    /// fragment refuses naming the construct and the
    /// supported alternative, never a generic parse error
    /// and never silently dropped. A census / sequence /
    /// spec name shadows the keyword table (a leaf may be
    /// named `eventually`).
    fn bound_name(&self, name: &str) -> bool {
        self.census.iter().any(|c| c == name)
            || self.sequences.contains_key(name)
            || self.specs.contains_key(name)
            || self.lets.contains_key(name)
            || self.params.contains_key(name)
    }
    fn keyword_refusal(&self, name: &str) -> Option<Error> {
        if self.bound_name(name) {
            return None;
        }
        let construct = match name {
            "disable" => "nested disable iff (only at the property_spec start, after @(posedge clk))".to_string(),
            "inside" => "inside {..} without a left operand (spell e inside {..})".to_string(),
            "local" | "untyped" | "var" => {
                "sequence/property local variable declaration here (declare locals at the sequence/property head)".to_string()
            }
            "int" | "bit" | "logic" | "reg" | "wire" | "event" | "integer"
            | "time" | "genvar" => {
                "typed sequence/property local variable declaration here (declare locals at the sequence/property head)".to_string()
            }
            "input" | "output" | "inout" | "ref" => {
                "directional sequence/property port (input/output/inout/ref ports are outside; formals are sequence/property/typed/untyped)".to_string()
            }
            "sequence" => "sequence formal/declaration inside a property (declare sequences at sva! block level; sequence formals belong in a declaration header)".to_string(),
            "property" => "property declaration/formal inside a property (declare properties at sva! block level; property formals belong in a declaration header)".to_string(),
            "restrict" => "restrict property directive here (statement level only)".to_string(),
            "expect" => "expect statement here (statement level only)".to_string(),
            "let" => "let declaration here (declare lets at sva! block level)".to_string(),
            "clocking" => "clocking declaration here (statement level only)".to_string(),
            "function" => "function declaration inside a property (declare pure helper functions at sva! block level)".to_string(),
            "endfunction" => "endfunction terminator here (unmatched or missing function declaration)".to_string(),
            "return" => "return statement outside a function declaration".to_string(),
            "task" => "task declaration (pure helper functions only; tasks may consume time)".to_string(),
            "checker" => "checker declaration here (declare checkers at sva! block level)".to_string(),
            "default" => "default clocking / default disable iff declaration here (statement level only)".to_string(),
            "bind" => "bind directive in sva! (bind is native-emission output only)".to_string(),
            "else" => "else outside a property if / action block (property if spells if (c) p else q; action else follows the statement body)".to_string(),
            "endproperty" | "endsequence" | "endchecker" | "endclocking"
            | "endcase" => {
                format!("{name} declaration terminator here (unmatched or missing `;`)")
            }
            _ => return None,
        };
        Some(self.refused(&construct))
    }
    fn peek_keyword_refusal(&self) -> Option<Error> {
        match self.peek() {
            Some(proc_macro2::TokenTree::Ident(id)) => {
                self.keyword_refusal(&id.to_string())
            }
            _ => None,
        }
    }
    fn punct_at(&self, i: usize) -> Option<char> {
        match self.toks.get(self.pos + i) {
            Some(proc_macro2::TokenTree::Punct(p)) => Some(p.as_char()),
            _ => None,
        }
    }
    /// The construct the peeked token starts, if it is one
    /// that can never legitimately follow / precede an
    /// operand in the fragment. None = no refusal here.
    fn construct_refusal(&self) -> Option<Error> {
        if let Some(e) = self.peek_keyword_refusal() {
            return Some(e);
        }
        let construct = match (self.punct_at(0), self.punct_at(1)) {
            (Some('?'), _) => "ternary ?: here (expression position only; a sequence/property operand spells if (c) p else q)",
            (Some(','), _) => {
                "sequence match item (seq, x = expr) outside a sequence/property with a declared local variable x"
            }
            (Some('@'), _) => {
                "clocking event here (spell a nested clock as a sequence prefix @(posedge sig) seq, e.g. req ##1 @(posedge clk2) grant)"
            }
            (Some('#'), Some('-')) | (Some('#'), Some('=')) => return None,
            (Some('&'), Some('&')) | (Some('|'), Some('|')) => return None,
            (Some('&'), _) => "bitwise & here (expression position only; sequence/property conjunction spells and / &&)",
            (Some('|'), Some('-')) | (Some('|'), Some('=')) => return None,
            (Some('|'), _) => "bitwise | here (expression position only; sequence/property disjunction spells or / ||)",
            (Some('^'), _) => "bitwise ^ here (expression position only)",
            (Some('~'), _) => "bitwise ~ here (expression position only; boolean not spells ! / not)",
            (Some('<'), Some('<')) => "shift << here (expression position only)",
            (Some('>'), Some('>')) => "shift >> here (expression position only)",
            (Some('='), Some('=')) => {
                "case/wildcard equality === / ==? (4-state; use ==)"
            }
            (Some('!'), Some('=')) => {
                "case/wildcard inequality !== / !=? (4-state; use !=)"
            }
            (Some('\''), _) => {
                "sized/unsized based literal or cast here (expression position only; casts spell (x as u8))"
            }
            (Some('.'), _) => {
                let method = match self.toks.get(self.pos + 1) {
                    Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                    _ => String::new(),
                };
                return Some(self.refused(&format!(
                    ".{method} sequence method here (only .triggered, on a named/parenthesized sequence)"
                )));
            }
            _ => {
                // Brace group: concatenation / replication /
                // streaming / set literal.
                if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
                    if g.delimiter() == proc_macro2::Delimiter::Brace)
                {
                    return Some(self.refused(
                        "concatenation/inside {..} here (expression position only)",
                    ));
                }
                return None;
            }
        };
        Some(self.refused(construct))
    }
    /// Refusal for tokens trailing a complete operand in
    /// `context`: names the construct they start.
    fn trailing_refusal(&self, context: &str) -> Error {
        if let Some(e) = self.construct_refusal() {
            return e;
        }
        self.err(format!(
            "sva!: trailing tokens in {context}: {:?} (named refusal)",
            self.peek().map(|t| t.to_string())
        ))
    }
    /// Comparison-position refusal: case / wildcard
    /// equality where a comparison was expected
    /// (`count === 1`, `count ==? 1`).
    fn cmp_refusal(&self) -> Option<Error> {
        let construct = match (self.punct_at(0), self.punct_at(1), self.punct_at(2)) {
            (Some('='), Some('='), Some('=')) => {
                "case equality === operator (4-state; use ==)"
            }
            (Some('!'), Some('='), Some('=')) => {
                "case inequality !== operator (4-state; use !=)"
            }
            (Some('='), Some('='), Some('?')) => {
                "wildcard equality ==? operator (4-state; use ==)"
            }
            (Some('!'), Some('='), Some('?')) => {
                "wildcard inequality !=? operator (4-state; use !=)"
            }
            _ => return None,
        };
        Some(self.refused(construct))
    }
    /// Infix-position check at the end of prop(): a
    /// construct that can never follow a complete property
    /// refuses by name instead of surfacing as generic
    /// trailing tokens at the statement level.
    fn check_infix_refusal(&self) -> syn::Result<()> {
        // else/endcase are consumed by the enclosing
        // property if/case parser, not refused here;
        // stray ones refuse at statement trailing check.
        if self.peek_ident("else") || self.peek_ident("endcase") {
            return Ok(());
        }
        match self.construct_refusal() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
    /// Take a parenthesized group, returning a sub-parser over it.
    fn group(&mut self) -> syn::Result<SvaParser> {
        if !matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
            if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
        {
            if let Some(e) = self.construct_refusal() {
                return Err(e);
            }
            return Err(self.err(format!(
                "sva!: expected parenthesized group in sva! DSL, got {:?} (named refusal)",
                self.peek().map(|t| t.to_string())
            )));
        }
        match self.next() {
            Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Parenthesis =>
            {
                Ok(SvaParser {
                    toks: g.stream().into_iter().collect(),
                    pos: 0,
                    census: self.census.clone(),
                    sequences: self.sequences.clone(),
                    specs: self.specs.clone(),
                    lets: self.lets.clone(),
                    spec_stack: self.spec_stack.clone(),
                    params: self.params.clone(),
                    clockings: self.clockings.clone(),
                })
            }
            _ => unreachable!(),
        }
    }
    /// Clocking event group contents: `posedge sig` /
    /// `negedge sig` / `edge sig` / bare `sig` (edge),
    /// or a declared clocking block name. Returns
    /// (edge, signal); anything else refuses by name
    /// (event expressions / sequence event control are
    /// outside the authoring fragment).
    fn clock_event(
        &self,
        toks: &[proc_macro2::TokenTree],
    ) -> syn::Result<(String, String)> {
        let idents: Vec<String> = toks
            .iter()
            .map(|t| match t {
                proc_macro2::TokenTree::Ident(id) => Some(id.to_string()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
        match idents.as_slice() {
            [edge, sig]
                if matches!(edge.as_str(), "posedge" | "negedge" | "edge") =>
            {
                Ok((edge.clone(), sig.clone()))
            }
            [sig] => {
                if let Some(ev) = self.clockings.get(sig) {
                    Ok(ev.clone())
                } else if self.sequences.contains_key(sig) {
                    Err(self.refused(&format!(
                        "sequence as event control @({sig}) (event control; spell a clocking event @(posedge sig) or a declared clocking block)"
                    )))
                } else {
                    // Bare signal: IEEE edge event.
                    Ok(("edge".to_string(), sig.clone()))
                }
            }
            _ => Err(self.refused(
                "clocking event expression (spell @(posedge sig) / @(negedge sig) / @(edge sig) or a declared clocking block @cb)",
            )),
        }
    }
    /// Wrap a body in Prop::Clocked unless the event is
    /// the single tick `@(posedge clk)` (identity).
    fn clocked_ts(
        event: &(String, String),
        body: TokenStream2,
    ) -> TokenStream2 {
        let (edge, sig) = event;
        if edge == "posedge" && sig == "clk" {
            return body;
        }
        let edge_ident = syn::Ident::new(
            match edge.as_str() {
                "posedge" => "Posedge",
                "negedge" => "Negedge",
                _ => "Edge",
            },
            proc_macro2::Span::call_site(),
        );
        quote!(::ratchet_formal::prop::Prop::Clocked(
            ::ratchet_formal::prop::ClockEvent::new(
                ::ratchet_formal::prop::ClockEdge::#edge_ident,
                #sig
            ),
            Box::new(#body)
        ))
    }
    /// Constant-expression bound (2026-12-27): IEEE
    /// 1800 constant expressions in delay / repetition /
    /// ranged / nexttime / quantifier / family-index
    /// bounds, evaluated at macro time. Grammar:
    /// ternary, ||, &&, |, ^, &, equality, relational,
    /// shift, additive, multiplicative, **, unary
    /// - + ~ !, parentheses, decimal/hex/binary/octal
    /// and based literals, in-block parameter/localparam
    /// names, and $clog2. Division/modulo by zero,
    /// overflow, negative shift, x/z digits, and an
    /// undeclared identifier refuse by name — the macro
    /// cannot see Rust const items or const generics, so
    /// a parameter bound must be declared in-block
    /// (`parameter int LAT = 2;`) or arrive by sequence/
    /// property formal substitution. `bound=false`
    /// (comparison right-hand sides) stops at &&/||,
    /// comparisons, and ternary so boolean precedence
    /// outside the literal is unchanged.
    fn int_lit(&mut self) -> syn::Result<i128> {
        self.const_expr(false)
    }
    fn bound_expr(&mut self) -> syn::Result<i128> {
        self.const_expr(true)
    }
    #[allow(non_local_definitions)]
    fn const_expr(&mut self, bound: bool) -> syn::Result<i128> {
        #[derive(Debug)]
        enum Ce {
            Val(i128),
            Un(char, Box<Ce>),
            Bin(&'static str, Box<Ce>, Box<Ce>),
            Tern(Box<Ce>, Box<Ce>, Box<Ce>),
            Clog2(Box<Ce>),
        }
        fn prec(op: &str) -> u8 {
            match op {
                "||" => 1,
                "&&" => 2,
                "|" => 3,
                "^" => 4,
                "&" => 5,
                "==" | "!=" => 6,
                "<" | "<=" | ">" | ">=" => 7,
                "<<" | ">>" => 8,
                "+" | "-" => 9,
                "*" | "/" | "%" => 10,
                "**" => 11,
                _ => 0,
            }
        }
        impl SvaParser {
            fn ce_op(&self, bound: bool) -> Option<(&'static str, usize)> {
                let c = self.punct_at(0)?;
                let d = self.punct_at(1);
                let two = |a: char, b: char| c == a && d == Some(b);
                // |-> / |=> implication never starts a
                // bitwise-or in a bound.
                if c == '|' && matches!(d, Some('-') | Some('=')) {
                    return None;
                }
                let op: &'static str = if two('|', '|') {
                    if !bound { return None; }
                    "||"
                } else if two('&', '&') {
                    if !bound { return None; }
                    "&&"
                } else if two('=', '=') {
                    if !bound { return None; }
                    "=="
                } else if two('!', '=') {
                    if !bound { return None; }
                    "!="
                } else if two('<', '=') {
                    if !bound { return None; }
                    "<="
                } else if two('>', '=') {
                    if !bound { return None; }
                    ">="
                } else if two('<', '<') {
                    "<<"
                } else if two('>', '>') {
                    ">>"
                } else if two('*', '*') {
                    "**"
                } else {
                    match c {
                        '|' => "|",
                        '^' => "^",
                        '&' => "&",
                        '<' => {
                            if !bound { return None; }
                            "<"
                        }
                        '>' => {
                            if !bound { return None; }
                            ">"
                        }
                        '+' => "+",
                        '-' => "-",
                        '*' => "*",
                        '/' => "/",
                        '%' => "%",
                        _ => return None,
                    }
                };
                Some((op, op.len()))
            }
            fn ce_primary(&mut self, bound: bool) -> syn::Result<Ce> {
                // Unary operators.
                if let Some(c) = self.punct_at(0) {
                    if matches!(c, '-' | '+' | '~' | '!') {
                        // != is not unary !.
                        if !(c == '!' && self.punct_at(1) == Some('=')) {
                            self.pos += 1;
                            let inner = self.ce_primary(bound)?;
                            return Ok(Ce::Un(c, Box::new(inner)));
                        }
                    }
                }
                match self.next() {
                    Some(proc_macro2::TokenTree::Literal(l)) => {
                        let text = l.to_string();
                        if text.starts_with('"') {
                            return Err(self.refused(
                                "string literal in a constant-expression bound",
                            ));
                        }
                        if self.peek_punct('\'') {
                            // Based literal W'b1010 / W'd3.
                            self.pos += 1;
                            let width: i128 = text
                                .trim_end_matches(|c: char| {
                                    c.is_ascii_alphabetic()
                                })
                                .parse()
                                .map_err(|_| {
                                    self.err(format!(
                                        "sva!: bad based-literal width `{text}` in a constant-expression bound (named refusal)"
                                    ))
                                })?;
                            return self.ce_based(Some(width));
                        }
                        Ok(Ce::Val(self.ce_plain_literal(&text)?))
                    }
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == '\'' =>
                    {
                        self.ce_based(None)
                    }
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == '$' =>
                    {
                        match self.next() {
                            Some(proc_macro2::TokenTree::Ident(id))
                                if id.to_string() == "clog2" =>
                            {
                                let mut sub = self.group()?;
                                let inner = sub.const_expr(true)?;
                                if sub.peek().is_some() {
                                    return Err(sub.trailing_refusal(
                                        "$clog2(..) constant function",
                                    ));
                                }
                                Ok(Ce::Clog2(Box::new(Ce::Val(inner))))
                            }
                            other => Err(self.refused(&format!(
                                "${} in a constant-expression bound (only $clog2)",
                                other
                                    .map(|t| t.to_string())
                                    .unwrap_or_default()
                            ))),
                        }
                    }
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        let name = id.to_string();
                        if let Some(e) = self.keyword_refusal(&name) {
                            return Err(e);
                        }
                        match self.params.get(&name) {
                            Some(v) => Ok(Ce::Val(*v)),
                            None => Err(self.refused(&format!(
                                "constant-expression/parameter bound `{name}` (not a declared sva! parameter/localparam; declare `parameter int {name} = <const-expr>;` in the sva! block or pass it as a sequence/property formal actual)"
                            ))),
                        }
                    }
                    Some(proc_macro2::TokenTree::Group(g))
                        if g.delimiter()
                            == proc_macro2::Delimiter::Parenthesis =>
                    {
                        let mut sub = SvaParser {
                            toks: g.stream().into_iter().collect(),
                            pos: 0,
                            census: self.census.clone(),
                            sequences: self.sequences.clone(),
                            specs: self.specs.clone(),
                            lets: self.lets.clone(),
                            spec_stack: self.spec_stack.clone(),
                            params: self.params.clone(),
                            clockings: self.clockings.clone(),
                        };
                        let v = sub.const_expr(true)?;
                        if sub.peek().is_some() {
                            return Err(sub.trailing_refusal(
                                "parenthesized constant-expression bound",
                            ));
                        }
                        Ok(Ce::Val(v))
                    }
                    other => Err(self.err(format!(
                        "sva!: expected constant-expression bound in sva! DSL, got {:?} (named refusal)",
                        other.map(|t| t.to_string())
                    ))),
                }
            }
            fn ce_plain_literal(&self, text: &str) -> syn::Result<i128> {
                let t = text.replace('_', "");
                let bad = || {
                    self.err(format!(
                        "sva!: bad integer literal `{text}` in a constant-expression bound (named refusal)"
                    ))
                };
                for (prefix, radix) in
                    [("0x", 16u32), ("0b", 2), ("0o", 8)]
                {
                    if let Some(rest) = t.strip_prefix(prefix) {
                        let digits: String = rest
                            .chars()
                            .take_while(|c| c.is_digit(radix))
                            .collect();
                        if digits.is_empty() {
                            return Err(bad());
                        }
                        return i128::from_str_radix(&digits, radix)
                            .map_err(|_| bad());
                    }
                }
                if t.contains('.') {
                    return Err(self.refused(&format!(
                        "real literal `{text}` in a constant-expression bound"
                    )));
                }
                let digits: String =
                    t.chars().take_while(|c| c.is_ascii_digit()).collect();
                if digits.is_empty() {
                    return Err(bad());
                }
                digits.parse().map_err(|_| bad())
            }
            fn ce_based(&mut self, width: Option<i128>) -> syn::Result<Ce> {
                let name = match self.next() {
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        id.to_string()
                    }
                    other => {
                        return Err(self.err(format!(
                            "sva!: bad based literal in a constant-expression bound, got {:?} (named refusal)",
                            other.map(|t| t.to_string())
                        )))
                    }
                };
                let (signed, radix, digits) = {
                    let mut chars = name.chars();
                    let first = chars.next().unwrap_or(' ');
                    let (signed, rest) = if first == 's' || first == 'S' {
                        (true, chars.as_str())
                    } else {
                        (false, name.as_str())
                    };
                    let mut rc = rest.chars();
                    let radix = match rc.next() {
                        Some('b') | Some('B') => 2u32,
                        Some('o') | Some('O') => 8,
                        Some('d') | Some('D') => 10,
                        Some('h') | Some('H') => 16,
                        _ => {
                            return Err(self.err(format!(
                                "sva!: bad based literal `'{name}` in a constant-expression bound (named refusal)"
                            )))
                        }
                    };
                    (signed, radix, rc.as_str().replace('_', ""))
                };
                if digits
                    .chars()
                    .any(|c| matches!(c, 'x' | 'X' | 'z' | 'Z' | '?'))
                {
                    return Err(self.refused(
                        "x/z digits in a based literal in a constant-expression bound (2-state model)",
                    ));
                }
                let mut v = i128::from_str_radix(&digits, radix)
                    .map_err(|_| {
                        self.err(format!(
                            "sva!: bad based literal `'{name}` in a constant-expression bound (named refusal)"
                        ))
                    })?;
                if let Some(w) = width {
                    if !(1..=128).contains(&w) {
                        return Err(self.err(format!(
                            "sva!: based-literal width {w} in a constant-expression bound outside 1..=128 (named refusal)"
                        )));
                    }
                    if w < 128 {
                        v &= (1i128 << w) - 1;
                        if signed && v & (1i128 << (w - 1)) != 0 {
                            v -= 1i128 << w;
                        }
                    }
                }
                Ok(Ce::Val(v))
            }
            fn ce_expr(
                &mut self,
                bound: bool,
                min_prec: u8,
            ) -> syn::Result<Ce> {
                let mut lhs = self.ce_primary(bound)?;
                loop {
                    // Ternary ?: (bound mode only; the
                    // colon is consumed here, so a range
                    // colon after it still separates).
                    if bound
                        && min_prec == 0
                        && self.peek_punct('?')
                    {
                        self.pos += 1;
                        let then = self.ce_expr(bound, 0)?;
                        self.expect_punct(':')?;
                        let els = self.ce_expr(bound, 0)?;
                        lhs = Ce::Tern(
                            Box::new(lhs),
                            Box::new(then),
                            Box::new(els),
                        );
                        continue;
                    }
                    let Some((op, len)) = self.ce_op(bound) else {
                        break;
                    };
                    let p = prec(op);
                    if p < min_prec {
                        break;
                    }
                    self.pos += len;
                    // ** is right-associative.
                    let next_min = if op == "**" { p } else { p + 1 };
                    let rhs = self.ce_expr(bound, next_min)?;
                    lhs = Ce::Bin(op, Box::new(lhs), Box::new(rhs));
                }
                Ok(lhs)
            }
        }
        fn eval(p: &SvaParser, e: &Ce) -> syn::Result<i128> {
            let overflow = || {
                p.err(
                    "sva!: constant-expression bound overflow (named refusal)"
                        .into(),
                )
            };
            match e {
                Ce::Val(v) => Ok(*v),
                Ce::Clog2(inner) => {
                    let v = eval(p, inner)?;
                    if v < 0 {
                        return Err(p.err(format!(
                            "sva!: $clog2({v}) in a constant-expression bound (negative argument; named refusal)"
                        )));
                    }
                    Ok(if v <= 1 {
                        0
                    } else {
                        128 - (v - 1).leading_zeros() as i128
                    })
                }
                Ce::Un(c, inner) => {
                    let v = eval(p, inner)?;
                    Ok(match c {
                        '-' => v.checked_neg().ok_or_else(overflow)?,
                        '+' => v,
                        '~' => !v,
                        _ => (v == 0) as i128,
                    })
                }
                Ce::Tern(c, a, b) => {
                    if eval(p, c)? != 0 {
                        eval(p, a)
                    } else {
                        eval(p, b)
                    }
                }
                Ce::Bin(op, a, b) => {
                    // Short-circuit logical operators.
                    if *op == "&&" {
                        return Ok((eval(p, a)? != 0
                            && eval(p, b)? != 0)
                            as i128);
                    }
                    if *op == "||" {
                        return Ok((eval(p, a)? != 0
                            || eval(p, b)? != 0)
                            as i128);
                    }
                    let (x, y) = (eval(p, a)?, eval(p, b)?);
                    Ok(match *op {
                        "|" => x | y,
                        "^" => x ^ y,
                        "&" => x & y,
                        "==" => (x == y) as i128,
                        "!=" => (x != y) as i128,
                        "<" => (x < y) as i128,
                        "<=" => (x <= y) as i128,
                        ">" => (x > y) as i128,
                        ">=" => (x >= y) as i128,
                        "<<" | ">>" => {
                            if !(0..128).contains(&y) {
                                return Err(p.err(format!(
                                    "sva!: shift by {y} in a constant-expression bound (named refusal)"
                                )));
                            }
                            if *op == "<<" {
                                x.checked_shl(y as u32)
                                    .ok_or_else(overflow)?
                            } else {
                                x >> y
                            }
                        }
                        "+" => x.checked_add(y).ok_or_else(overflow)?,
                        "-" => x.checked_sub(y).ok_or_else(overflow)?,
                        "*" => x.checked_mul(y).ok_or_else(overflow)?,
                        "/" | "%" => {
                            if y == 0 {
                                return Err(p.err(
                                    "sva!: division by zero in a constant-expression bound (named refusal)"
                                        .into(),
                                ));
                            }
                            if *op == "/" {
                                x.checked_div(y).ok_or_else(overflow)?
                            } else {
                                x.checked_rem(y).ok_or_else(overflow)?
                            }
                        }
                        "**" => {
                            if !(0..=127).contains(&y) {
                                return Err(p.err(format!(
                                    "sva!: exponent {y} in a constant-expression bound (named refusal)"
                                )));
                            }
                            x.checked_pow(y as u32)
                                .ok_or_else(overflow)?
                        }
                        _ => unreachable!(),
                    })
                }
            }
        }
        let ast = self.ce_expr(bound, 0)?;
        eval(self, &ast)
    }

    // prop := prop_implies; and/or over sequence operands
    // is sequence and/or (match-end semantics), over
    // property operands property and/or (2026-12-27).
    // seq_breadth := seq (intersect|throughout|within seq)*
    // Full LTL (2026-12-25): `busy s_until done`,
    // `busy until done` (weak), prefix `s_eventually p`
    // and `always p` (unbounded G) in unary().
    /// Is the peeked ident the named property operator?
    /// A census/sequence/spec name shadows the operator
    /// when it cannot be one here (a leaf named `not`
    /// before `|->` is a leaf; `not req` is negation).
    fn peek_operator(&self, name: &str) -> bool {
        if !self.peek_ident(name) {
            return false;
        }
        if !self.bound_name(name) {
            return true;
        }
        // Bound name: operator only if an operand follows
        // (for if/case, the parenthesized condition /
        // scrutinee group).
        match self.toks.get(self.pos + 1) {
            Some(proc_macro2::TokenTree::Ident(_))
            | Some(proc_macro2::TokenTree::Literal(_)) => {
                !matches!(name, "if" | "case")
            }
            Some(proc_macro2::TokenTree::Group(g)) => {
                g.delimiter() == proc_macro2::Delimiter::Parenthesis
            }
            Some(proc_macro2::TokenTree::Punct(punct)) => {
                matches!(punct.as_char(), '!' | '$' | '#')
                    && !matches!(name, "if" | "case")
            }
            _ => false,
        }
    }
    fn eat_operator(&mut self, name: &str) -> bool {
        if self.peek_operator(name) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    // Property precedence (2026-12-27 cheap property
    // ops): not/nexttime/if/case prefix > until family
    // > and > or > implies/iff > |->/|=>/#-#/#=# (the
    // last four right-associative: `a |-> b #-# c |-> d`
    // is `a |-> (b #-# (c |-> d))`). `and` binds
    // tighter than `implies` (checked under Verilator:
    // `a implies b and c` with a=0,c=0 hits, so it is
    // `a implies (b and c)`).
    fn prop(&mut self) -> syn::Result<TokenStream2> {
        let lhs = self.prop_implies()?;
        // #-# / #=# followed-by: '#' '-' '#' or
        // '#' '=' '#'. Left operand must be a sequence:
        // a property-form left operand (implication,
        // implies, liveness, ...) refuses by name here;
        // the formal crate's breadth_error is the same
        // check for programmatically built properties.
        if self.peek_punct('#')
            && matches!(self.punct_at(1), Some('-') | Some('='))
            && self.punct_at(2) == Some('#')
        {
            let overlap = self.punct_at(1) == Some('-');
            let op = if overlap { "#-#" } else { "#=#" };
            let lhs_text = lhs.to_string();
            let property_lhs = [
                "Overlap",
                "NonOverlap",
                "FollowedBy",
                "Implies",
                "Iff",
                "DisableIf",
                "Abort",
                "SeqStrength",
                "RangedAlways",
                "RangedEventually",
                "StrongEventually",
                "StrongAlways",
                "StrongUntil",
                "WeakUntil",
                "UntilWith",
                "StrongUntilWith",
                "NextTime",
                ":: If",
                ":: Case",
                ":: Always",
            ]
            .iter()
            .any(|k| lhs_text.contains(k));
            if property_lhs {
                return Err(self.refused(&format!(
                    "followed-by {op} left operand is not a sequence (IEEE 1800 16.12.9 followed-by takes a sequence expression on the left and a property on the right)"
                )));
            }
            self.pos += 3;
            let rhs = self.prop()?;
            let overlap_ts = if overlap {
                quote!(true)
            } else {
                quote!(false)
            };
            return Ok(quote!(::ratchet_formal::prop::Prop::FollowedBy(
                #overlap_ts,
                Box::new(#lhs),
                Box::new(#rhs)
            )));
        }
        // |-> / |=> : '|' '-' '>' or '|' '=' '>'
        if self.peek_punct('|') {
            let save = self.pos;
            self.pos += 1;
            if self.eat_punct('-') && self.eat_punct('>') {
                let rhs = self.prop()?;
                return Ok(quote!(::ratchet_formal::prop::Prop::Overlap(
                    Box::new(#lhs),
                    Box::new(#rhs)
                )));
            }
            self.pos = save + 1;
            if self.eat_punct('=') && self.eat_punct('>') {
                let rhs = self.prop()?;
                return Ok(quote!(::ratchet_formal::prop::Prop::NonOverlap(
                    Box::new(#lhs),
                    Box::new(#rhs)
                )));
            }
            self.pos = save;
        }
        self.check_infix_refusal()?;
        Ok(lhs)
    }

    /// Sequence-form operand for and/or disambiguation:
    /// a sequence construct is present and no property
    /// operator is. Boolean leaves stay property and/or.
    fn is_sequence_operand(&self, ts: &TokenStream2) -> bool {
        let text = ts.to_string();
        let property = [
            "StrongEventually", "StrongAlways", "StrongUntil",
            "WeakUntil", "Overlap", "NonOverlap", "FollowedBy",
            "DisableIf",
            "Implies", "Iff", "UntilWith", "Nexttime", ":: If",
            ":: Case", ":: Always",
        ]
        .iter()
        .any(|k| text.contains(k));
        let sequence = [
            "Concat", "Repeat", "SeqAnd", "SeqOr", "Delay",
            "Goto", "NonConsecutive", "Intersect", "Throughout",
            "Within", "FirstMatch", "Triggered", "Clocked", "Matched",
        ]
        .iter()
        .any(|k| text.contains(k));
        sequence && !property
    }

    fn prop_or(&mut self) -> syn::Result<TokenStream2> {
        let mut lhs = self.prop_and()?;
        while self.eat_operator("or") {
            let rhs = self.prop_and()?;
            lhs = if self.is_sequence_operand(&lhs)
                || self.is_sequence_operand(&rhs)
            {
                quote!(::ratchet_formal::prop::Prop::SeqOr(
                    Box::new(#lhs),
                    Box::new(#rhs)
                ))
            } else {
                quote!(::ratchet_formal::prop::Prop::Or(vec![#lhs, #rhs]))
            };
        }
        Ok(lhs)
    }

    fn prop_and(&mut self) -> syn::Result<TokenStream2> {
        let mut lhs = self.prop_until()?;
        while self.eat_operator("and") {
            let rhs = self.prop_until()?;
            lhs = if self.is_sequence_operand(&lhs)
                || self.is_sequence_operand(&rhs)
            {
                quote!(::ratchet_formal::prop::Prop::SeqAnd(
                    Box::new(#lhs),
                    Box::new(#rhs)
                ))
            } else {
                quote!(::ratchet_formal::prop::Prop::And(vec![#lhs, #rhs]))
            };
        }
        Ok(lhs)
    }

    fn prop_implies(&mut self) -> syn::Result<TokenStream2> {
        let mut lhs = self.prop_or()?;
        loop {
            let ctor = if self.eat_operator("implies") {
                "Implies"
            } else if self.eat_operator("iff") {
                "Iff"
            } else {
                break;
            };
            let rhs = self.prop_or()?;
            let ctor = syn::Ident::new(ctor, proc_macro2::Span::call_site());
            lhs = quote!(::ratchet_formal::prop::Prop::#ctor(
                Box::new(#lhs),
                Box::new(#rhs)
            ));
        }
        Ok(lhs)
    }

    fn prop_until(&mut self) -> syn::Result<TokenStream2> {
        let lhs = self.seq_breadth()?;
        let ctor = if self.eat_operator("s_until_with") {
            Some("StrongUntilWith")
        } else if self.eat_operator("until_with") {
            Some("UntilWith")
        } else if self.eat_operator("s_until") {
            Some("StrongUntil")
        } else if self.eat_operator("until") {
            Some("WeakUntil")
        } else {
            None
        };
        match ctor {
            Some(ctor) => {
                let rhs = self.prop_until()?;
                let ctor =
                    syn::Ident::new(ctor, proc_macro2::Span::call_site());
                Ok(quote!(::ratchet_formal::prop::Prop::#ctor(
                    Box::new(#lhs),
                    Box::new(#rhs)
                )))
            }
            None => Ok(lhs),
        }
    }

    fn seq_breadth(&mut self) -> syn::Result<TokenStream2> {
        let mut lhs = self.seq_expr()?;
        // SVA breadth infix: intersect / throughout / within.
        loop {
            let ctor = if self.eat_ident("intersect") {
                "Intersect"
            } else if self.eat_ident("throughout") {
                "Throughout"
            } else if self.eat_ident("within") {
                "Within"
            } else {
                break;
            };
            let rhs = self.seq_expr()?;
            let ctor = syn::Ident::new(ctor, proc_macro2::Span::call_site());
            lhs = quote!(::ratchet_formal::prop::Prop::#ctor(
                Box::new(#lhs),
                Box::new(#rhs)
            ));
        }
        Ok(lhs)
    }

    /// Validate + render a property-case scrutinee/item
    /// arithmetic expression: census roots, no division
    /// (named refusal), in-block value specs expanded.
    fn case_expr_text(
        &self,
        toks: &[proc_macro2::TokenTree],
    ) -> syn::Result<String> {
        if toks.is_empty() {
            return Err(self.refused(
                "property case with an empty scrutinee/item expression",
            ));
        }
        self.check_arith_tokens(toks)?;
        if toks.iter().any(|t| {
            matches!(t, proc_macro2::TokenTree::Punct(punct)
                if matches!(punct.as_char(), '/' | '%'))
        }) {
            return Err(self.refused(
                "division/remainder in property case expression/item (guarded division has no case spelling)",
            ));
        }
        if !self.census.is_empty() {
            let mut prev_dot = false;
            let mut prev_as = false;
            let mut prev_quote = false;
            for t in toks {
                match t {
                    proc_macro2::TokenTree::Ident(id) => {
                        let name = id.to_string();
                        if prev_quote {
                            prev_quote = false;
                            prev_dot = false;
                            prev_as = false;
                            continue;
                        }
                        if !prev_dot
                            && !prev_as
                            && name != "as"
                            && name != "true"
                            && name != "false"
                            && !self.specs.contains_key(&name)
                            && !self.census.contains(&name)
                        {
                            return Err(self.err(format!(
                                "sva!: leaf `{name}` is not in the declared census ({}) — unknown leaf",
                                self.census.join(", ")
                            )));
                        }
                        prev_as = name == "as";
                        prev_dot = false;
                    }
                    proc_macro2::TokenTree::Punct(punct) => {
                        prev_dot = punct.as_char() == '.';
                        prev_quote = punct.as_char() == '\'';
                        prev_as = false;
                    }
                    _ => {
                        prev_dot = false;
                        prev_as = false;
                        prev_quote = false;
                    }
                }
            }
        }
        let mut stack = self.spec_stack.clone();
        let expanded = self.expand_spec_tokens(toks, &mut stack)?;
        let text: TokenStream2 = expanded.into_iter().collect();
        Ok(text.to_string())
    }

    /// `if (c) p [else q]` / `case (e) v: p; default: q;
    /// endcase` prefix property (unary() entry).
    fn prop_if_case(&mut self) -> syn::Result<TokenStream2> {
        if self.eat_operator("if") {
            let mut cond = self.group()?;
            // Temporal condition refuses by name at macro
            // time (the condition must be boolean).
            let temporal = cond.toks.iter().any(|t| match t {
                proc_macro2::TokenTree::Punct(punct) => {
                    punct.as_char() == '#'
                }
                proc_macro2::TokenTree::Ident(id) => matches!(
                    id.to_string().as_str(),
                    "s_eventually" | "always" | "until" | "s_until"
                        | "until_with" | "s_until_with" | "nexttime"
                        | "s_nexttime" | "intersect" | "throughout"
                        | "within"
                ),
                _ => false,
            });
            if temporal {
                return Err(self.refused(
                    "property if with a temporal condition (condition must be a boolean expression)",
                ));
            }
            cond.census = self.census.clone();
            cond.sequences = self.sequences.clone();
            cond.specs = self.specs.clone();
            cond.lets = self.lets.clone();
            cond.spec_stack = self.spec_stack.clone();
            let cond = cond.prop()?;
            let then = self.prop()?;
            let els = if self.eat_ident("else") {
                let q = self.prop()?;
                quote!(::std::option::Option::Some(Box::new(#q)))
            } else {
                quote!(::std::option::Option::None)
            };
            return Ok(quote!(::ratchet_formal::prop::Prop::If(
                Box::new(#cond),
                Box::new(#then),
                #els
            )));
        }
        // case (e) items endcase; caller checked peek.
        self.expect_ident("case")?;
        let scrutinee = self.group()?;
        let scrutinee_text = self.case_expr_text(&scrutinee.toks)?;
        let mut items: Vec<TokenStream2> = Vec::new();
        let mut default: Option<TokenStream2> = None;
        loop {
            if self.eat_ident("endcase") {
                break;
            }
            if self.peek().is_none() {
                return Err(self.refused(
                    "property case without endcase",
                ));
            }
            if self.eat_ident("default") {
                if default.is_some() {
                    return Err(self.refused(
                        "property case with two default items",
                    ));
                }
                self.expect_punct(':')?;
                let branch = self.prop()?;
                default = Some(branch);
                if !self.eat_punct(';') && !self.peek_ident("endcase") {
                    return Err(self.refused(
                        "property case item without a terminating `;`",
                    ));
                }
                continue;
            }
            // Item values up to the top-level ':' (a
            // ternary ?: in a value consumes its own ':').
            let mut item_toks: Vec<proc_macro2::TokenTree> = Vec::new();
            let mut ternary_depth = 0usize;
            loop {
                match self.peek() {
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == '?' =>
                    {
                        ternary_depth += 1;
                        item_toks.push(self.next().unwrap());
                    }
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == ':' && ternary_depth > 0 =>
                    {
                        ternary_depth -= 1;
                        item_toks.push(self.next().unwrap());
                    }
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == ':' =>
                    {
                        self.pos += 1;
                        break;
                    }
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == ';' =>
                    {
                        return Err(self.refused(
                            "property case item without a `:` before its property",
                        ));
                    }
                    Some(_) => {
                        item_toks.push(self.next().unwrap());
                    }
                    None => {
                        return Err(self.refused(
                            "property case without endcase",
                        ));
                    }
                }
            }
            // Split values on top-level commas.
            let mut values: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
            let mut cur: Vec<proc_macro2::TokenTree> = Vec::new();
            for t in item_toks {
                if matches!(&t, proc_macro2::TokenTree::Punct(punct)
                    if punct.as_char() == ',')
                {
                    values.push(std::mem::take(&mut cur));
                } else {
                    cur.push(t);
                }
            }
            values.push(cur);
            let mut value_exprs: Vec<TokenStream2> = Vec::new();
            for v in &values {
                let text = self.case_expr_text(v)?;
                value_exprs.push(quote!({
                    match ::ratchet_formal::prop::parse_case_expr_str(#text) {
                        Ok(e) => e,
                        Err(e) => panic!(
                            "sva! property case item refused: {e}"
                        ),
                    }
                }));
            }
            let branch = self.prop()?;
            if !self.eat_punct(';') && !self.peek_ident("endcase") {
                return Err(self.refused(
                    "property case item without a terminating `;`",
                ));
            }
            items.push(quote!((vec![#(#value_exprs),*], #branch)));
        }
        if items.is_empty() && default.is_none() {
            return Err(self.refused(
                "property case with no items and no default",
            ));
        }
        let default = match default {
            Some(q) => quote!(::std::option::Option::Some(Box::new(#q))),
            None => quote!(::std::option::Option::None),
        };
        Ok(quote!(::ratchet_formal::prop::Prop::Case(
            match ::ratchet_formal::prop::parse_case_expr_str(
                #scrutinee_text
            ) {
                Ok(e) => e,
                Err(e) => panic!(
                    "sva! property case scrutinee refused: {e}"
                ),
            },
            vec![#(#items),*],
            #default
        )))
    }

    // seq := bool (##n bool | ##[m:n] bool | ##[m:$] bool
    //              | ##[*] bool | ##[+] bool)*
    // Concatenation is left-associative Prop::Concat.
    fn seq_expr(&mut self) -> syn::Result<TokenStream2> {
        // Leading ## delay (e.g. `a |-> ##[1:3] b`): antecedent
        // is the attempt cycle itself.
        if self.peek_punct('#')
            && matches!(self.punct_at(1), Some('-') | Some('='))
            && self.punct_at(2) == Some('#')
        {
            let op = if self.punct_at(1) == Some('-') {
                "#-#"
            } else {
                "#=#"
            };
            return Err(self.refused(&format!(
                "followed-by {op} without a left sequence operand (spell seq {op} property)"
            )));
        }
        let mut cur = if self.peek_punct('#') {
            quote!(::ratchet_formal::prop::Prop::And(vec![]))
        } else {
            self.bool_expr()?
        };
        loop {
            if !self.peek_punct('#') {
                break;
            }
            if matches!(self.punct_at(1), Some('-') | Some('='))
                && self.punct_at(2) == Some('#')
            {
                // Followed-by infix: handled at prop()
                // level, above the sequence.
                break;
            }
            self.pos += 1;
            if !self.eat_punct('#') {
                return Err(self.refused(
                    "single # delay (use ##n / ##[m:n] / ##[*])",
                ));
            }
            let (lo, hi): (u32, Option<u32>) =
                if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g)) if g.delimiter() == proc_macro2::Delimiter::Bracket)
                {
                    let mut sub = match self.next() {
                        Some(proc_macro2::TokenTree::Group(g)) => SvaParser {
                            toks: g.stream().into_iter().collect(),
                            pos: 0,
                            census: self.census.clone(),
                            sequences: self.sequences.clone(),
                            specs: self.specs.clone(),
                            lets: self.lets.clone(),
                            spec_stack: self.spec_stack.clone(),
                            params: self.params.clone(),
                            clockings: self.clockings.clone(),
                        },
                        _ => unreachable!(),
                    };
                    if sub.eat_punct('*') {
                        if sub.peek().is_some() {
                            return Err(sub.trailing_refusal("##[*] delay"));
                        }
                        (0, None)
                    } else if sub.eat_punct('+') {
                        if sub.peek().is_some() {
                            return Err(sub.trailing_refusal("##[+] delay"));
                        }
                        (1, None)
                    } else {
                        let m = sub.bound_expr()?;
                        sub.expect_punct(':')?;
                        if sub.eat_punct('$') {
                            if sub.peek().is_some() {
                                return Err(sub.trailing_refusal("##[m:$] delay"));
                            }
                            if m < 0 {
                                return Err(self.err(format!(
                                    "sva!: bad ##[m:$] bound {m} (named refusal)"
                                )));
                            }
                            (m as u32, None)
                        } else {
                            let n = sub.bound_expr()?;
                            if sub.peek().is_some() {
                                return Err(sub.trailing_refusal("##[m:n] delay"));
                            }
                            if m < 0 || n < m {
                                return Err(self.err(format!(
                                    "sva!: bad ##[m:n] bounds {m}:{n} (named refusal)"
                                )));
                            }
                            (m as u32, Some(n as u32))
                        }
                    }
                } else {
                    let n = self.bound_expr()?;
                    if n < 0 {
                        return Err(self.err(format!(
                            "sva!: negative ## delay {n} (named refusal)"
                        )));
                    }
                    (n as u32, Some(n as u32))
                };
            let rhs = self.bool_expr()?;
            let hi = match hi {
                Some(h) => quote!(::std::option::Option::Some(#h)),
                None => quote!(::std::option::Option::None),
            };
            cur = quote!(::ratchet_formal::prop::Prop::Concat(
                Box::new(#cur),
                #lo,
                #hi,
                Box::new(#rhs)
            ));
        }
        Ok(cur)
    }

    fn bool_expr(&mut self) -> syn::Result<TokenStream2> {
        // implication `->` lowest precedence
        let lhs = self.or_expr()?;
        if self.peek_punct('-') {
            let save = self.pos;
            self.pos += 1;
            if self.eat_punct('>') {
                let rhs = self.or_expr()?;
                return Ok(quote!(::ratchet_formal::prop::Prop::Or(vec![
                    ::ratchet_formal::prop::Prop::Not(Box::new(#lhs)),
                    #rhs,
                ])));
            }
            self.pos = save;
        }
        Ok(lhs)
    }
    fn or_expr(&mut self) -> syn::Result<TokenStream2> {
        let mut cur = self.and_expr()?;
        loop {
            if self.peek_punct('|') {
                let save = self.pos;
                self.pos += 1;
                if self.eat_punct('|') {
                    let rhs = self.and_expr()?;
                    cur = quote!(::ratchet_formal::prop::Prop::Or(vec![#cur, #rhs]));
                    continue;
                }
                self.pos = save;
            }
            break;
        }
        Ok(cur)
    }
    fn and_expr(&mut self) -> syn::Result<TokenStream2> {
        let mut cur = self.unary()?;
        loop {
            if self.peek_punct('&') {
                let save = self.pos;
                self.pos += 1;
                if self.eat_punct('&') {
                    let rhs = self.unary()?;
                    cur = quote!(::ratchet_formal::prop::Prop::And(vec![#cur, #rhs]));
                    continue;
                }
                self.pos = save;
            }
            break;
        }
        Ok(cur)
    }
    /// `[m:n]` / `[m:$]` bracket group after a ranged
    /// operator; returns (m, Some(n) / None for $).
    fn range_bracket(
        &mut self,
        name: &str,
    ) -> syn::Result<(u32, Option<u32>)> {
        let mut sub = match self.next() {
            Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket =>
            {
                SvaParser {
                    toks: g.stream().into_iter().collect(),
                    pos: 0,
                    census: self.census.clone(),
                    sequences: self.sequences.clone(),
                    specs: self.specs.clone(),
                    lets: self.lets.clone(),
                    spec_stack: self.spec_stack.clone(),
                    params: self.params.clone(),
                    clockings: self.clockings.clone(),
                }
            }
            _ => unreachable!(),
        };
        let m = sub.bound_expr()?;
        if !sub.eat_punct(':') {
            return Err(self.refused(&format!(
                "{name} [m] single-bound range (spell {name} [m:n] p or {name} [m:$] p)"
            )));
        }
        let n = if sub.eat_punct('$') {
            None
        } else {
            Some(sub.bound_expr()?)
        };
        if sub.peek().is_some() {
            return Err(sub.trailing_refusal(name));
        }
        if m < 0 || n.is_some_and(|n| n < m) {
            return Err(self.err(format!(
                "sva!: bad {name} range bounds {m}:{n:?} (named refusal)"
            )));
        }
        Ok((m as u32, n.map(|n| n as u32)))
    }

    fn unary(&mut self) -> syn::Result<TokenStream2> {
        if self.eat_punct('!') {
            let inner = self.unary()?;
            return Ok(quote!(::ratchet_formal::prop::Prop::Not(Box::new(#inner))));
        }
        // Full-LTL + ranged prefixes: `s_eventually p`,
        // `always p` (unbounded G), ranged
        // `always [m:n] p` / `s_always [m:n] p` /
        // `always [m:$] p`, `eventually [m:n] p` /
        // `s_eventually [m:n] p` / `s_eventually [m:$] p`.
        // IEEE-illegal `s_always [m:$]` and
        // `eventually [m:$]` refuse by name here (and in
        // breadth_error for combinator-built props).
        for (name, always_op, strong) in [
            ("s_eventually", false, true),
            ("eventually", false, false),
            ("s_always", true, true),
            ("always", true, false),
        ] {
            if !self.peek_operator(name) {
                continue;
            }
            // A bound leaf named e.g. `always` with no
            // operand/range following stays a leaf
            // (peek_operator); `eventually`/`s_always`
            // without a range refuse by name below.
            self.pos += 1;
            let bracket = matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket);
            if !bracket {
                match name {
                    "s_eventually" => {
                        let inner = self.unary()?;
                        return Ok(quote!(
                            ::ratchet_formal::prop::Prop::StrongEventually(Box::new(#inner))
                        ));
                    }
                    "always" => {
                        let inner = self.unary()?;
                        return Ok(quote!(
                            ::ratchet_formal::prop::Prop::StrongAlways(Box::new(#inner))
                        ));
                    }
                    "eventually" => {
                        return Err(self.refused(
                            "eventually without a range (weak eventually spells eventually [m:n] p; unbounded spells s_eventually p)",
                        ));
                    }
                    _ => {
                        return Err(self.refused(
                            "s_always without a bounded range (IEEE 1800 16.12.11: s_always [m:n] p; unbounded G spells always p)",
                        ));
                    }
                }
            }
            let (m, n) = self.range_bracket(name)?;
            match (name, n) {
                ("s_always", None) => {
                    return Err(self.refused(
                        "s_always [m:$] unbounded strong always (IEEE 1800 16.12.11 requires a bounded range; spell always [m:$] p)",
                    ));
                }
                ("eventually", None) => {
                    return Err(self.refused(
                        "eventually [m:$] unbounded weak eventually (IEEE 1800 16.12.13 requires a bounded range; spell s_eventually [m:$] p)",
                    ));
                }
                _ => {}
            }
            let inner = self.seq_expr()?;
            let n_tok = match n {
                Some(n) => quote!(::std::option::Option::Some(#n)),
                None => quote!(::std::option::Option::None),
            };
            return Ok(if always_op {
                quote!(
                    ::ratchet_formal::prop::Prop::RangedAlways(
                        #m, #n_tok, #strong, Box::new(#inner)
                    )
                )
            } else {
                quote!(
                    ::ratchet_formal::prop::Prop::RangedEventually(
                        #m, #n_tok, #strong, Box::new(#inner)
                    )
                )
            });
        }
        // Abort family: `accept_on (c) p` etc. The
        // condition group is a boolean expression; the
        // body is a sequence expression (prefix
        // precedence, like `not`).
        for (name, kind) in [
            ("accept_on", "AcceptOn"),
            ("reject_on", "RejectOn"),
            ("sync_accept_on", "SyncAcceptOn"),
            ("sync_reject_on", "SyncRejectOn"),
        ] {
            if self.peek_operator(name) {
                self.pos += 1;
                let mut sub = self.group()?;
                let cond = sub.bool_expr()?;
                if sub.peek().is_some() {
                    return Err(sub.trailing_refusal(name));
                }
                let inner = self.seq_expr()?;
                let kind = syn::Ident::new(kind, proc_macro2::Span::call_site());
                return Ok(quote!(
                    ::ratchet_formal::prop::Prop::Abort(
                        ::ratchet_formal::prop::AbortKind::#kind,
                        Box::new(#cond),
                        Box::new(#inner)
                    )
                ));
            }
        }
        // strong(seq) / weak(seq).
        for (name, strong) in [("strong", true), ("weak", false)] {
            if self.peek_operator(name) {
                self.pos += 1;
                let mut sub = self.group()?;
                let inner = sub.prop()?;
                if sub.peek().is_some() {
                    return Err(sub.trailing_refusal(name));
                }
                return Ok(quote!(
                    ::ratchet_formal::prop::Prop::SeqStrength(
                        #strong, Box::new(#inner)
                    )
                ));
            }
        }
        // Cheap property operators (2026-12-27): prefix
        // not / nexttime / s_nexttime / if / case. The
        // operand is a sequence expression, so
        // `not a ##1 b and c` is `(not (a ##1 b)) and c`.
        if self.eat_operator("not") {
            let inner = self.seq_expr()?;
            return Ok(quote!(
                ::ratchet_formal::prop::Prop::Not(Box::new(#inner))
            ));
        }
        if self.peek_operator("nexttime")
            || self.peek_operator("s_nexttime")
        {
            let strong = self.eat_operator("s_nexttime");
            if !strong {
                self.expect_ident("nexttime")?;
            }
            let n = if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket)
            {
                let mut sub = match self.next() {
                    Some(proc_macro2::TokenTree::Group(g)) => SvaParser {
                        toks: g.stream().into_iter().collect(),
                        pos: 0,
                        census: self.census.clone(),
                        sequences: self.sequences.clone(),
                        specs: self.specs.clone(),
                        lets: self.lets.clone(),
                        spec_stack: self.spec_stack.clone(),
                        params: self.params.clone(),
                        clockings: self.clockings.clone(),
                    },
                    _ => unreachable!(),
                };
                let n = sub.bound_expr()?;
                if sub.peek().is_some() {
                    return Err(sub.trailing_refusal("nexttime [n]"));
                }
                if n < 0 {
                    return Err(self.err(format!(
                        "sva!: negative nexttime tick count {n} (named refusal)"
                    )));
                }
                n as u32
            } else {
                1
            };
            let inner = self.seq_expr()?;
            return Ok(quote!(
                ::ratchet_formal::prop::Prop::NextTime(
                    #n,
                    #strong,
                    Box::new(#inner)
                )
            ));
        }
        if self.peek_operator("if") || self.peek_operator("case") {
            return self.prop_if_case();
        }
        if self.eat_ident("first_match") {
            let mut sub = self.group()?;
            sub.census = self.census.clone();
            sub.sequences = self.sequences.clone();
            sub.specs = self.specs.clone();
            sub.lets = self.lets.clone();
            sub.spec_stack = self.spec_stack.clone();
            let inner = sub.prop()?;
            if sub.peek().is_some() {
                return Err(sub.trailing_refusal("first_match(..)"));
            }
            let fm = quote!(
                ::ratchet_formal::prop::Prop::FirstMatch(Box::new(#inner))
            );
            let fm = self.maybe_triggered(fm)?;
            return self.maybe_repetition(fm);
        }
        // Expression-prefix operators (bitwise ~,
        // reduction & | ^ ~& ~| ~^, sized/unsized based
        // literal, concatenation {..}) are
        // arithmetic-predicate primaries.
        if matches!(
            self.peek(),
            Some(proc_macro2::TokenTree::Punct(punct))
                if matches!(punct.as_char(), '~' | '^' | '\'')
        ) || (self.peek_punct('&') && self.punct_at(1) != Some('&'))
            || (self.peek_punct('|')
                && !matches!(self.punct_at(1), Some('|') | Some('-') | Some('=')))
            || matches!(
                self.peek(),
                Some(proc_macro2::TokenTree::Group(g))
                    if g.delimiter() == proc_macro2::Delimiter::Brace
            )
        {
            return self.primary();
        }
        // Nested clocking event (multi-clock sequence,
        // IEEE 1800 16.12): `@(posedge clk2) seq`,
        // `@cb seq`. A non-single-tick event wraps
        // Prop::Clocked (authoring/native-SVA only);
        // `@(posedge clk)` is the identity.
        if self.peek_punct('@') {
            self.pos += 1;
            let event = if let Some(proc_macro2::TokenTree::Ident(id)) =
                self.peek().cloned()
            {
                let cb = id.to_string();
                match self.clockings.get(&cb) {
                    Some(ev) => {
                        self.pos += 1;
                        ev.clone()
                    }
                    None => {
                        return Err(self.refused(&format!(
                            "clocking event @{cb} (no clocking block `{cb}` declared; spell @(posedge sig) or declare `clocking {cb} @(posedge sig); endclocking`)"
                        )));
                    }
                }
            } else {
                let clock = self.group()?;
                self.clock_event(&clock.toks.clone())?
            };
            let inner = self.seq_expr()?;
            let inner = Self::clocked_ts(&event, inner);
            return self.maybe_repetition(inner);
        }
        // Named refusals for every other IEEE prefix
        // construct: not/nexttime/eventually/abort family/
        // if/case/nested disable/local declarations, and
        // clocking/concat spellings.
        if let Some(e) = self.construct_refusal() {
            // `,` and `.` are not prefix constructs; they
            // fall through to primary's named error.
            if !self.peek_punct(',') && !self.peek_punct('.') {
                return Err(e);
            }
        }
        self.primary()
    }
    fn primary(&mut self) -> syn::Result<TokenStream2> {
        // Named-sequence `.triggered` / `.matched`:
        // intercept before the arithmetic scan and the
        // field-path leaf reading (`handshake.triggered`
        // is the sequence method, not a field leaf).
        if let Some(proc_macro2::TokenTree::Ident(id)) = self.peek() {
            let name = id.to_string();
            if self.sequences.contains_key(&name)
                && matches!(self.toks.get(self.pos + 1),
                    Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '.')
                && matches!(self.toks.get(self.pos + 2),
                    Some(proc_macro2::TokenTree::Ident(m))
                        if m.to_string() == "triggered"
                            || m.to_string() == "matched"
                            || m.to_string() == "ended")
            {
                if self.sequences.get(&name).map(|d| d.property).unwrap_or(false)
                {
                    return Err(self.refused(&format!(
                        ".triggered on property `{name}` (sequence method only)"
                    )));
                }
                self.pos += 1;
                let seq = self.expand_decl(&name, None)?;
                let trig = self.maybe_triggered(seq)?;
                return self.maybe_repetition(trig);
            }
            // Sequence instance `.triggered`:
            // `s(a, b).triggered`.
            if self.sequences.contains_key(&name)
                && matches!(self.toks.get(self.pos + 1),
                    Some(proc_macro2::TokenTree::Group(g))
                        if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
                && matches!(self.toks.get(self.pos + 2),
                    Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '.')
                && matches!(self.toks.get(self.pos + 3),
                    Some(proc_macro2::TokenTree::Ident(m))
                        if m.to_string() == "triggered"
                            || m.to_string() == "matched"
                            || m.to_string() == "ended")
            {
                if self.sequences.get(&name).map(|d| d.property).unwrap_or(false)
                {
                    return Err(self.refused(&format!(
                        ".triggered on property `{name}` (sequence method only)"
                    )));
                }
                self.pos += 1;
                let arg_toks: Vec<proc_macro2::TokenTree> = match self.next() {
                    Some(proc_macro2::TokenTree::Group(g)) => {
                        g.stream().into_iter().collect()
                    }
                    _ => unreachable!(),
                };
                let actuals = if arg_toks.is_empty() {
                    Vec::new()
                } else {
                    Self::split_commas(&arg_toks)
                };
                let seq = self.expand_decl(&name, Some(actuals))?;
                let trig = self.maybe_triggered(seq)?;
                return self.maybe_repetition(trig);
            }
        }
        // `.triggered` on a let: a let is an expression,
        // not a sequence; refuse by name.
        if let Some(proc_macro2::TokenTree::Ident(id)) = self.peek() {
            let name = id.to_string();
            if self.lets.contains_key(&name)
                && matches!(self.toks.get(self.pos + 1),
                    Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '.')
                && matches!(self.toks.get(self.pos + 2),
                    Some(proc_macro2::TokenTree::Ident(m))
                        if m.to_string() == "triggered"
                            || m.to_string() == "matched"
                            || m.to_string() == "ended")
            {
                return Err(self.refused(&format!(
                    ".triggered on let `{name}` (a let is an expression, not a sequence)"
                )));
            }
        }
        // Tier 2 arithmetic comparison predicate (value
        // specs, ghost/state leaf arithmetic, guarded
        // division). $system functions, quantification, and
        // bare sequence/spec-predicate references keep the
        // existing paths.
        // $past/$sampled in arithmetic position
        // ($past(count, 2) == 3): route to the arithmetic
        // predicate parser when an operator follows the
        // argument group; boolean position keeps the
        // sampled-value function path below.
        let sampled_arith = self.peek_punct('$')
            && matches!(
                self.toks.get(self.pos + 1),
                Some(proc_macro2::TokenTree::Ident(id))
                    if matches!(id.to_string().as_str(), "past" | "sampled" | "countones" | "rose" | "fell"
                                | "stable" | "changed" | "onehot" | "onehot0"
                                | "isunknown")
            )
            && matches!(
                self.toks.get(self.pos + 2),
                Some(proc_macro2::TokenTree::Group(g))
                    if g.delimiter() == proc_macro2::Delimiter::Parenthesis
            )
            && matches!(
                self.toks.get(self.pos + 3),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if matches!(
                        punct.as_char(),
                        '=' | '!' | '<' | '>' | '+' | '-' | '*' | '/'
                            | '%' | '&' | '|' | '^' | '?'
                    )
            )
            && !matches!(
                (
                    self.toks.get(self.pos + 3),
                    self.toks.get(self.pos + 4),
                ),
                (
                    Some(proc_macro2::TokenTree::Punct(a)),
                    Some(proc_macro2::TokenTree::Punct(b)),
                ) if (a.as_char() == '&' && b.as_char() == '&')
                    || (a.as_char() == '|' && b.as_char() == '|')
                    || (a.as_char() == '|' && b.as_char() == '-')
                    || (a.as_char() == '|' && b.as_char() == '=')
            );
        if !self.peek_punct('$') || sampled_arith {
            let first_ident = match self.peek() {
                Some(proc_macro2::TokenTree::Ident(id)) => Some(id.to_string()),
                _ => None,
            };
            let skip = matches!(
                first_ident.as_deref(),
                Some("forall" | "exists" | "strong" | "weak" | "s_until" | "until" | "s_eventually" | "always" | "first_match" | "intersect" | "throughout" | "within" | "not" | "and" | "or" | "implies" | "iff" | "until_with" | "s_until_with" | "nexttime" | "s_nexttime" | "eventually" | "accept_on" | "reject_on" | "sync_accept_on" | "sync_reject_on" | "if" | "case" | "disable" | "s_always" | "inside" | "local" | "untyped" | "var" | "restrict" | "expect" | "let" | "checker" | "default" | "clocking" | "bind")
            );
            if !skip {
                if let Some(end) = self.scan_arith() {
                    // A lone sequence/spec-predicate reference
                    // before a boolean boundary is not
                    // arithmetic (the arithmetic was in a
                    // later conjunct).
                    // A lone brace group is a concat /
                    // streaming expression predicate
                    // (`{<<{count}}` nonzero), not a
                    // reference.
                    let lone_brace = matches!(
                        self.peek(),
                        Some(proc_macro2::TokenTree::Group(g))
                            if g.delimiter()
                                == proc_macro2::Delimiter::Brace
                    );
                    let lone_ref = (end == self.pos + 1 && !lone_brace)
                        || (first_ident
                            .as_ref()
                            .is_some_and(|n| {
                                self.sequences.contains_key(n)
                                    || self.specs.contains_key(n)
                                    || self.lets.contains_key(n)
                            })
                            && matches!(
                                self.toks.get(self.pos + 1),
                                Some(proc_macro2::TokenTree::Group(g))
                                    if g.delimiter()
                                        == proc_macro2::Delimiter::Parenthesis
                            )
                            && end == self.pos + 2)
                        || (first_ident
                            .as_ref()
                            .is_some_and(|n| self.lets.contains_key(n))
                            && end == self.pos + 1);
                    if !lone_ref {
                        return self.arith_primary(end);
                    }
                }
            }
        }
        // Sampled-value system functions:
        // $past(p), $rose/$fell/$stable/$changed(expr),
        // $onehot/$onehot0/$isunknown(expr),
        // $countones(expr) cmp rhs. A leaf argument
        // lowers to the exact SysFn node (full-value
        // $stable, LSB $rose/$fell); a non-leaf expression
        // argument routes through the arithmetic-predicate
        // parser, which builds the same SysFn node over a
        // PropExpr operand (2026-12-27 sysfn args).
        if self.eat_punct('$') {
            let fname = match self.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => {
                    return Err(self.err(
                        "sva!: expected system function after `$` (named refusal)"
                            .into(),
                    ))
                }
            };
            // Unsupported system functions/tasks refuse by
            // name without requiring an argument group
            // ($global_clock, $asserton take none).
            if !matches!(
                fname.as_str(),
                "past" | "sampled" | "rose" | "fell" | "stable" | "changed"
                    | "onehot" | "onehot0" | "countones" | "isunknown"
            ) {
                let construct = match fname.as_str() {
                    "global_clock" => "$global_clock (single-tick @(posedge clk) only)".to_string(),
                    "inferred_clock" => "$inferred_clock (clock is explicit @(posedge clk))".to_string(),
                    "inferred_disable" => "$inferred_disable (disable is explicit)".to_string(),
                    "asserton" | "assertoff" | "assertkill" | "assertpass"
                    | "assertfail" | "assertvacuousoff"
                    | "assertnonvacuouson" => {
                        format!("${fname} assertion control task")
                    }
                    "error" | "fatal" | "warning" | "info" | "display" => {
                        format!("${fname} action-block system task (verdicts only)")
                    }
                    other => format!("${other} system function/task"),
                };
                return Err(self.refused(&construct));
            }
            let mut sub = self.group()?;
            let group_toks = sub.toks.clone();
            // $past(expr[, n[, enable[, @(posedge clk)]]]),
            // $sampled(expr), and the sampled-value clock
            // argument of $rose/$fell/$stable/$changed.
            // Extra/malformed arguments refuse by name;
            // they were silently dropped before 2026-12-27.
            let clock_ok = |toks: &[proc_macro2::TokenTree]| -> bool {
                match toks {
                    [
                        proc_macro2::TokenTree::Punct(at),
                        proc_macro2::TokenTree::Group(g),
                    ] if at.as_char() == '@'
                        && g.delimiter()
                            == proc_macro2::Delimiter::Parenthesis =>
                    {
                        let inner: Vec<_> =
                            g.stream().into_iter().collect();
                        matches!(
                            inner.as_slice(),
                            [
                                proc_macro2::TokenTree::Ident(a),
                                proc_macro2::TokenTree::Ident(b),
                            ] if a.to_string() == "posedge"
                                && b.to_string() == "clk"
                        )
                    }
                    _ => false,
                }
            };
            let mut past_depth: u32 = 1;
            let mut past_enable: Option<TokenStream2> = None;
            if sub.toks.iter().any(|t| {
                matches!(t, proc_macro2::TokenTree::Punct(punct)
                    if punct.as_char() == ',')
            }) {
                let args = Self::split_commas(&sub.toks);
                match fname.as_str() {
                    "past" => {
                        if args.len() > 4 {
                            return Err(self.refused(
                                "$past(expr, n, enable, clock, ..) too many arguments",
                            ));
                        }
                        if let Some(depth_toks) = args.get(1) {
                            if !depth_toks.is_empty() {
                                // Constant-expression depth
                                // (in-block parameters visible).
                                let mut depth_sub = SvaParser {
                                    toks: depth_toks.clone(),
                                    pos: 0,
                                    census: self.census.clone(),
                                    sequences: self.sequences.clone(),
                                    specs: self.specs.clone(),
                                    lets: self.lets.clone(),
                                    spec_stack: self.spec_stack.clone(),
                                    params: self.params.clone(),
                                    clockings: self.clockings.clone(),
                                };
                                let v = depth_sub.bound_expr().map_err(|_| {
                                    self.refused(
                                        "$past depth is not a constant expression (declare an in-block parameter/localparam or spell a literal)",
                                    )
                                })?;
                                if depth_sub.peek().is_some() {
                                    return Err(self.refused(
                                        "$past depth is not a constant expression (declare an in-block parameter/localparam or spell a literal)",
                                    ));
                                }
                                if !(0..=128).contains(&v) {
                                    return Err(self.refused(&format!(
                                        "$past(expr, {v}) depth outside 0..=128"
                                    )));
                                }
                                past_depth = v as u32;
                            }
                        }
                        if let Some(en_toks) = args.get(2) {
                            if !en_toks.is_empty() {
                                let mut en_sub = SvaParser {
                                    toks: en_toks.clone(),
                                    pos: 0,
                                    census: self.census.clone(),
                                    sequences: self.sequences.clone(),
                                    specs: self.specs.clone(),
                                    lets: self.lets.clone(),
                                    spec_stack: self.spec_stack.clone(),
                                    params: self.params.clone(),
                                    clockings: self.clockings.clone(),
                                };
                                let en = en_sub.prop()?;
                                if en_sub.peek().is_some() {
                                    return Err(en_sub
                                        .trailing_refusal("$past enable"));
                                }
                                past_enable = Some(en);
                            }
                        }
                        if let Some(clock_toks) = args.get(3) {
                            if !clock_toks.is_empty()
                                && !clock_ok(clock_toks)
                            {
                                return Err(self.refused(
                                    "$past clock argument is not @(posedge clk) (single-tick clock only)",
                                ));
                            }
                        }
                        sub.toks = args.into_iter().next().unwrap_or_default();
                    }
                    "sampled" => {
                        return Err(self.refused(
                            "$sampled(expr, ..) extra argument (IEEE $sampled takes one argument, no clock argument)",
                        ));
                    }
                    "rose" | "fell" | "stable" | "changed" | "onehot"
                    | "onehot0" | "isunknown" => {
                        if args.len() != 2 || !clock_ok(&args[1]) {
                            return Err(self.refused(&format!(
                                "${fname}(expr, clock) clock argument is not @(posedge clk) (single-tick clock only)"
                            )));
                        }
                        sub.toks = args.into_iter().next().unwrap_or_default();
                    }
                    _ => {
                        return Err(self.refused(&format!(
                            "${fname}(expr, ..) extra argument (IEEE ${fname} takes one argument, no clock argument)"
                        )));
                    }
                }
            }
            if sub.toks.is_empty() {
                return Err(self.refused(&format!(
                    "${fname} with no argument"
                )));
            }
            sub.census = self.census.clone();
            sub.sequences = self.sequences.clone();
            sub.specs = self.specs.clone();
            sub.lets = self.lets.clone();
            sub.spec_stack = self.spec_stack.clone();
            // Pure leaf path? ident (.ident | [lit])*
            fn leaf_path_toks(
                toks: &[proc_macro2::TokenTree],
            ) -> Option<(String, String)> {
                let root = match toks.first() {
                    Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                    _ => return None,
                };
                let mut leaf = root.clone();
                let mut i = 1;
                while i < toks.len() {
                    match &toks[i] {
                        proc_macro2::TokenTree::Punct(p) if p.as_char() == '.' => {
                            match toks.get(i + 1) {
                                Some(proc_macro2::TokenTree::Ident(id)) => {
                                    leaf = format!("{leaf}.{}", id);
                                    i += 2;
                                }
                                _ => return None,
                            }
                        }
                        proc_macro2::TokenTree::Group(g)
                            if g.delimiter()
                                == proc_macro2::Delimiter::Bracket =>
                        {
                            let inner: Vec<_> =
                                g.stream().into_iter().collect();
                            match inner.as_slice() {
                                [proc_macro2::TokenTree::Literal(l)] => {
                                    leaf = format!("{leaf}[{l}]");
                                    i += 1;
                                }
                                _ => return None,
                            }
                        }
                        _ => return None,
                    }
                }
                Some((leaf, root))
            }
            let sysfn_kind = match fname.as_str() {
                "rose" => Some(quote!(::ratchet_formal::prop::SysFn::Rose)),
                "fell" => Some(quote!(::ratchet_formal::prop::SysFn::Fell)),
                "stable" => Some(quote!(::ratchet_formal::prop::SysFn::Stable)),
                "changed" => {
                    Some(quote!(::ratchet_formal::prop::SysFn::Changed))
                }
                "onehot" => Some(quote!(::ratchet_formal::prop::SysFn::OneHot)),
                "onehot0" => {
                    Some(quote!(::ratchet_formal::prop::SysFn::OneHot0))
                }
                "isunknown" => {
                    Some(quote!(::ratchet_formal::prop::SysFn::IsUnknown))
                }
                _ => None,
            };
            if sysfn_kind.is_some() || fname == "countones" {
                if let Some((leaf, root)) = leaf_path_toks(&sub.toks) {
                    if !self.census.is_empty() && !self.census.contains(&root) {
                        return Err(self.err(format!(
                            "sva!: leaf `{root}` is not in the declared census ({}) — unknown leaf",
                            self.census.join(", ")
                        )));
                    }
                    if let Some(kind) = sysfn_kind {
                        let base = quote!(
                            ::ratchet_formal::prop::Prop::SysFn(
                                #kind,
                                Box::new(
                                    ::ratchet_formal::prop::PropExpr::Leaf(
                                        #leaf.to_string(),
                                    ),
                                ),
                            )
                        );
                        return self.maybe_repetition(base);
                    }
                    // $countones(leaf) [cmp (literal | leaf)]
                    let op = if self.peek_punct('=') || self.peek_punct('!')
                        || self.peek_punct('<') || self.peek_punct('>')
                    {
                        let first = match self.next() {
                            Some(proc_macro2::TokenTree::Punct(p)) => p.as_char(),
                            _ => unreachable!(),
                        };
                        let eq = self.eat_punct('=');
                        match (first, eq) {
                            ('=', true) => "==",
                            ('!', true) => "!=",
                            ('<', true) => "<=",
                            ('<', false) => "<",
                            ('>', true) => ">=",
                            ('>', false) => ">",
                            _ => {
                                return Err(self.trailing_refusal(
                                    "$countones(..) comparison",
                                ))
                            }
                        }
                    } else {
                        "!="
                    };
                    let rhs = if matches!(
                        self.peek(),
                        Some(proc_macro2::TokenTree::Literal(_))
                    ) || self.peek_punct('-')
                    {
                        let v = self.int_lit()?;
                        quote!(::ratchet_formal::prop::PropExpr::Const(#v))
                    } else if matches!(
                        self.peek(),
                        Some(proc_macro2::TokenTree::Ident(_))
                    ) {
                        // Leaf-path RHS: consume ident (.ident|[lit])*
                        let start = self.pos;
                        self.pos += 1;
                        loop {
                            if self.peek_punct('.')
                                && matches!(
                                    self.toks.get(self.pos + 1),
                                    Some(proc_macro2::TokenTree::Ident(_))
                                )
                            {
                                self.pos += 2;
                            } else if matches!(
                                self.peek(),
                                Some(proc_macro2::TokenTree::Group(g))
                                    if g.delimiter()
                                        == proc_macro2::Delimiter::Bracket
                            ) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                        let (leaf, root) =
                            leaf_path_toks(&self.toks[start..self.pos])
                                .ok_or_else(|| {
                                    self.err(
                                        "sva!: bad leaf path after $countones comparison in sva! DSL (named refusal)"
                                            .into(),
                                    )
                                })?;
                        if !self.census.is_empty()
                            && !self.census.contains(&root)
                        {
                            return Err(self.err(format!(
                                "sva!: leaf `{root}` is not in the declared census ({}) — unknown leaf",
                                self.census.join(", ")
                            )));
                        }
                        quote!(::ratchet_formal::prop::PropExpr::Leaf(
                            #leaf.to_string()
                        ))
                    } else {
                        quote!(::ratchet_formal::prop::PropExpr::Const(0))
                    };
                    let base = quote!(
                        ::ratchet_formal::prop::Prop::ArithCmp {
                            lhs: ::ratchet_formal::prop::PropExpr::CountOnes(
                                Box::new(
                                    ::ratchet_formal::prop::PropExpr::Leaf(
                                        #leaf.to_string(),
                                    ),
                                ),
                            ),
                            op: #op,
                            rhs: #rhs,
                        }
                    );
                    return self.maybe_repetition(base);
                }
                // Temporal operand refuses at macro time
                // (the runtime parser would only panic).
                fn temporal_toks(
                    toks: &[proc_macro2::TokenTree],
                ) -> bool {
                    toks.iter().enumerate().any(|(i, t)| match t {
                        proc_macro2::TokenTree::Punct(punct) => {
                            matches!(punct.as_char(), '#' | '@')
                                || (punct.as_char() == '|'
                                    && matches!(
                                        toks.get(i + 1),
                                        Some(
                                            proc_macro2::TokenTree::Punct(
                                                q,
                                            ),
                                        ) if matches!(
                                            q.as_char(),
                                            '-' | '=' | '#'
                                        )
                                    ))
                        }
                        proc_macro2::TokenTree::Ident(id) => {
                            matches!(
                                id.to_string().as_str(),
                                "intersect"
                                    | "throughout"
                                    | "within"
                                    | "until"
                                    | "s_until"
                                    | "until_with"
                                    | "s_until_with"
                                    | "s_eventually"
                                    | "always"
                                    | "s_always"
                                    | "eventually"
                                    | "first_match"
                                    | "triggered"
                                    | "matched"
                                    | "disable"
                                    | "accept_on"
                                    | "reject_on"
                                    | "sync_accept_on"
                                    | "sync_reject_on"
                            )
                        }
                        proc_macro2::TokenTree::Group(g) => {
                            temporal_toks(
                                &g.stream().into_iter().collect::<Vec<_>>(),
                            )
                        }
                        _ => false,
                    })
                }
                if temporal_toks(&sub.toks) {
                    return Err(self.refused(&format!(
                        "${fname} of a temporal sequence (sampled-value functions take an expression operand, not a sequence/property)"
                    )));
                }
                // Non-leaf expression operand: rebuild
                // `$fname(<group>)` and route through the
                // arithmetic-predicate parser (census scan,
                // spec/let/parameter expansion, runtime
                // SysFn/CountOnes construction). $countones
                // here is boolean position (no comparison
                // followed; that routes earlier), so the
                // runtime predicate is `!= 0` via into_prop.
                let mut arith_parser = SvaParser {
                    toks: vec![
                        proc_macro2::TokenTree::Punct(
                            proc_macro2::Punct::new(
                                '$',
                                proc_macro2::Spacing::Alone,
                            ),
                        ),
                        proc_macro2::TokenTree::Ident(
                            proc_macro2::Ident::new(
                                &fname,
                                proc_macro2::Span::call_site(),
                            ),
                        ),
                        proc_macro2::TokenTree::Group(
                            proc_macro2::Group::new(
                                proc_macro2::Delimiter::Parenthesis,
                                group_toks.into_iter().collect(),
                            ),
                        ),
                    ],
                    pos: 0,
                    census: self.census.clone(),
                    sequences: self.sequences.clone(),
                    specs: self.specs.clone(),
                    lets: self.lets.clone(),
                    spec_stack: self.spec_stack.clone(),
                    params: self.params.clone(),
                    clockings: self.clockings.clone(),
                };
                let base = arith_parser.arith_primary(3)?;
                return self.maybe_repetition(base);
            }
            let inner = sub.prop()?;
            if sub.peek().is_some() {
                return Err(sub.trailing_refusal(&format!("${fname}(..) argument")));
            }
            return Ok(match fname.as_str() {
                "past" => match past_enable {
                    Some(en) => quote!(
                        ::ratchet_formal::prop::Prop::past_enabled(
                            #inner, #past_depth, #en
                        )
                    ),
                    None => quote!(
                        ::ratchet_formal::prop::Prop::past_n(
                            #inner, #past_depth
                        )
                    ),
                },
                "sampled" => quote!(
                    ::ratchet_formal::prop::Prop::sampled(#inner)
                ),
                "rose" => quote!(::ratchet_formal::prop::Prop::And(vec![
                    #inner.clone(),
                    ::ratchet_formal::prop::Prop::Not(Box::new(
                        ::ratchet_formal::prop::Prop::Past(Box::new(#inner)),
                    )),
                ])),
                "fell" => quote!(::ratchet_formal::prop::Prop::And(vec![
                    ::ratchet_formal::prop::Prop::Not(Box::new(#inner.clone())),
                    ::ratchet_formal::prop::Prop::Past(Box::new(#inner)),
                ])),
                "stable" => quote!(::ratchet_formal::prop::Prop::Or(vec![
                    ::ratchet_formal::prop::Prop::And(vec![
                        #inner.clone(),
                        ::ratchet_formal::prop::Prop::Past(Box::new(#inner.clone())),
                    ]),
                    ::ratchet_formal::prop::Prop::And(vec![
                        ::ratchet_formal::prop::Prop::Not(Box::new(#inner.clone())),
                        ::ratchet_formal::prop::Prop::Not(Box::new(
                            ::ratchet_formal::prop::Prop::Past(Box::new(#inner)),
                        )),
                    ]),
                ])),
                "changed" => quote!(::ratchet_formal::prop::Prop::Or(vec![
                    ::ratchet_formal::prop::Prop::And(vec![
                        #inner.clone(),
                        ::ratchet_formal::prop::Prop::Not(Box::new(
                            ::ratchet_formal::prop::Prop::Past(Box::new(#inner.clone())),
                        )),
                    ]),
                    ::ratchet_formal::prop::Prop::And(vec![
                        ::ratchet_formal::prop::Prop::Not(Box::new(#inner.clone())),
                        ::ratchet_formal::prop::Prop::Past(Box::new(#inner)),
                    ]),
                ])),
                other => {
                    return Err(self.refused(&format!("${other}")));
                }
            });
        }
        // parenthesized property
        if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g)) if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
        {
            let mut sub = self.group()?;
            sub.census = self.census.clone();
            sub.sequences = self.sequences.clone();
            sub.specs = self.specs.clone();
            sub.lets = self.lets.clone();
            sub.spec_stack = self.spec_stack.clone();
            let inner = sub.prop()?;
            if sub.peek().is_some() {
                return Err(sub.trailing_refusal("parenthesized property"));
            }
            let inner = self.maybe_triggered(inner)?;
            let inner = self.maybe_repetition(inner)?;
            return self.maybe_triggered(inner);
        }
        // integer literal comparison: constant fold (bound
        // variable substituted by a literal in forall/exists)
        if matches!(self.peek(), Some(proc_macro2::TokenTree::Literal(_))) {
            let l = self.int_lit()?;
            if let Some(e) = self.cmp_refusal() {
                return Err(e);
            }
            let op = if self.eat_punct('=') && self.eat_punct('=') {
                "=="
            } else if self.eat_punct('!') && self.eat_punct('=') {
                "!="
            } else if self.eat_punct('<') {
                if self.eat_punct('=') { "<=" } else { "<" }
            } else if self.eat_punct('>') {
                if self.eat_punct('=') { ">=" } else { ">" }
            } else {
                return Err(self.trailing_refusal("literal predicate"));
            };
            let r = self.int_lit()?;
            let v = match op {
                "==" => l == r,
                "!=" => l != r,
                "<" => l < r,
                "<=" => l <= r,
                ">" => l > r,
                _ => l >= r,
            };
            let folded = if v {
                quote!(::ratchet_formal::prop::Prop::And(vec![]))
            } else {
                quote!(::ratchet_formal::prop::Prop::Or(vec![]))
            };
            return self.maybe_repetition(folded);
        }
        // leaf / sequence reference / predicate
        let name = match self.next() {
            Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
            other => {
                return Err(self.err(format!(
                    "sva!: expected predicate in sva! DSL, got {:?} (named refusal)",
                    other.map(|t| t.to_string())
                )))
            }
        };
        if let Some(e) = self.keyword_refusal(&name) {
            return Err(e);
        }
        if name == "true" || name == "false" {
            let folded = if name == "true" {
                quote!(::ratchet_formal::prop::Prop::And(vec![]))
            } else {
                quote!(::ratchet_formal::prop::Prop::Or(vec![]))
            };
            return self.maybe_repetition(folded);
        }
        // Tier 2 bounded quantification:
        // forall(i, lo..hi, pred) / exists(i, lo..hi, pred),
        // unrolled at macro time over constant-expression bounds.
        if (name == "forall" || name == "exists")
            && matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
        {
            return self.expand_sva_quantifier(&name);
        }
        // Tier 1 spec call: name(args) with name declared by
        // an in-block `spec` declaration. Expand by token
        // substitution and parse the result as a property.
        if self.specs.contains_key(&name)
            && matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
        {
            return self.expand_sva_spec(&name);
        }
        // Sequence/property instance with actuals:
        // expand by formal substitution. Any other
        // call form refuses by name.
        if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
            if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
        {
            if self.sequences.contains_key(&name) || self.lets.contains_key(&name) {
                let arg_toks: Vec<proc_macro2::TokenTree> = match self.next() {
                    Some(proc_macro2::TokenTree::Group(g)) => {
                        g.stream().into_iter().collect()
                    }
                    _ => unreachable!(),
                };
                let actuals = if arg_toks.is_empty() {
                    Vec::new()
                } else {
                    Self::split_commas(&arg_toks)
                };
                let inner = if self.lets.contains_key(&name) {
                    self.expand_let(&name, Some(actuals))?
                } else {
                    self.expand_decl(&name, Some(actuals))?
                };
                let inner = self.maybe_triggered(inner)?;
                return self.maybe_repetition(inner);
            }
            return Err(self.refused(&format!(
                "function call / undeclared property instance `{name}(..)` (only in-block spec/let/function calls, forall/exists, and declared sequence/property instances)"
            )));
        }
        // field path a.b.c, with Tier 2 family index a[0].b
        // (bracket group holding an integer literal; `[*n]`
        // repetition brackets are left for maybe_repetition).
        let mut leaf = name.clone();
        loop {
            if self.peek_punct('.') {
                // Sequence methods on a bare leaf refuse by
                // name; they were silently read as field
                // leaves (`req.matched`) before 2026-12-27.
                if let Some(proc_macro2::TokenTree::Ident(m)) =
                    self.toks.get(self.pos + 1)
                {
                    match m.to_string().as_str() {
                        "ended" => {
                            return Err(self.refused(
                                ".ended sequence method (pre-2009; use .triggered)",
                            ))
                        }
                        "matched" => {
                            return Err(self.refused(
                                ".matched on a bare leaf (use (leaf).matched or a named sequence; .matched is multi-clock authoring, native-SVA only)",
                            ))
                        }
                        "triggered" => {
                            return Err(self.refused(
                                ".triggered on a bare leaf (use (leaf).triggered or a named sequence)",
                            ))
                        }
                        _ => {}
                    }
                }
                self.pos += 1;
                match self.next() {
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        leaf = format!("{leaf}.{}", id);
                    }
                    _ => {
                        return Err(self.err(
                            "sva!: bad field path in sva! DSL (named refusal)"
                                .into(),
                        ))
                    }
                }
            } else if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket
                    && !matches!(g.stream().into_iter().next(),
                        Some(proc_macro2::TokenTree::Punct(punct))
                            if matches!(punct.as_char(), '*' | '-' | '=' | '+')))
            {
                // Bracket after a leaf: const family index
                // a[0] only. Part/indexed-part selects and
                // variable indices
                // refuse by name. (a[3] is the family index,
                // not an IEEE bit select; guide states it.)
                let inner: Vec<proc_macro2::TokenTree> = match self.peek() {
                    Some(proc_macro2::TokenTree::Group(g)) => {
                        g.stream().into_iter().collect()
                    }
                    _ => unreachable!(),
                };
                let has_colon = inner.iter().any(|t| {
                    matches!(t, proc_macro2::TokenTree::Punct(punct)
                        if punct.as_char() == ':')
                });
                let has_plus_colon = inner.windows(2).any(|w| {
                    matches!(&w[0], proc_macro2::TokenTree::Punct(a) if a.as_char() == '+')
                        && matches!(&w[1], proc_macro2::TokenTree::Punct(b) if b.as_char() == ':')
                });
                let has_minus_colon = inner.windows(2).any(|w| {
                    matches!(&w[0], proc_macro2::TokenTree::Punct(a) if a.as_char() == '-')
                        && matches!(&w[1], proc_macro2::TokenTree::Punct(b) if b.as_char() == ':')
                });
                if has_plus_colon || has_minus_colon {
                    return Err(self.refused(
                        "indexed part select x[i +: w] / x[i -: w]",
                    ));
                }
                if has_colon {
                    return Err(self.refused("part select x[hi:lo]"));
                }
                if inner.len() == 1
                    && matches!(inner.first(),
                        Some(proc_macro2::TokenTree::Ident(id))
                            if !self.params.contains_key(&id.to_string()))
                {
                    return Err(self.refused(
                        "variable index x[i] (const family index a[<const-expr>] only; use forall for families)",
                    ));
                }
                let mut sub = match self.next() {
                    Some(proc_macro2::TokenTree::Group(g)) => SvaParser {
                        toks: g.stream().into_iter().collect(),
                        pos: 0,
                        census: self.census.clone(),
                        sequences: self.sequences.clone(),
                        specs: self.specs.clone(),
                        lets: self.lets.clone(),
                        spec_stack: self.spec_stack.clone(),
                        params: self.params.clone(),
                        clockings: self.clockings.clone(),
                    },
                    _ => unreachable!(),
                };
                let k = sub.bound_expr()?;
                if sub.peek().is_some() || k < 0 {
                    return Err(self.err(format!(
                        "sva!: bad family index [{k}] (named refusal)"
                    )));
                }
                leaf = format!("{leaf}[{k}]");
            } else {
                break;
            }
        }
        // sequence/property reference (no comparison
        // following): bare form needs every formal
        // defaulted.
        if leaf == name && self.sequences.contains_key(&name) {
            let inner = self.expand_decl(&name, None)?;
            return self.maybe_repetition(inner);
        }
        if leaf == name && self.lets.contains_key(&name) {
            let inner = self.expand_let(&name, None)?;
            return self.maybe_repetition(inner);
        }
        // census validation (root ident)
        if !self.census.is_empty() && !self.census.contains(&name) {
            return Err(self.err(format!(
                "sva!: leaf `{name}` is not in the declared census ({}) — unknown leaf",
                self.census.join(", ")
            )));
        }
        // comparison?
        if let Some(e) = self.cmp_refusal() {
            return Err(e);
        }
        let op = if self.eat_punct('=') {
            if self.eat_punct('=') {
                Some("==")
            } else {
                return Err(self.refused(
                    "assignment / match-item capture in a predicate (use == for comparison)",
                ));
            }
        } else if self.peek_punct('!') {
            let save = self.pos;
            self.pos += 1;
            if self.eat_punct('=') {
                Some("!=")
            } else {
                self.pos = save;
                None
            }
        } else if self.eat_punct('<') {
            if self.eat_punct('=') {
                Some("<=")
            } else {
                Some("<")
            }
        } else if self.eat_punct('>') {
            if self.eat_punct('=') {
                Some(">=")
            } else {
                Some(">")
            }
        } else {
            None
        };
        let base = match op {
            Some(op) => {
                let v = self.int_lit()?;
                quote!(::ratchet_formal::prop::Prop::cmp(#leaf, #op, #v))
            }
            None => quote!(::ratchet_formal::prop::Prop::leaf(#leaf)),
        };
        self.maybe_repetition(base)
    }

    /// Tier 2 arithmetic predicate scan: at the current
    /// position, is there an arithmetic comparison
    /// (`hist == count`, `room(count, cap) >= 1`,
    /// `count / 2 == q`, `d != 0 && x / d == q`)? Returns
    /// the end position of the tokens to collect. A chain
    /// containing division is collected whole so the
    /// syntactic nonzero guard stays in the same predicate;
    /// otherwise collection stops at the first `&&`/`||`
    /// so boolean precedence is unchanged. Leaf-vs-literal
    /// comparisons and bare leaves keep the existing paths.
    fn scan_arith(&self) -> Option<usize> {
        fn punct_at(toks: &[proc_macro2::TokenTree], i: usize) -> Option<char> {
            match toks.get(i) {
                Some(proc_macro2::TokenTree::Punct(p)) => Some(p.as_char()),
                _ => None,
            }
        }
        fn group_has_div(g: &proc_macro2::Group) -> bool {
            g.stream().into_iter().any(|t| match t {
                proc_macro2::TokenTree::Punct(p) => p.as_char() == '/' || p.as_char() == '%',
                proc_macro2::TokenTree::Group(inner) => group_has_div(&inner),
                _ => false,
            })
        }
        // SV expression breadth inside a parenthesized
        // group: `(count & mask) == 1`, `(req ? a : b)`.
        // A group carrying temporal syntax (`##`, sequence
        // operators) is a sequence, not an expression.
        fn group_has_expr(g: &proc_macro2::Group) -> bool {
            let mut has = false;
            let toks: Vec<_> = g.stream().into_iter().collect();
            // Shift operators inside the group.
            if toks.windows(2).any(|w| {
                matches!(
                    (&w[0], &w[1]),
                    (
                        proc_macro2::TokenTree::Punct(a),
                        proc_macro2::TokenTree::Punct(b)
                    ) if a.as_char() == b.as_char()
                        && matches!(a.as_char(), '<' | '>')
                )
            }) {
                has = true;
            }
            for t in toks {
                match t {
                    proc_macro2::TokenTree::Punct(p) => match p.as_char() {
                        '#' | '@' => return false,
                        '~' | '?' | '^' | '\'' | '+' | '*' | '/' | '%' => {
                            has = true
                        }
                        '&' | '|' => has = true,
                        _ => {}
                    },
                    proc_macro2::TokenTree::Ident(id) => {
                        if matches!(
                            id.to_string().as_str(),
                            "intersect"
                                | "throughout"
                                | "within"
                                | "until"
                                | "s_until"
                                | "until_with"
                                | "s_until_with"
                                | "s_eventually"
                                | "always"
                                | "first_match"
                        ) {
                            return false;
                        }
                        if id.to_string() == "inside" {
                            has = true;
                        }
                    }
                    proc_macro2::TokenTree::Group(inner) => {
                        if inner.delimiter()
                            == proc_macro2::Delimiter::Brace
                            || group_has_expr(&inner)
                        {
                            has = true;
                        }
                    }
                    _ => {}
                }
            }
            has
        }
        let mut spec_cmp = false;
        if let Some(proc_macro2::TokenTree::Ident(id)) = self.toks.get(self.pos) {
            let idname = id.to_string();
            let call_form = (self.specs.contains_key(&idname)
                || self.lets.contains_key(&idname))
                && matches!(self.toks.get(self.pos + 1),
                    Some(proc_macro2::TokenTree::Group(g))
                        if g.delimiter() == proc_macro2::Delimiter::Parenthesis);
            let bare_let = self.lets.contains_key(&idname) && !call_form;
            let op_at = if call_form {
                punct_at(&self.toks, self.pos + 2)
            } else if bare_let {
                punct_at(&self.toks, self.pos + 1)
            } else {
                None
            };
            if let Some(c) = op_at {
                if matches!(
                    c,
                    '=' | '!' | '<' | '>' | '+' | '-' | '*' | '/' | '%'
                        | '&' | '|' | '^' | '?'
                ) && !(c == '&'
                    && punct_at(&self.toks, self.pos + 2) == Some('&'))
                    && !(c == '|'
                        && matches!(
                            punct_at(&self.toks, self.pos + 2),
                            Some('|') | Some('-') | Some('=')
                        ))
                {
                    spec_cmp = true;
                }
            }
        }
        let mut i = self.pos;
        let mut has_arith = false;
        // Infix property operators end an arithmetic
        // predicate: `count + 1 == 2 and req` collects
        // only the comparison. A bound leaf named like
        // an operator in operand position (previous
        // token an operator) does not end it.
        let infix_boundary = |toks: &[proc_macro2::TokenTree],
                              i: usize,
                              pos: usize|
         -> bool {
            if i == pos {
                return false;
            }
            let name = match &toks[i] {
                proc_macro2::TokenTree::Ident(id) => id.to_string(),
                _ => return false,
            };
            if !matches!(
                name.as_str(),
                "and" | "or" | "implies" | "iff" | "until" | "s_until"
                    | "until_with" | "s_until_with" | "intersect"
                    | "throughout" | "within" | "else" | "endcase"
            ) {
                return false;
            }
            matches!(
                &toks[i - 1],
                proc_macro2::TokenTree::Ident(_)
                    | proc_macro2::TokenTree::Literal(_)
                    | proc_macro2::TokenTree::Group(_)
            )
        };
        fn group_temporal(g: &proc_macro2::Group) -> bool {
            g.stream().into_iter().any(|t| match t {
                proc_macro2::TokenTree::Punct(p) => {
                    matches!(p.as_char(), '#' | '@')
                }
                proc_macro2::TokenTree::Ident(id) => matches!(
                    id.to_string().as_str(),
                    "intersect"
                        | "throughout"
                        | "within"
                        | "until"
                        | "s_until"
                        | "until_with"
                        | "s_until_with"
                        | "s_eventually"
                        | "always"
                        | "first_match"
                ),
                _ => false,
            })
        }
        let mut has_div = false;
        let mut has_ternary = false;
        let mut cmp_nonlit = false;
        let mut bool_boundary: Option<usize> = None;
        while i < self.toks.len() {
            if infix_boundary(&self.toks, i, self.pos) {
                break;
            }
            match &self.toks[i] {
                proc_macro2::TokenTree::Group(g) => {
                    if g.delimiter() == proc_macro2::Delimiter::Brace {
                        // Concatenation / inside set.
                        has_arith = true;
                    } else if g.delimiter() == proc_macro2::Delimiter::Bracket {
                        let inner: Vec<_> =
                            g.stream().into_iter().collect();
                        let first = inner.first();
                        if matches!(first, Some(proc_macro2::TokenTree::Punct(p))
                            if matches!(p.as_char(), '*' | '-' | '=' | '+'))
                        {
                            // Repetition bracket: the
                            // predicate ends before it.
                            break;
                        }
                        // Select bracket: colon form,
                        // variable index, or a bracket on a
                        // parenthesized/literal base. A lone
                        // const index on a leaf is the
                        // family index, not a select.
                        let has_colon = inner.iter().any(|t| {
                            matches!(t, proc_macro2::TokenTree::Punct(p)
                                if p.as_char() == ':')
                        });
                        let const_index = {
                            let mut sub = SvaParser {
                                toks: inner.clone(),
                                pos: 0,
                                census: self.census.clone(),
                                sequences: self.sequences.clone(),
                                specs: self.specs.clone(),
                                lets: self.lets.clone(),
                                spec_stack: self.spec_stack.clone(),
                                params: self.params.clone(),
                                clockings: self.clockings.clone(),
                            };
                            sub.bound_expr().is_ok()
                                && sub.peek().is_none()
                        };
                        let prev_is_group = i > self.pos
                            && matches!(
                                &self.toks[i - 1],
                                proc_macro2::TokenTree::Group(_)
                            );
                        if has_colon || !const_index || prev_is_group {
                            has_arith = true;
                        }
                    } else if g.delimiter()
                        == proc_macro2::Delimiter::Parenthesis
                        && group_has_expr(g)
                    {
                        has_arith = true;
                    }
                    if group_has_div(g) {
                        has_div = true;
                        has_arith = true;
                    }
                    i += 1;
                }
                proc_macro2::TokenTree::Punct(p) => {
                    let c = p.as_char();
                    // Bitwise operator after a temporal
                    // group is sequence position, not
                    // expression position: end the scan so
                    // the trailing check refuses by name.
                    if matches!(c, '&' | '|' | '^')
                        && i > self.pos
                        && matches!(
                            &self.toks[i - 1],
                            proc_macro2::TokenTree::Group(g)
                                if group_temporal(g)
                        )
                    {
                        break;
                    }
                    match c {
                        ';' | '#' | ',' | '@' => break,
                        '|' => {
                            if punct_at(&self.toks, i + 1) == Some('|') {
                                if bool_boundary.is_none() {
                                    bool_boundary = Some(i);
                                }
                                i += 2;
                            } else if matches!(
                                punct_at(&self.toks, i + 1),
                                Some('-') | Some('=')
                            ) {
                                // |-> / |=> end the predicate.
                                break;
                            } else {
                                // Bitwise/reduction |.
                                has_arith = true;
                                i += 1;
                            }
                        }
                        '&' => {
                            if punct_at(&self.toks, i + 1) == Some('&') {
                                if bool_boundary.is_none() {
                                    bool_boundary = Some(i);
                                }
                                i += 2;
                            } else {
                                has_arith = true;
                                i += 1;
                            }
                        }
                        '-' if punct_at(&self.toks, i + 1) == Some('>') => break,
                        '+' | '*' | '/' | '%' => {
                            has_arith = true;
                            if c == '/' || c == '%' {
                                has_div = true;
                            }
                            i += 1;
                        }
                        '-' => {
                            if i > self.pos {
                                has_arith = true;
                            }
                            i += 1;
                        }
                        '~' | '^' | '\'' => {
                            has_arith = true;
                            i += 1;
                        }
                        '?' => {
                            has_arith = true;
                            has_ternary = true;
                            i += 1;
                        }
                        '<' | '>' => {
                            if punct_at(&self.toks, i + 1) == Some(c) {
                                // Shift << >> <<< >>>.
                                has_arith = true;
                                i += 2;
                                if punct_at(&self.toks, i) == Some(c) {
                                    i += 1;
                                }
                            } else {
                                let mut j = i + 1;
                                if punct_at(&self.toks, j) == Some('=') {
                                    j += 1;
                                }
                                match self.toks.get(j) {
                                    Some(proc_macro2::TokenTree::Ident(_))
                                    | Some(proc_macro2::TokenTree::Group(_)) => {
                                        cmp_nonlit = true;
                                    }
                                    Some(proc_macro2::TokenTree::Punct(q))
                                        if matches!(
                                            q.as_char(),
                                            '-' | '~' | '&' | '|' | '^' | '\''
                                        ) =>
                                    {
                                        cmp_nonlit = true;
                                    }
                                    _ => {}
                                }
                                i += 1;
                            }
                        }
                        '=' | '!' => {
                            // ===/!==/==?/!=? are arithmetic
                            // predicate operators.
                            if punct_at(&self.toks, i + 1) == Some('=')
                                && matches!(
                                    punct_at(&self.toks, i + 2),
                                    Some('=') | Some('?')
                                )
                            {
                                has_arith = true;
                            }
                            let mut j = i + 1;
                            if punct_at(&self.toks, j) == Some('=') {
                                j += 1;
                            }
                            match self.toks.get(j) {
                                Some(proc_macro2::TokenTree::Ident(_))
                                | Some(proc_macro2::TokenTree::Group(_)) => {
                                    cmp_nonlit = true;
                                }
                                Some(proc_macro2::TokenTree::Punct(q))
                                    if matches!(
                                        q.as_char(),
                                        '-' | '~' | '&' | '|' | '^' | '\''
                                    ) =>
                                {
                                    cmp_nonlit = true;
                                }
                                _ => {}
                            }
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                proc_macro2::TokenTree::Ident(id) => {
                    if id.to_string() == "inside" && i > self.pos {
                        has_arith = true;
                    }
                    if matches!(id.to_string().as_str(), "past" | "sampled")
                        && punct_at(&self.toks, i.wrapping_sub(1)) == Some('$')
                        && i > self.pos
                    {
                        has_arith = true;
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
        if !has_arith && !cmp_nonlit && !spec_cmp {
            return None;
        }
        if has_div || has_ternary {
            // Division guards and ternary branches may
            // carry && / || inside the predicate.
            Some(i)
        } else {
            Some(bool_boundary.unwrap_or(i))
        }
    }

    /// Expand in-block spec calls inside collected arithmetic
    /// tokens (value specs substitute their body; recursion
    /// and depth refuse by name, as in expand_sva_spec).
    fn expand_spec_tokens(
        &self,
        toks: &[proc_macro2::TokenTree],
        stack: &mut Vec<String>,
    ) -> syn::Result<Vec<proc_macro2::TokenTree>> {
        let mut out: Vec<proc_macro2::TokenTree> = Vec::new();
        let mut i = 0;
        let mut prev_dot = false;
        while i < toks.len() {
            match &toks[i] {
                proc_macro2::TokenTree::Ident(id) if !prev_dot => {
                    let name = id.to_string();
                    // Let reference in arithmetic position:
                    // instance `room(2)` / `room(.n(2))` or
                    // bare `total` (all formals defaulted).
                    // Substitute formals, recurse, wrap in
                    // parentheses so precedence is exact.
                    if self.lets.contains_key(&name) {
                        if stack.iter().any(|n| n == &name) {
                            return Err(self.err(format!(
                                "sva!: recursive let `{name}` (expansion cycle {} -> {name}; named refusal)",
                                stack.join(" -> ")
                            )));
                        }
                        if stack.len() >= 16 {
                            return Err(self.err(format!(
                                "sva!: let expansion depth cap 16 exceeded at `{name}` (named refusal)"
                            )));
                        }
                        let decl = self.lets.get(&name).cloned().unwrap();
                        let (actuals, consumed) = match toks.get(i + 1) {
                            Some(proc_macro2::TokenTree::Group(g))
                                if g.delimiter()
                                    == proc_macro2::Delimiter::Parenthesis =>
                            {
                                let arg_toks: Vec<_> =
                                    g.stream().into_iter().collect();
                                let actuals = if arg_toks.is_empty() {
                                    Vec::new()
                                } else {
                                    Self::split_commas(&arg_toks)
                                };
                                (Some(actuals), 2usize)
                            }
                            _ => (None, 1usize),
                        };
                        let args =
                            self.resolve_actuals(&name, &decl, actuals)?;
                        let mut expanded = Vec::new();
                        self.substitute_formals(
                            &name,
                            &decl.body,
                            &decl.formals,
                            &args,
                            &mut expanded,
                        )?;
                        stack.push(name.clone());
                        let expanded =
                            self.expand_spec_tokens(&expanded, stack)?;
                        stack.pop();
                        out.push(proc_macro2::TokenTree::Group(
                            proc_macro2::Group::new(
                                proc_macro2::Delimiter::Parenthesis,
                                expanded.into_iter().collect(),
                            ),
                        ));
                        i += consumed;
                        prev_dot = false;
                        continue;
                    }
                    let is_call = self.specs.contains_key(&name)
                        && matches!(toks.get(i + 1),
                            Some(proc_macro2::TokenTree::Group(g))
                                if g.delimiter() == proc_macro2::Delimiter::Parenthesis);
                    if is_call {
                        if stack.iter().any(|n| n == &name) {
                            return Err(self.err(format!(
                                "sva!: recursive spec `{name}` (expansion cycle {} -> {name}; named refusal)",
                                stack.join(" -> ")
                            )));
                        }
                        if stack.len() >= 16 {
                            return Err(self.err(format!(
                                "sva!: spec expansion depth cap 16 exceeded at `{name}` (named refusal)"
                            )));
                        }
                        let (params, body) = self.specs.get(&name).cloned().unwrap();
                        let arg_toks: Vec<proc_macro2::TokenTree> = match &toks[i + 1] {
                            proc_macro2::TokenTree::Group(g) => {
                                g.stream().into_iter().collect()
                            }
                            _ => unreachable!(),
                        };
                        let mut args: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
                        let mut cur: Vec<proc_macro2::TokenTree> = Vec::new();
                        for t in arg_toks {
                            if matches!(&t, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ',') {
                                args.push(std::mem::take(&mut cur));
                            } else {
                                cur.push(t);
                            }
                        }
                        if !cur.is_empty() || !args.is_empty() {
                            args.push(cur);
                        }
                        if args.len() != params.len() {
                            return Err(self.err(format!(
                                "sva!: spec `{name}` takes {} argument(s), got {} (named refusal)",
                                params.len(),
                                args.len()
                            )));
                        }
                        fn substitute(
                            toks: &[proc_macro2::TokenTree],
                            params: &[String],
                            args: &[Vec<proc_macro2::TokenTree>],
                            out: &mut Vec<proc_macro2::TokenTree>,
                        ) {
                            let mut prev_dot = false;
                            for t in toks {
                                match t {
                                    proc_macro2::TokenTree::Ident(id) if !prev_dot => {
                                        let idname = id.to_string();
                                        if let Some(k) =
                                            params.iter().position(|p| p == &idname)
                                        {
                                            out.push(proc_macro2::TokenTree::Group(
                                                proc_macro2::Group::new(
                                                    proc_macro2::Delimiter::Parenthesis,
                                                    args[k].iter().cloned().collect(),
                                                ),
                                            ));
                                        } else {
                                            out.push(t.clone());
                                        }
                                        prev_dot = false;
                                    }
                                    proc_macro2::TokenTree::Group(g) => {
                                        let inner: Vec<proc_macro2::TokenTree> =
                                            g.stream().into_iter().collect();
                                        let mut sub_out = Vec::new();
                                        substitute(&inner, params, args, &mut sub_out);
                                        out.push(proc_macro2::TokenTree::Group(
                                            proc_macro2::Group::new(
                                                g.delimiter(),
                                                sub_out.into_iter().collect(),
                                            ),
                                        ));
                                        prev_dot = false;
                                    }
                                    proc_macro2::TokenTree::Punct(punct) => {
                                        prev_dot = punct.as_char() == '.';
                                        out.push(t.clone());
                                    }
                                    other => {
                                        prev_dot = false;
                                        out.push(other.clone());
                                    }
                                }
                            }
                        }
                        let mut expanded = Vec::new();
                        substitute(&body, &params, &args, &mut expanded);
                        stack.push(name.clone());
                        let expanded = self.expand_spec_tokens(&expanded, stack)?;
                        stack.pop();
                        out.push(proc_macro2::TokenTree::Group(proc_macro2::Group::new(
                            proc_macro2::Delimiter::Parenthesis,
                            expanded.into_iter().collect(),
                        )));
                        i += 2;
                        prev_dot = false;
                        continue;
                    }
                    out.push(toks[i].clone());
                    prev_dot = false;
                    i += 1;
                }
                proc_macro2::TokenTree::Group(g) => {
                    let inner: Vec<proc_macro2::TokenTree> =
                        g.stream().into_iter().collect();
                    let expanded = self.expand_spec_tokens(&inner, stack)?;
                    out.push(proc_macro2::TokenTree::Group(proc_macro2::Group::new(
                        g.delimiter(),
                        expanded.into_iter().collect(),
                    )));
                    prev_dot = false;
                    i += 1;
                }
                proc_macro2::TokenTree::Punct(punct) => {
                    prev_dot = punct.as_char() == '.';
                    out.push(toks[i].clone());
                    i += 1;
                }
                other => {
                    prev_dot = false;
                    out.push(other.clone());
                    i += 1;
                }
            }
        }
        Ok(out)
    }

    /// Tier 2 arithmetic predicate primary: collect the
    /// comparison tokens, census-validate root leaves,
    /// expand in-block value specs, check division guards
    /// at macro time, and emit a runtime parse through the
    /// formal property parser (same AST/rules as the
    /// attribute surface; in-block specs are untyped, so
    /// arithmetic is unsigned unless a cast spells
    /// signedness, e.g. `(x as i32) / 2`).
    /// Token-level named refusals inside a collected
    /// arithmetic predicate: constructs outside the
    /// expression fragment (function calls, system
    /// functions, malformed sized literals) refuse by
    /// name at macro time; bitwise/shift/ternary/
    /// select/sized-literal and concat/streaming/
    /// inside/case/wildcard forms are in the fragment
    /// (2026-12-27). A pattern literal's x/z
    /// digits are admitted only in a predicate carrying
    /// ==?/!=?/inside (the runtime parser pins the
    /// exact position by name).
    fn check_arith_tokens(
        &self,
        toks: &[proc_macro2::TokenTree],
    ) -> syn::Result<()> {
        self.check_arith_tokens_ctx(toks, false)
    }
    fn check_arith_tokens_ctx(
        &self,
        toks: &[proc_macro2::TokenTree],
        wildcard_ctx: bool,
    ) -> syn::Result<()> {
        fn has_wildcard(toks: &[proc_macro2::TokenTree]) -> bool {
            let punct_at = |i: usize| match toks.get(i) {
                Some(proc_macro2::TokenTree::Punct(p)) => Some(p.as_char()),
                _ => None,
            };
            toks.iter().enumerate().any(|(i, t)| match t {
                proc_macro2::TokenTree::Ident(id) => id.to_string() == "inside",
                proc_macro2::TokenTree::Punct(punct) => {
                    matches!(punct.as_char(), '=' | '!')
                        && punct_at(i + 1) == Some('=')
                        && punct_at(i + 2) == Some('?')
                }
                proc_macro2::TokenTree::Group(g) => {
                    has_wildcard(&g.stream().into_iter().collect::<Vec<_>>())
                }
                _ => false,
            })
        }
        let wildcard_ctx = wildcard_ctx || has_wildcard(toks);
        let punct_at = |i: usize| match toks.get(i) {
            Some(proc_macro2::TokenTree::Punct(p)) => Some(p.as_char()),
            _ => None,
        };
        let mut prev_dot = false;
        let mut prev_quote = false;
        let mut prev_dollar = false;
        for (i, t) in toks.iter().enumerate() {
            match t {
                proc_macro2::TokenTree::Ident(id) => {
                    let name = id.to_string();
                    // $past/$sampled/$countones are the
                    // sampled-value functions allowed in
                    // arithmetic position.
                    let sampled_fn = prev_dollar
                        && matches!(
                            name.as_str(),
                            "past" | "sampled" | "countones" | "rose" | "fell"
                                | "stable" | "changed" | "onehot" | "onehot0"
                                | "isunknown"
                        );
                    prev_dollar = false;
                    // Based-literal specifier (b1010, hff,
                    // sb1111) after a quote is not a leaf.
                    if prev_quote {
                        prev_quote = false;
                        prev_dot = false;
                        continue;
                    }
                    if !prev_dot {
                        let inside_op = name == "inside"
                            && matches!(
                                toks.get(i + 1),
                                Some(proc_macro2::TokenTree::Group(g))
                                    if g.delimiter()
                                        == proc_macro2::Delimiter::Brace
                            );
                        if !inside_op && !sampled_fn {
                            if let Some(e) = self.keyword_refusal(&name) {
                                return Err(e);
                            }
                        }
                        // Function call: ident + paren group,
                        // not an in-block spec (the local
                        // capture lowering __ratchet_past is
                        // generated, never user-spelled).
                        if name != "__ratchet_past"
                            && !sampled_fn
                            && !self.specs.contains_key(&name)
                            && !self.lets.contains_key(&name)
                            && matches!(toks.get(i + 1),
                                Some(proc_macro2::TokenTree::Group(g))
                                    if g.delimiter()
                                        == proc_macro2::Delimiter::Parenthesis)
                        {
                            return Err(self.refused(&format!(
                                "function call `{name}(..)` in a predicate (only in-block spec/let/function calls)"
                            )));
                        }
                    }
                    prev_dot = false;
                }
                proc_macro2::TokenTree::Group(g) => {
                    let inner: Vec<_> = g.stream().into_iter().collect();
                    if g.delimiter() == proc_macro2::Delimiter::Brace {
                        // Streaming concatenation
                        // {>>[slice]{..}}/{<<[slice]{..}}
                        // is in fragment: the slice tokens
                        // (constant expression or simple
                        // type name like `byte`) are not
                        // leaves/keywords; only the operand
                        // list is checked here, the runtime
                        // parser validates the slice.
                        let streaming = matches!(
                            (inner.first(), inner.get(1)),
                            (
                                Some(proc_macro2::TokenTree::Punct(a)),
                                Some(proc_macro2::TokenTree::Punct(b)),
                            ) if a.as_char() == b.as_char()
                                && matches!(a.as_char(), '>' | '<')
                        );
                        if streaming {
                            if let Some(operands) =
                                inner.iter().find_map(|t| match t {
                                    proc_macro2::TokenTree::Group(og)
                                        if og.delimiter()
                                            == proc_macro2::Delimiter::Brace =>
                                    {
                                        Some(
                                            og.stream()
                                                .into_iter()
                                                .collect::<Vec<_>>(),
                                        )
                                    }
                                    _ => None,
                                })
                            {
                                // Operand list as a brace
                                // group so unsized-operand
                                // checks apply inside it.
                                let wrapped = vec![
                                    proc_macro2::TokenTree::Group(
                                        proc_macro2::Group::new(
                                            proc_macro2::Delimiter::Brace,
                                            operands.into_iter().collect(),
                                        ),
                                    ),
                                ];
                                self.check_arith_tokens_ctx(
                                    &wrapped,
                                    wildcard_ctx,
                                )?;
                            }
                            prev_dot = false;
                            prev_quote = false;
                            prev_dollar = false;
                            continue;
                        }
                        // Unsized constant concat operand
                        // refuses at macro time (an inside
                        // set's literal items are fine).
                        let inside_set = i > 0
                            && matches!(
                                &toks[i - 1],
                                proc_macro2::TokenTree::Ident(id)
                                    if id.to_string() == "inside"
                            );
                        if !inside_set {
                            let mut operand: Vec<&proc_macro2::TokenTree> =
                                Vec::new();
                            let mut operands = Vec::new();
                            for t in &inner {
                                if matches!(t, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ',') {
                                    operands.push(std::mem::take(&mut operand));
                                } else {
                                    operand.push(t);
                                }
                            }
                            operands.push(operand);
                            for operand in operands {
                                let bare_literal = match operand.as_slice() {
                                    [proc_macro2::TokenTree::Literal(_)] => {
                                        true
                                    }
                                    [
                                        proc_macro2::TokenTree::Punct(punct),
                                        proc_macro2::TokenTree::Literal(_),
                                    ] => punct.as_char() == '-',
                                    _ => false,
                                };
                                if bare_literal {
                                    return Err(self.refused(
                                        "unsized constant operand in concatenation {..} (IEEE requires sized operands; spell a sized literal)",
                                    ));
                                }
                            }
                        }
                    }
                    // @(posedge clk) clock argument:
                    // posedge/clk are not leaves/keywords.
                    let clock_group = i > 0
                        && matches!(
                            &toks[i - 1],
                            proc_macro2::TokenTree::Punct(punct)
                                if punct.as_char() == '@'
                        );
                    if !clock_group {
                        self.check_arith_tokens_ctx(&inner, wildcard_ctx)?;
                    }
                    prev_dot = false;
                    prev_quote = false;
                    prev_dollar = false;
                }
                proc_macro2::TokenTree::Punct(punct) => {
                    let c = punct.as_char();
                    if c == '\'' {
                        // Sized/unsized based literal:
                        // validate form at macro time so a
                        // malformed literal refuses by name
                        // here, not as a runtime panic.
                        let width_ok = match toks.get(i.wrapping_sub(1)) {
                            Some(proc_macro2::TokenTree::Literal(l))
                                if i > 0 =>
                            {
                                match l.to_string().parse::<i128>() {
                                    Ok(w) => (1..=128).contains(&w),
                                    Err(_) => true,
                                }
                            }
                            _ => true,
                        };
                        if !width_ok {
                            return Err(self.refused(
                                "sized based literal width outside 1..=128",
                            ));
                        }
                        match toks.get(i + 1) {
                            Some(proc_macro2::TokenTree::Ident(id)) => {
                                let spec = id.to_string();
                                let body = spec
                                    .strip_prefix('s')
                                    .or_else(|| spec.strip_prefix('S'))
                                    .unwrap_or(&spec);
                                let mut chars = body.chars();
                                let base = chars.next();
                                let digits: String = chars.collect();
                                if !matches!(
                                    base,
                                    Some('b' | 'B' | 'o' | 'O' | 'd' | 'D' | 'h' | 'H')
                                ) || digits.is_empty()
                                {
                                    return Err(self.refused(
                                        "based literal or cast (use a sized based literal like 4'b1010; casts spell (x as u8))",
                                    ));
                                }
                                if !wildcard_ctx
                                    && digits.chars().any(|ch| {
                                        matches!(ch, 'x' | 'X' | 'z' | 'Z' | '?')
                                    })
                                {
                                    return Err(self.refused(
                                        "sized based literal with x/z digits (4-state; pattern digits belong in ==?/!=?/inside)",
                                    ));
                                }
                            }
                            Some(proc_macro2::TokenTree::Literal(_)) => {
                                return Err(self.refused(
                                    "unbased unsized literal '0/'1 (width is context-filled in IEEE; spell a sized literal)",
                                ));
                            }
                            _ => {
                                return Err(self.refused(
                                    "based literal or cast (use a sized based literal like 4'b1010; casts spell (x as u8))",
                                ));
                            }
                        }
                        prev_quote = true;
                        prev_dot = false;
                        continue;
                    }
                    // $past/$sampled/$countones and the
                    // exact $past clock argument
                    // @(posedge clk) are in fragment; the
                    // runtime parser validates placement.
                    let sampled_dollar = c == '$'
                        && matches!(
                            toks.get(i + 1),
                            Some(proc_macro2::TokenTree::Ident(id))
                                if matches!(
                                    id.to_string().as_str(),
                                    "past" | "sampled" | "countones" | "rose" | "fell"
                                | "stable" | "changed" | "onehot" | "onehot0"
                                | "isunknown"
                                )
                        );
                    let clock_arg = c == '@'
                        && matches!(
                            toks.get(i + 1),
                            Some(proc_macro2::TokenTree::Group(g))
                                if g.delimiter()
                                    == proc_macro2::Delimiter::Parenthesis
                                    && {
                                        let inner: Vec<_> =
                                            g.stream().into_iter().collect();
                                        matches!(
                                            inner.as_slice(),
                                            [
                                                proc_macro2::TokenTree::Ident(a),
                                                proc_macro2::TokenTree::Ident(b),
                                            ] if a.to_string() == "posedge"
                                                && b.to_string() == "clk"
                                        )
                                    }
                        );
                    let construct = match (c, punct_at(i + 1), punct_at(i + 2)) {
                        ('@', _, _) if !clock_arg => Some(
                            "clocking event here (spell a nested clock as a sequence prefix @(posedge sig) seq, e.g. req ##1 @(posedge clk2) grant)",
                        ),
                        ('$', _, _) if !sampled_dollar => Some(
                            "system function/task in an arithmetic predicate",
                        ),
                        _ => None,
                    };
                    prev_dollar = c == '$';
                    if let Some(construct) = construct {
                        return Err(self.refused(construct));
                    }
                    prev_dot = c == '.';
                    prev_quote = false;
                }
                proc_macro2::TokenTree::Literal(l) => {
                    let text = l.to_string();
                    if text.starts_with('"') {
                        return Err(self.refused("string literal"));
                    }
                    prev_dot = false;
                    prev_quote = false;
                    prev_dollar = false;
                }
            }
        }
        Ok(())
    }
    fn arith_primary(&mut self, end: usize) -> syn::Result<TokenStream2> {
        let collected: Vec<proc_macro2::TokenTree> =
            self.toks[self.pos..end].to_vec();
        self.pos = end;
        self.check_arith_tokens(&collected)?;
        if !self.census.is_empty() {
            fn scan(
                toks: &[proc_macro2::TokenTree],
                census: &[String],
                specs: &std::collections::HashMap<
                    String,
                    (Vec<String>, Vec<proc_macro2::TokenTree>),
                >,
                lets: &std::collections::HashMap<String, SvaDecl>,
                params: &std::collections::HashMap<String, i128>,
            ) -> Option<String> {
                let mut prev_dot = false;
                let mut prev_as = false;
                let mut prev_quote = false;
                let mut prev_dollar = false;
                let mut prev_at = false;
                for (idx, t) in toks.iter().enumerate() {
                    match t {
                        proc_macro2::TokenTree::Ident(id) => {
                            let name = id.to_string();
                            if prev_quote {
                                prev_quote = false;
                                prev_dot = false;
                                prev_as = false;
                                continue;
                            }
                            let inside_op = name == "inside"
                                && matches!(
                                    toks.get(idx + 1),
                                    Some(proc_macro2::TokenTree::Group(g))
                                        if g.delimiter()
                                            == proc_macro2::Delimiter::Brace
                                );
                            let sampled_fn = prev_dollar
                                && matches!(
                                    name.as_str(),
                                    "past" | "sampled" | "countones" | "rose" | "fell"
                                | "stable" | "changed" | "onehot" | "onehot0"
                                | "isunknown"
                                );
                            prev_dollar = false;
                            if !prev_dot
                                && !prev_as
                                && !inside_op
                                && !sampled_fn
                                && name != "as"
                                && name != "true"
                                && name != "false"
                                && name != "__ratchet_past"
                                && !specs.contains_key(&name)
                                && !lets.contains_key(&name)
                                && !params.contains_key(&name)
                                && !census.contains(&name)
                            {
                                return Some(name);
                            }
                            prev_as = name == "as";
                            prev_dot = false;
                        }
                        proc_macro2::TokenTree::Group(g) => {
                            // @(posedge clk) clock argument
                            // idents are not census leaves.
                            if !prev_at {
                                let inner: Vec<_> =
                                    g.stream().into_iter().collect();
                                // Streaming concatenation:
                                // slice tokens (constant /
                                // simple type / parameter)
                                // are not leaves; scan only
                                // the operand list.
                                let streaming = g.delimiter()
                                    == proc_macro2::Delimiter::Brace
                                    && matches!(
                                        (inner.first(), inner.get(1)),
                                        (
                                            Some(
                                                proc_macro2::TokenTree::Punct(a),
                                            ),
                                            Some(
                                                proc_macro2::TokenTree::Punct(b),
                                            ),
                                        ) if a.as_char() == b.as_char()
                                            && matches!(
                                                a.as_char(),
                                                '>' | '<'
                                            )
                                    );
                                let scan_toks: Vec<_> = if streaming {
                                    inner
                                        .iter()
                                        .find_map(|t| match t {
                                            proc_macro2::TokenTree::Group(
                                                og,
                                            ) if og.delimiter()
                                                == proc_macro2::Delimiter::Brace =>
                                            {
                                                Some(
                                                    og.stream()
                                                        .into_iter()
                                                        .collect::<Vec<_>>(),
                                                )
                                            }
                                            _ => None,
                                        })
                                        .unwrap_or_default()
                                } else {
                                    inner
                                };
                                if let Some(bad) =
scan(&scan_toks, census, specs, lets, params)
                                {
                                    return Some(bad);
                                }
                            }
                            prev_at = false;
                            prev_dot = false;
                            prev_as = false;
                            prev_dollar = false;
                        }
                        proc_macro2::TokenTree::Punct(punct) => {
                            prev_dot = punct.as_char() == '.';
                            prev_quote = punct.as_char() == '\'';
                            prev_as = false;
                            prev_dollar = punct.as_char() == '$';
                            prev_at = punct.as_char() == '@';
                        }
                        _ => {
                            prev_dot = false;
                            prev_as = false;
                            prev_quote = false;
                        }
                    }
                }
                None
            }
            if let Some(bad) =
                scan(&collected, &self.census, &self.specs, &self.lets, &self.params)
            {
                return Err(self.err(format!(
                    "sva!: leaf `{bad}` is not in the declared census ({}) — unknown leaf",
                    self.census.join(", ")
                )));
            }
        }
        let mut stack = self.spec_stack.clone();
        let expanded = self.expand_spec_tokens(&collected, &mut stack)?;
        // In-block parameters substitute their value so
        // select / replication bounds spelled with a
        // parameter fold in the runtime parser.
        let expanded = {
            fn subst(
                toks: &[proc_macro2::TokenTree],
                params: &std::collections::HashMap<String, i128>,
                out: &mut Vec<proc_macro2::TokenTree>,
            ) {
                let mut prev_dot = false;
                let mut prev_quote = false;
                for t in toks {
                    match t {
                        proc_macro2::TokenTree::Ident(id)
                            if !prev_dot && !prev_quote =>
                        {
                            match params.get(&id.to_string()) {
                                Some(v) => out.push(
                                    proc_macro2::TokenTree::Literal(
                                        proc_macro2::Literal::i128_unsuffixed(
                                            *v,
                                        ),
                                    ),
                                ),
                                None => out.push(t.clone()),
                            }
                            prev_dot = false;
                            prev_quote = false;
                        }
                        proc_macro2::TokenTree::Group(g) => {
                            let inner: Vec<_> =
                                g.stream().into_iter().collect();
                            let mut sub_out = Vec::new();
                            subst(&inner, params, &mut sub_out);
                            out.push(proc_macro2::TokenTree::Group(
                                proc_macro2::Group::new(
                                    g.delimiter(),
                                    sub_out.into_iter().collect(),
                                ),
                            ));
                            prev_dot = false;
                            prev_quote = false;
                        }
                        proc_macro2::TokenTree::Punct(punct) => {
                            prev_dot = punct.as_char() == '.';
                            prev_quote = punct.as_char() == '\'';
                            out.push(t.clone());
                        }
                        other => {
                            prev_dot = false;
                            prev_quote = false;
                            out.push(other.clone());
                        }
                    }
                }
            }
            let mut out = Vec::new();
            subst(&expanded, &self.params, &mut out);
            out
        };
        // Pattern ? digits tokenize as separate puncts
        // (`4'b10??` -> 4 ' b10 ? ?); in a wildcard
        // predicate join them back onto the based
        // literal so the runtime lexer reads one
        // pattern. A ternary ? in the same predicate
        // after a based literal would join too and
        // refuse by name there (named boundary).
        let text = {
            fn has_wildcard(toks: &[proc_macro2::TokenTree]) -> bool {
                let punct_at = |i: usize| match toks.get(i) {
                    Some(proc_macro2::TokenTree::Punct(p)) => {
                        Some(p.as_char())
                    }
                    _ => None,
                };
                toks.iter().enumerate().any(|(i, t)| match t {
                    proc_macro2::TokenTree::Ident(id) => {
                        id.to_string() == "inside"
                    }
                    proc_macro2::TokenTree::Punct(punct) => {
                        matches!(punct.as_char(), '=' | '!')
                            && punct_at(i + 1) == Some('=')
                            && punct_at(i + 2) == Some('?')
                    }
                    proc_macro2::TokenTree::Group(g) => has_wildcard(
                        &g.stream().into_iter().collect::<Vec<_>>(),
                    ),
                    _ => false,
                })
            }
            fn render(
                toks: &[proc_macro2::TokenTree],
                wildcard: bool,
            ) -> String {
                let mut out = String::new();
                let mut prev_quote = false;
                let mut prev_pattern = false;
                for t in toks {
                    match t {
                        proc_macro2::TokenTree::Group(g) => {
                            let (open, close) = match g.delimiter() {
                                proc_macro2::Delimiter::Parenthesis => {
                                    ("(", ")")
                                }
                                proc_macro2::Delimiter::Brace => {
                                    ("{", "}")
                                }
                                proc_macro2::Delimiter::Bracket => {
                                    ("[", "]")
                                }
                                proc_macro2::Delimiter::None => ("", ""),
                            };
                            out.push_str(open);
                            out.push_str(&render(
                                &g.stream().into_iter().collect::<Vec<_>>(),
                                wildcard,
                            ));
                            out.push_str(close);
                            out.push(' ');
                            prev_quote = false;
                            prev_pattern = false;
                        }
                        proc_macro2::TokenTree::Punct(punct)
                            if wildcard
                                && punct.as_char() == '?'
                                && prev_pattern =>
                        {
                            out.push('?');
                        }
                        proc_macro2::TokenTree::Ident(id) if prev_quote => {
                            out.push_str(&id.to_string());
                            prev_pattern = true;
                            prev_quote = false;
                        }
                        other => {
                            out.push_str(&other.to_string());
                            // No space after punctuation:
                            // joint operators (==, &&, <<)
                            // must stay joint for the
                            // runtime lexer.
                            if !matches!(
                                other,
                                proc_macro2::TokenTree::Punct(_)
                            ) {
                                out.push(' ');
                            }
                            prev_quote = matches!(
                                other,
                                proc_macro2::TokenTree::Punct(punct)
                                    if punct.as_char() == '\''
                            );
                            if !prev_quote {
                                prev_pattern = false;
                            }
                        }
                    }
                }
                out
            }
            render(&expanded, has_wildcard(&expanded))
        };
        check_sva_division_guards(&text).map_err(|e| self.err(e))?;
        let base = quote!({
            match ::ratchet_formal::prop::parse_prop_str(
                #text,
                &::ratchet_formal::spec::SpecRegistry::default(),
            ) {
                Ok(p) => p,
                Err(e) => panic!("sva! arithmetic predicate refused: {e}"),
            }
        });
        self.maybe_repetition(base)
    }


    /// Pure helper function type: (signed, width), or
    /// None for an untyped formal (actual substitutes
    /// as-is, like an in-block spec parameter).
    /// Parse an SV data type at `toks[i..]`: bit/logic/
    /// reg/wire [signed|unsigned] [[hi:lo]], byte,
    /// shortint, int/integer, longint, time, each with
    /// optional signed/unsigned. Returns (type, tokens
    /// consumed), or None when no type starts there.
    fn fn_type_at(
        &self,
        toks: &[proc_macro2::TokenTree],
        i: usize,
        ctx: &str,
    ) -> syn::Result<Option<(Option<(bool, u32)>, usize)>> {
        let ident_at = |j: usize| match toks.get(j) {
            Some(proc_macro2::TokenTree::Ident(id)) => Some(id.to_string()),
            _ => None,
        };
        let mut j = i;
        if ident_at(j).as_deref() == Some("var") {
            j += 1;
        }
        let base = match ident_at(j).as_deref() {
            Some("bit") | Some("logic") | Some("reg") | Some("wire") => {
                Some((false, 1u32, true))
            }
            Some("byte") => Some((true, 8, false)),
            Some("shortint") => Some((true, 16, false)),
            Some("int") | Some("integer") => Some((true, 32, false)),
            Some("longint") => Some((true, 64, false)),
            Some("time") => Some((false, 64, false)),
            Some("signed") | Some("unsigned") => Some((false, 1, true)),
            Some("void") => {
                return Err(self.refused(&format!(
                    "void {ctx} (a pure helper function returns a value)"
                )))
            }
            Some(
                kw @ ("enum" | "struct" | "union" | "string" | "event"
                | "real" | "shortreal" | "chandle" | "process"),
            ) => {
                return Err(self.refused(&format!(
                    "{kw} {ctx} type (pure helper types are bit/logic/byte/shortint/int/longint/time, optionally packed)"
                )))
            }
            _ => None,
        };
        let Some((mut signed, mut width, packable)) = base else {
            return Ok(None);
        };
        // `signed`/`unsigned` as the whole type is a
        // 1-bit logic with that signedness; after a base
        // type it overrides the default signedness.
        if matches!(ident_at(j).as_deref(), Some("signed") | Some("unsigned")) {
            signed = ident_at(j).as_deref() == Some("signed");
            j += 1;
        } else {
            j += 1;
            match ident_at(j).as_deref() {
                Some("signed") => {
                    signed = true;
                    j += 1;
                }
                Some("unsigned") => {
                    signed = false;
                    j += 1;
                }
                _ => {}
            }
        }
        if matches!(toks.get(j), Some(proc_macro2::TokenTree::Group(g))
            if g.delimiter() == proc_macro2::Delimiter::Bracket)
        {
            if !packable {
                return Err(self.refused(&format!(
                    "packed-dimension {ctx} type (packed dimensions spell on bit/logic/reg/wire)"
                )));
            }
            let inner: Vec<_> = match &toks[j] {
                proc_macro2::TokenTree::Group(g) => {
                    g.stream().into_iter().collect()
                }
                _ => unreachable!(),
            };
            let colon = inner.iter().position(|t| {
                matches!(t, proc_macro2::TokenTree::Punct(punct)
                    if punct.as_char() == ':')
            });
            let Some(colon) = colon else {
                return Err(self.refused(&format!(
                    "unpacked-dimension {ctx} type (packed dimensions spell [hi:lo])"
                )));
            };
            let eval = |part: &[proc_macro2::TokenTree]| -> syn::Result<i128> {
                let mut sub = SvaParser {
                    toks: part.to_vec(),
                    pos: 0,
                    census: self.census.clone(),
                    sequences: self.sequences.clone(),
                    specs: self.specs.clone(),
                    lets: self.lets.clone(),
                    spec_stack: self.spec_stack.clone(),
                    params: self.params.clone(),
                    clockings: self.clockings.clone(),
                };
                let v = sub.bound_expr()?;
                if sub.peek().is_some() {
                    return Err(sub.trailing_refusal("packed dimension bound"));
                }
                Ok(v)
            };
            let hi = eval(&inner[..colon])?;
            let lo = eval(&inner[colon + 1..])?;
            let w = (hi - lo).abs() + 1;
            if !(1..=128).contains(&w) {
                return Err(self.refused(&format!(
                    "packed {ctx} width {w} outside 1..=128"
                )));
            }
            width = w as u32;
            j += 1;
        }
        if signed && !matches!(width, 8 | 16 | 32 | 64 | 128) {
            return Err(self.refused(&format!(
                "signed {ctx} width {width} (signed pure-helper widths are 8/16/32/64/128; spell an unsigned packed type or a cast in the body)"
            )));
        }
        Ok(Some((Some((signed, width)), j - i)))
    }

    /// Wrap an expression in the assignment-context
    /// truncation/signedness of a pure-helper type:
    /// a cast for castable widths, a sized mask for
    /// other unsigned widths. Untyped = parenthesized.
    fn fn_wrap(
        expr: &[proc_macro2::TokenTree],
        ty: Option<(bool, u32)>,
    ) -> Vec<proc_macro2::TokenTree> {
        use proc_macro2::{Delimiter, Group, Ident, Literal, Punct, Spacing};
        let group = |toks: Vec<proc_macro2::TokenTree>| {
            proc_macro2::TokenTree::Group(Group::new(
                Delimiter::Parenthesis,
                toks.into_iter().collect(),
            ))
        };
        let inner = group(expr.to_vec());
        let Some((signed, width)) = ty else {
            return vec![inner];
        };
        let cast = match (signed, width) {
            (true, 8) => Some("i8"),
            (true, 16) => Some("i16"),
            (true, 32) => Some("i32"),
            (true, 64) => Some("i64"),
            (true, 128) => Some("i128"),
            (false, 8) => Some("u8"),
            (false, 16) => Some("u16"),
            (false, 32) => Some("u32"),
            (false, 64) => Some("u64"),
            (false, 128) => Some("u128"),
            _ => None,
        };
        if let Some(cast) = cast {
            return vec![group(vec![
                inner,
                proc_macro2::TokenTree::Ident(Ident::new(
                    "as",
                    proc_macro2::Span::call_site(),
                )),
                proc_macro2::TokenTree::Ident(Ident::new(
                    cast,
                    proc_macro2::Span::call_site(),
                )),
            ])];
        }
        // Unsigned non-cast width: mask to the width
        // (the sized literal puts the expression in a
        // width-`width` context).
        let mask: u128 = if width >= 128 {
            u128::MAX
        } else {
            (1u128 << width) - 1
        };
        vec![group(vec![
            inner,
            proc_macro2::TokenTree::Punct(Punct::new('&', Spacing::Alone)),
            proc_macro2::TokenTree::Literal(Literal::u32_unsuffixed(width)),
            proc_macro2::TokenTree::Punct(Punct::new('\'', Spacing::Alone)),
            proc_macro2::TokenTree::Ident(Ident::new(
                &format!("h{mask:x}"),
                proc_macro2::Span::call_site(),
            )),
        ])]
    }

    /// Substitute pure-helper local variables (each
    /// stored already type-wrapped) into an expression.
    fn fn_subst_locals(
        toks: &[proc_macro2::TokenTree],
        locals: &std::collections::HashMap<
            String,
            (Option<(bool, u32)>, Vec<proc_macro2::TokenTree>),
        >,
    ) -> Vec<proc_macro2::TokenTree> {
        let mut out = Vec::new();
        let mut prev_dot = false;
        for t in toks {
            match t {
                proc_macro2::TokenTree::Ident(id) if !prev_dot => {
                    let name = id.to_string();
                    if let Some((_, expr)) = locals.get(&name) {
                        out.push(proc_macro2::TokenTree::Group(
                            proc_macro2::Group::new(
                                proc_macro2::Delimiter::Parenthesis,
                                expr.iter().cloned().collect(),
                            ),
                        ));
                    } else {
                        out.push(t.clone());
                    }
                    prev_dot = false;
                }
                proc_macro2::TokenTree::Group(g) => {
                    let inner: Vec<_> =
                        g.stream().into_iter().collect();
                    let sub = Self::fn_subst_locals(&inner, locals);
                    out.push(proc_macro2::TokenTree::Group(
                        proc_macro2::Group::new(
                            g.delimiter(),
                            sub.into_iter().collect(),
                        ),
                    ));
                    prev_dot = false;
                }
                proc_macro2::TokenTree::Punct(punct) => {
                    prev_dot = punct.as_char() == '.';
                    out.push(t.clone());
                }
                other => {
                    prev_dot = false;
                    out.push(other.clone());
                }
            }
        }
        out
    }

    /// Wrap typed formal occurrences in the assignment
    /// context of their declared type, so the actual
    /// substituted at a call truncates as IEEE input
    /// assignment does.
    fn fn_wrap_formals(
        toks: &[proc_macro2::TokenTree],
        formals: &[(String, Option<(bool, u32)>)],
    ) -> Vec<proc_macro2::TokenTree> {
        let mut out = Vec::new();
        let mut prev_dot = false;
        for t in toks {
            match t {
                proc_macro2::TokenTree::Ident(id) if !prev_dot => {
                    let name = id.to_string();
                    match formals.iter().find(|(n, _)| n == &name) {
                        Some((_, ty)) if ty.is_some() => {
                            out.extend(Self::fn_wrap(
                                std::slice::from_ref(t),
                                *ty,
                            ));
                        }
                        _ => out.push(t.clone()),
                    }
                    prev_dot = false;
                }
                proc_macro2::TokenTree::Group(g) => {
                    let inner: Vec<_> =
                        g.stream().into_iter().collect();
                    let sub = Self::fn_wrap_formals(&inner, formals);
                    out.push(proc_macro2::TokenTree::Group(
                        proc_macro2::Group::new(
                            g.delimiter(),
                            sub.into_iter().collect(),
                        ),
                    ));
                    prev_dot = false;
                }
                proc_macro2::TokenTree::Punct(punct) => {
                    prev_dot = punct.as_char() == '.';
                    out.push(t.clone());
                }
                other => {
                    prev_dot = false;
                    out.push(other.clone());
                }
            }
        }
        out
    }

    /// Validate a pure-helper body expression: inputs
    /// only through formals (no global leaf reads),
    /// calls only to earlier in-block spec/function
    /// declarations, no timing/temporal/statement
    /// constructs. Everything outside refuses by name.
    fn fn_check_expr(
        &self,
        fname: &str,
        toks: &[proc_macro2::TokenTree],
        formals: &[(String, Option<(bool, u32)>)],
        locals: &std::collections::HashMap<
            String,
            (Option<(bool, u32)>, Vec<proc_macro2::TokenTree>),
        >,
    ) -> syn::Result<()> {
        let mut prev_dot = false;
        let mut prev_dollar = false;
        let mut prev_quote = false;
        let mut prev_as = false;
        for (i, t) in toks.iter().enumerate() {
            match t {
                proc_macro2::TokenTree::Ident(id) => {
                    let name = id.to_string();
                    let sampled = prev_dollar
                        && matches!(
                            name.as_str(),
                            "past" | "sampled" | "rose" | "fell"
                                | "stable" | "changed" | "onehot"
                                | "onehot0" | "countones" | "isunknown"
                        );
                    if prev_dollar && !sampled {
                        return Err(self.refused(&format!(
                            "system function/task `${name}` in pure helper function `{fname}` (sampled-value functions only)"
                        )));
                    }
                    if !prev_dot && !prev_quote && !prev_as && !sampled {
                        if matches!(
                            name.as_str(),
                            "if" | "case" | "for" | "while" | "repeat"
                                | "forever" | "do" | "begin" | "end"
                                | "fork" | "join" | "wait" | "return"
                                | "function" | "task" | "sequence"
                                | "property" | "let" | "checker"
                                | "disable" | "until" | "s_until"
                                | "until_with" | "s_until_with"
                                | "always" | "eventually"
                                | "s_eventually" | "intersect"
                                | "throughout" | "within" | "and"
                                | "or" | "not" | "implies" | "iff"
                                | "nexttime" | "s_nexttime"
                        ) {
                            return Err(self.refused(&format!(
                                "`{name}` in pure helper function `{fname}` body (a pure helper is local declarations, assignments, and one return expression; no statements or temporal operators)"
                            )));
                        }
                        let is_call = matches!(toks.get(i + 1),
                            Some(proc_macro2::TokenTree::Group(g))
                                if g.delimiter()
                                    == proc_macro2::Delimiter::Parenthesis);
                        if is_call {
                            if name == fname {
                                return Err(self.refused(&format!(
                                    "recursive function `{fname}` (pure helper expansion is acyclic; depth cap 16)"
                                )));
                            }
                            if formals.iter().any(|(n, _)| n == &name)
                                || locals.contains_key(&name)
                            {
                                return Err(self.refused(&format!(
                                    "call of formal/local `{name}(..)` in pure helper function `{fname}` (function values are outside)"
                                )));
                            }
                            if !self.specs.contains_key(&name) {
                                return Err(self.refused(&format!(
                                    "undeclared function call `{name}(..)` in pure helper function `{fname}` (declare pure helpers before use)"
                                )));
                            }
                        } else if formals.iter().any(|(n, _)| n == &name)
                            || locals.contains_key(&name)
                            || self.params.contains_key(&name)
                            || matches!(name.as_str(), "inside" | "as" | "true" | "false")
                        {
                            // Bound name.
                        } else if self.census.contains(&name) {
                            return Err(self.refused(&format!(
                                "global leaf read `{name}` in pure helper function `{fname}` (pass it as an argument; sampled values enter through formals)"
                            )));
                        } else {
                            return Err(self.refused(&format!(
                                "undeclared identifier `{name}` in pure helper function `{fname}` (inputs enter through formals; declare locals before use)"
                            )));
                        }
                        // Typed formal/local field access:
                        // scalars have no fields.
                        let typed = formals
                            .iter()
                            .find(|(n, _)| n == &name)
                            .map(|(_, ty)| ty.is_some())
                            .unwrap_or(false)
                            || locals
                                .get(&name)
                                .map(|(ty, _)| ty.is_some())
                                .unwrap_or(false);
                        if typed
                            && matches!(toks.get(i + 1),
                                Some(proc_macro2::TokenTree::Punct(punct))
                                    if punct.as_char() == '.')
                        {
                            return Err(self.refused(&format!(
                                "field access on typed formal/local `{name}` in pure helper function `{fname}` (scalar types only)"
                            )));
                        }
                    }
                    prev_as = name == "as" && !prev_dot;
                    prev_dot = false;
                    prev_dollar = false;
                    prev_quote = false;
                }
                proc_macro2::TokenTree::Group(g) => {
                    let inner: Vec<_> =
                        g.stream().into_iter().collect();
                    self.fn_check_expr(fname, &inner, formals, locals)?;
                    prev_dot = false;
                    prev_dollar = false;
                    prev_quote = false;
                    prev_as = false;
                }
                proc_macro2::TokenTree::Punct(punct) => {
                    let c = punct.as_char();
                    match c {
                        '#' | '@' => {
                            return Err(self.refused(&format!(
                                "timing/temporal `{c}` in pure helper function `{fname}` (functions in assertions consume no time)"
                            )))
                        }
                        '=' => {
                            let prev = if i > 0 {
                                match &toks[i - 1] {
                                    proc_macro2::TokenTree::Punct(p) => {
                                        Some(p.as_char())
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            };
                            let next = match toks.get(i + 1) {
                                Some(proc_macro2::TokenTree::Punct(p)) => {
                                    Some(p.as_char())
                                }
                                _ => None,
                            };
                            if !matches!(prev, Some('=' | '!' | '<' | '>'))
                                && !matches!(next, Some('=' | '?'))
                            {
                                return Err(self.refused(&format!(
                                    "assignment in pure helper function `{fname}` expression (assignments are statements)"
                                )));
                            }
                        }
                        _ => {}
                    }
                    prev_dot = c == '.';
                    prev_dollar = c == '$';
                    prev_quote = c == '\'';
                    prev_as = false;
                }
                proc_macro2::TokenTree::Literal(lit) => {
                    if lit.to_string().starts_with('"') {
                        return Err(self.refused(&format!(
                            "string literal in pure helper function `{fname}`"
                        )));
                    }
                    prev_dot = false;
                    prev_dollar = false;
                    prev_quote = false;
                    prev_as = false;
                }
            }
        }
        Ok(())
    }

    /// Parse pure-helper formals from comma parts:
    /// `[input] [type] name` entries; a bare name
    /// inherits the previous entry's type (IEEE).
    /// output/inout/ref and defaults refuse by name.
    fn fn_formals(
        &self,
        fname: &str,
        parts: &[Vec<proc_macro2::TokenTree>],
        formals: &mut Vec<(String, Option<(bool, u32)>)>,
    ) -> syn::Result<()> {
        let mut prev_ty: Option<Option<(bool, u32)>> = None;
        for part in parts {
            if part.is_empty() {
                return Err(self.err(format!(
                    "sva!: empty formal in function `{fname}(..)` port list (named refusal)"
                )));
            }
            let ident_at = |j: usize| match part.get(j) {
                Some(proc_macro2::TokenTree::Ident(id)) => {
                    Some(id.to_string())
                }
                _ => None,
            };
            let mut i = 0usize;
            match ident_at(0).as_deref() {
                Some("input") => i = 1,
                Some(kw @ ("output" | "inout" | "ref")) => {
                    return Err(self.refused(&format!(
                        "{kw} formal in pure helper function `{fname}` (input formals only; results return by value)"
                    )))
                }
                _ => {}
            }
            let ty = match self.fn_type_at(part, i, "function formal")? {
                Some((ty, consumed)) if ident_at(i + consumed).is_some() => {
                    i += consumed;
                    prev_ty = Some(ty);
                    ty
                }
                _ => prev_ty.unwrap_or(None),
            };
            let name = match ident_at(i) {
                Some(n) => n,
                None => {
                    return Err(self.err(format!(
                        "sva!: formal name expected in function `{fname}(..)` port list (named refusal)"
                    )))
                }
            };
            i += 1;
            if matches!(part.get(i), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket)
            {
                return Err(self.refused(&format!(
                    "unpacked-dimension formal `{name}` in pure helper function `{fname}`"
                )));
            }
            if i < part.len() {
                if matches!(&part[i], proc_macro2::TokenTree::Punct(punct)
                    if punct.as_char() == '=')
                {
                    return Err(self.refused(&format!(
                        "default value for formal `{name}` in pure helper function `{fname}` (pass every argument; defaults are outside)"
                    )));
                }
                return Err(self.trailing_refusal(&format!(
                    "formal `{name}` in function `{fname}(..)` port list"
                )));
            }
            if formals.iter().any(|(n, _)| n == &name)
                || self.specs.contains_key(&name)
                || self.sequences.contains_key(&name)
                || self.params.contains_key(&name)
            {
                return Err(self.err(format!(
                    "sva!: formal `{name}` of function `{fname}` shadows an existing binding (named refusal)"
                )));
            }
            formals.push((name, ty));
        }
        Ok(())
    }

    /// Pure helper function declaration (IEEE 1800
    /// 13.4, restricted): `function [automatic]
    /// [return-type] name [(formals)]; [input decls]
    /// [local decls / assignments] return expr;
    /// endfunction [: name]`. Expansion is the in-block
    /// spec mechanism (token substitution, recursion/
    /// depth refusal), so every route sees the inline
    /// expression; typed formals/locals/return wrap in
    /// their assignment-context truncation. Statements
    /// beyond local decls/assignments/one return, timing,
    /// global leaf reads, output formals, and recursion
    /// refuse by name.
    fn parse_function_decl(&mut self) -> syn::Result<()> {
        self.expect_ident("function")?;
        if self.eat_ident("static") {
            return Err(self.refused(
                "static function (pure helpers are automatic; static state is outside)",
            ));
        }
        self.eat_ident("automatic");
        // Return type, when a name follows it.
        let rest = &self.toks[self.pos..];
        let (ret_ty, consumed) = match self.fn_type_at(rest, 0, "function return")? {
            Some((ty, consumed))
                if matches!(rest.get(consumed),
                    Some(proc_macro2::TokenTree::Ident(_))) =>
            {
                (ty, consumed)
            }
            _ => (Some((false, 1)), 0),
        };
        self.pos += consumed;
        let name = match self.next() {
            Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
            _ => {
                return Err(self.err(
                    "sva!: function name expected in sva! DSL (named refusal)"
                        .into(),
                ))
            }
        };
        if self.specs.contains_key(&name)
            || self.lets.contains_key(&name)
            || self.sequences.contains_key(&name)
            || self.params.contains_key(&name)
            || self.census.contains(&name)
        {
            return Err(self.err(format!(
                "sva!: function `{name}` defined twice or shadows an existing binding (named refusal)"
            )));
        }
        let mut formals: Vec<(String, Option<(bool, u32)>)> = Vec::new();
        let ansi = matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
            if g.delimiter() == proc_macro2::Delimiter::Parenthesis);
        if ansi {
            let arg_toks: Vec<_> = match self.next() {
                Some(proc_macro2::TokenTree::Group(g)) => {
                    g.stream().into_iter().collect()
                }
                _ => unreachable!(),
            };
            if !arg_toks.is_empty() {
                let parts = Self::split_commas(&arg_toks);
                self.fn_formals(&name, &parts, &mut formals)?;
            }
        }
        self.expect_punct(';')?;
        // Body tokens up to endfunction.
        let mut body: Vec<proc_macro2::TokenTree> = Vec::new();
        loop {
            match self.peek().cloned() {
                None => {
                    return Err(self.err(format!(
                        "sva!: function `{name}` declaration (expected endfunction; named refusal)"
                    )))
                }
                Some(proc_macro2::TokenTree::Ident(id))
                    if id.to_string() == "endfunction" =>
                {
                    self.pos += 1;
                    break;
                }
                Some(t) => {
                    body.push(t);
                    self.pos += 1;
                }
            }
        }
        if self.eat_punct(':') {
            match self.next() {
                Some(proc_macro2::TokenTree::Ident(id))
                    if id.to_string() == name => {}
                other => {
                    return Err(self.err(format!(
                        "sva!: endfunction label {:?} does not match function `{name}` (named refusal)",
                        other.map(|t| t.to_string())
                    )))
                }
            }
        }
        // Statements split on top-level semicolons.
        let mut stmts: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
        let mut cur: Vec<proc_macro2::TokenTree> = Vec::new();
        for t in body {
            if matches!(&t, proc_macro2::TokenTree::Punct(punct)
                if punct.as_char() == ';')
            {
                stmts.push(std::mem::take(&mut cur));
            } else {
                cur.push(t);
            }
        }
        if !cur.is_empty() {
            return Err(self.refused(&format!(
                "unterminated statement in pure helper function `{name}` (statements end with `;`)"
            )));
        }
        type Locals = std::collections::HashMap<
            String,
            (Option<(bool, u32)>, Vec<proc_macro2::TokenTree>),
        >;
        let mut locals: Locals = std::collections::HashMap::new();
        let mut ret_expr: Option<Vec<proc_macro2::TokenTree>> = None;
        let mut seen_stmt = false;
        for (idx, stmt) in stmts.iter().enumerate() {
            if stmt.is_empty() {
                continue;
            }
            let first = match stmt.first() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                other => {
                    return Err(self.refused(&format!(
                        "statement starting {:?} in pure helper function `{name}` (local declarations, assignments, and one return only)",
                        other.map(|t| t.to_string())
                    )))
                }
            };
            let last = idx + 1 == stmts.len()
                || stmts[idx + 1..].iter().all(|s| s.is_empty());
            match first.as_str() {
                "input" | "output" | "inout" | "ref" => {
                    if ansi {
                        return Err(self.refused(&format!(
                            "{first} declaration in ANSI pure helper function `{name}` (formals belong in the header)"
                        )));
                    }
                    if seen_stmt {
                        return Err(self.refused(&format!(
                            "{first} declaration after statements in pure helper function `{name}` (input declarations come first)"
                        )));
                    }
                    let parts = Self::split_commas(stmt);
                    self.fn_formals(&name, &parts, &mut formals)?;
                }
                "static" => {
                    return Err(self.refused(&format!(
                        "static local in pure helper function `{name}` (pure helpers carry no state)"
                    )))
                }
                "return" => {
                    if !last {
                        return Err(self.refused(&format!(
                            "statements after return in pure helper function `{name}` (one return, last)"
                        )));
                    }
                    let expr = &stmt[1..];
                    if expr.is_empty() {
                        if ret_expr.is_none() {
                            return Err(self.refused(&format!(
                                "bare return in pure helper function `{name}` with no assigned return value"
                            )));
                        }
                    } else {
                        self.fn_check_expr(&name, expr, &formals, &locals)?;
                        ret_expr =
                            Some(Self::fn_subst_locals(expr, &locals));
                    }
                    seen_stmt = true;
                }
                _ => {
                    // Local declaration: [automatic] type
                    // name [= expr] (, name [= expr])*.
                    let mut start = 0usize;
                    if first == "automatic" {
                        start = 1;
                    }
                    let decl_ty = self.fn_type_at(
                        &stmt[start..],
                        0,
                        "function local",
                    )?;
                    let is_decl = matches!(&decl_ty,
                        Some((_, consumed))
                            if matches!(stmt.get(start + consumed),
                                Some(proc_macro2::TokenTree::Ident(_))));
                    if is_decl {
                        let (ty, consumed) = decl_ty.unwrap();
                        let mut rest = stmt[start + consumed..].to_vec();
                        // First name carries the type;
                        // later names inherit it.
                        loop {
                            let parts = Self::split_commas(&rest);
                            let part = &parts[0];
                            let lname = match part.first() {
                                Some(proc_macro2::TokenTree::Ident(id)) => {
                                    id.to_string()
                                }
                                _ => {
                                    return Err(self.err(format!(
                                        "sva!: local name expected in function `{name}` (named refusal)"
                                    )))
                                }
                            };
                            if locals.contains_key(&lname)
                                || formals.iter().any(|(n, _)| n == &lname)
                                || self.specs.contains_key(&lname)
                                || self.params.contains_key(&lname)
                            {
                                return Err(self.err(format!(
                                    "sva!: local `{lname}` of function `{name}` shadows an existing binding (named refusal)"
                                )));
                            }
                            let mut j = 1usize;
                            if matches!(part.get(j),
                                Some(proc_macro2::TokenTree::Group(g))
                                    if g.delimiter()
                                        == proc_macro2::Delimiter::Bracket)
                            {
                                return Err(self.refused(&format!(
                                    "unpacked-dimension local `{lname}` in pure helper function `{name}`"
                                )));
                            }
                            let init = if j < part.len() {
                                if matches!(&part[j],
                                    proc_macro2::TokenTree::Punct(punct)
                                        if punct.as_char() == '=')
                                    && !matches!(part.get(j + 1),
                                        Some(proc_macro2::TokenTree::Punct(punct))
                                            if punct.as_char() == '=')
                                {
                                    j += 1;
                                    part[j..].to_vec()
                                } else {
                                    return Err(self.trailing_refusal(
                                        &format!(
                                            "local `{lname}` in function `{name}`"
                                        ),
                                    ));
                                }
                            } else {
                                Vec::new()
                            };
                            let value = if init.is_empty() {
                                // Uninitialized local reads
                                // as x in IEEE; the pure
                                // fragment has no x, so it
                                // starts at zero and must be
                                // assigned before use is the
                                // author's contract -- the
                                // zero is named in the guide.
                                vec![proc_macro2::TokenTree::Literal(
                                    proc_macro2::Literal::i64_unsuffixed(0),
                                )]
                            } else {
                                self.fn_check_expr(
                                    &name, &init, &formals, &locals,
                                )?;
                                Self::fn_subst_locals(&init, &locals)
                            };
                            locals.insert(
                                lname,
                                (ty, Self::fn_wrap(&value, ty)),
                            );
                            if parts.len() == 1 {
                                break;
                            }
                            rest = parts[1..]
                                .iter()
                                .flat_map(|p| {
                                    let mut v = vec![
                                        proc_macro2::TokenTree::Punct(
                                            proc_macro2::Punct::new(
                                                ',',
                                                proc_macro2::Spacing::Alone,
                                            ),
                                        ),
                                    ];
                                    v.extend(p.iter().cloned());
                                    v
                                })
                                .collect();
                            // Drop the leading comma: the
                            // next iteration parses a bare
                            // name inheriting the type.
                            rest.remove(0);
                        }
                        seen_stmt = true;
                        continue;
                    }
                    // Assignment to a local or to the
                    // function name (return value), plain
                    // or compound.
                    let is_local = locals.contains_key(&first);
                    if is_local || first == name {
                        let op_at = |j: usize| match stmt.get(j) {
                            Some(proc_macro2::TokenTree::Punct(p)) => {
                                Some(p.as_char())
                            }
                            _ => None,
                        };
                        let (compound, expr_start) =
                            if op_at(1) == Some('=')
                                && op_at(2) != Some('=')
                            {
                                (None, 2)
                            } else if matches!(
                                op_at(1),
                                Some('+' | '-' | '*' | '/' | '%'
                                    | '&' | '|' | '^')
                            ) && op_at(2) == Some('=')
                            {
                                (op_at(1), 3)
                            } else if matches!(op_at(1), Some('<' | '>'))
                                && op_at(2) == op_at(1)
                                && op_at(3) == Some('=')
                            {
                                // <<= / >>= compound shifts
                                // desugar below via two ops.
                                (op_at(1), 4)
                            } else {
                                return Err(self.refused(&format!(
                                    "statement `{first} ..` in pure helper function `{name}` (assignments, local declarations, and one return only)"
                                )));
                            };
                        let expr = &stmt[expr_start..];
                        if expr.is_empty() {
                            return Err(self.refused(&format!(
                                "assignment with no expression in pure helper function `{name}`"
                            )));
                        }
                        self.fn_check_expr(
                            &name, expr, &formals, &locals,
                        )?;
                        let mut value =
                            Self::fn_subst_locals(expr, &locals);
                        if let Some(op) = compound {
                            let cur_val = if is_local {
                                locals[&first].1.clone()
                            } else {
                                ret_expr.clone().unwrap_or_else(|| {
                                    vec![proc_macro2::TokenTree::Literal(
                                        proc_macro2::Literal::i64_unsuffixed(0),
                                    )]
                                })
                            };
                            let mut combined = vec![
                                proc_macro2::TokenTree::Group(
                                    proc_macro2::Group::new(
                                        proc_macro2::Delimiter::Parenthesis,
                                        cur_val.into_iter().collect(),
                                    ),
                                ),
                                proc_macro2::TokenTree::Punct(
                                    proc_macro2::Punct::new(
                                        op,
                                        proc_macro2::Spacing::Alone,
                                    ),
                                ),
                            ];
                            if expr_start == 4 {
                                combined.push(
                                    proc_macro2::TokenTree::Punct(
                                        proc_macro2::Punct::new(
                                            op,
                                            proc_macro2::Spacing::Alone,
                                        ),
                                    ),
                                );
                            }
                            combined.push(proc_macro2::TokenTree::Group(
                                proc_macro2::Group::new(
                                    proc_macro2::Delimiter::Parenthesis,
                                    value.into_iter().collect(),
                                ),
                            ));
                            value = combined;
                        }
                        if is_local {
                            let ty = locals[&first].0;
                            locals.insert(
                                first.clone(),
                                (ty, Self::fn_wrap(&value, ty)),
                            );
                        } else {
                            ret_expr = Some(value);
                        }
                        seen_stmt = true;
                        continue;
                    }
                    return Err(self.refused(&format!(
                        "statement `{first} ..` in pure helper function `{name}` (local declarations, assignments, and one return only; if/case/loops/task calls are outside)"
                    )));
                }
            }
        }
        let Some(ret) = ret_expr else {
            return Err(self.refused(&format!(
                "pure helper function `{name}` with no return value (return expr; or assign to `{name}`)"
            )));
        };
        let body = Self::fn_wrap(
            &Self::fn_wrap_formals(&ret, &formals),
            ret_ty,
        );
        let params: Vec<String> =
            formals.iter().map(|(n, _)| n.clone()).collect();
        self.specs.insert(name, (params, body));
        Ok(())
    }

    /// Split tokens on top-level commas.
    fn split_commas(
        toks: &[proc_macro2::TokenTree],
    ) -> Vec<Vec<proc_macro2::TokenTree>> {
        let mut parts: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
        let mut cur: Vec<proc_macro2::TokenTree> = Vec::new();
        for t in toks {
            if matches!(t, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ',')
            {
                parts.push(std::mem::take(&mut cur));
            } else {
                cur.push(t.clone());
            }
        }
        if !cur.is_empty() || !parts.is_empty() {
            parts.push(cur);
        }
        parts
    }

    /// Parse a formal port list: `[sequence|property|
    /// untyped|<type>] name [= default]` entries.
    /// Directional and `local` formals refuse by name.
    fn parse_formals(
        &self,
        toks: &[proc_macro2::TokenTree],
        decl: &str,
    ) -> syn::Result<Vec<SvaFormal>> {
        let mut formals: Vec<SvaFormal> = Vec::new();
        if toks.is_empty() {
            return Ok(formals);
        }
        for part in Self::split_commas(toks) {
            if part.is_empty() {
                return Err(self.err(format!(
                    "sva!: empty formal in `{decl}(..)` port list (named refusal)"
                )));
            }
            let mut i = 0usize;
            let ident_at = |i: usize| match part.get(i) {
                Some(proc_macro2::TokenTree::Ident(id)) => Some(id.to_string()),
                _ => None,
            };
            if let Some(kw) = ident_at(0) {
                if matches!(kw.as_str(), "input" | "output" | "inout" | "ref") {
                    return Err(self.refused(&format!(
                        "directional formal `{kw}` in `{decl}(..)` (formals are sequence/property/typed/untyped)"
                    )));
                }
                if kw == "local" {
                    return Err(self.refused(&format!(
                        "local formal in `{decl}(..)` (pass-by-reference capture formals are outside; declare a local variable in the body)"
                    )));
                }
            }
            let mut kind: &'static str = "untyped";
            if let Some(kw) = ident_at(0) {
                let k = match kw.as_str() {
                    "sequence" => Some("sequence"),
                    "property" => Some("property"),
                    "untyped" => Some("untyped"),
                    "int" | "integer" | "logic" | "bit" | "reg" | "wire"
                    | "event" | "time" | "var" => Some("data"),
                    _ => None,
                };
                if let Some(k) = k {
                    // A type keyword only counts as a kind
                    // when a formal name follows it.
                    if ident_at(1).is_some() {
                        kind = k;
                        i = 1;
                    }
                }
            }
            // Packed dimensions after a data type refuse.
            if matches!(part.get(i), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket)
            {
                return Err(self.refused(&format!(
                    "packed-dimension formal in `{decl}(..)` (widths come from the census leaf)"
                )));
            }
            let name = match ident_at(i) {
                Some(n) => n,
                None => {
                    return Err(self.err(format!(
                        "sva!: formal name expected in `{decl}(..)` port list (named refusal)"
                    )))
                }
            };
            i += 1;
            if matches!(part.get(i), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket)
            {
                return Err(self.refused(&format!(
                    "unpacked-dimension formal `{name}` in `{decl}(..)`"
                )));
            }
            let default = if i < part.len() {
                if matches!(&part[i], proc_macro2::TokenTree::Punct(punct) if punct.as_char() == '=')
                    && !matches!(part.get(i + 1), Some(proc_macro2::TokenTree::Punct(punct)) if punct.as_char() == '=')
                {
                    let d = part[i + 1..].to_vec();
                    if d.is_empty() {
                        return Err(self.err(format!(
                            "sva!: formal `{name}` default actual missing in `{decl}(..)` (named refusal)"
                        )));
                    }
                    Some(d)
                } else {
                    return Err(self.trailing_refusal(&format!(
                        "formal `{name}` in `{decl}(..)` port list"
                    )));
                }
            } else {
                None
            };
            if formals.iter().any(|f: &SvaFormal| f.name == name) {
                return Err(self.err(format!(
                    "sva!: formal `{name}` declared twice in `{decl}(..)` (named refusal)"
                )));
            }
            formals.push(SvaFormal { name, kind, default });
        }
        Ok(formals)
    }

    /// Lower local-variable captures/uses in a decl body
    /// to `__ratchet_past(expr, delta)` arithmetic.
    /// Variable-length capture/use (2026-12-28): offsets
    /// are symbolic (`var + const`, one var per
    /// variable-length construct), so a capture at a
    /// variable-length match end used a fixed number of
    /// cycles later lowers by delta cancellation
    /// (`(req ##[1:3] ack, x = data) ##1 out == x`,
    /// goto/seq-or ends alike). A use after a bounded
    /// variable delay `##[m:n]` or bounded repetition
    /// `[*m:n]` with a live capture branches the body
    /// into one fixed-offset alternative per length;
    /// alternatives combine with `or` in positive
    /// (existential) position and `and` in negative
    /// position (implication/`implies` antecedent,
    /// parenthesized `not`), grouped by the negative
    /// choices when both occur. Branching under
    /// `first_match`, `always`, `until` antecedent,
    /// `iff`, a repetition/goto operand, or a bare
    /// `not`/`always` refuses by name (alternative
    /// expansion is not equivalent there), as does a
    /// use whose delta crosses an unbounded or
    /// non-branchable variable construct (goto/
    /// non-consecutive end, sequence and/or/intersect
    /// composite, ranged always/eventually). Expansion
    /// is capped at 256 alternatives.
    fn transform_locals(
        &self,
        decl_name: &str,
        decl: &SvaDecl,
        toks: &[proc_macro2::TokenTree],
    ) -> syn::Result<Vec<proc_macro2::TokenTree>> {
        if decl.locals.is_empty() {
            // Match items without a declared local still
            // refuse by name (construct_refusal on `,`).
            return Ok(toks.to_vec());
        }
        type Toks = Vec<proc_macro2::TokenTree>;
        // Symbolic offset: (variable id, const); the
        // variable is the unknown length of one
        // variable-length construct. None = fixed.
        type Offset = (Option<u32>, i64);
        #[derive(Clone, Copy, PartialEq)]
        enum Ctx {
            Pos,
            Neg,
            Refuse,
        }
        #[derive(Clone)]
        struct State {
            out: Toks,
            offset: Offset,
            captures: std::collections::HashMap<String, (Offset, Toks)>,
            init_captures: std::collections::HashMap<String, (Offset, Toks)>,
            and_key: Vec<(Vec<usize>, i64)>,
            branches: usize,
            operand_captures: Vec<String>,
            operand_branched: bool,
            operand_start: Offset,
            operand_len: Option<i64>,
            next_var: u32,
            saved_offsets: Vec<Offset>,
        }
        fn past_call(expr: &[proc_macro2::TokenTree], delta: i64) -> Toks {
            let mut inner: Toks = expr.to_vec();
            inner.push(proc_macro2::TokenTree::Punct(proc_macro2::Punct::new(
                ',',
                proc_macro2::Spacing::Alone,
            )));
            inner.push(proc_macro2::TokenTree::Literal(
                proc_macro2::Literal::i64_unsuffixed(delta),
            ));
            vec![
                proc_macro2::TokenTree::Ident(proc_macro2::Ident::new(
                    "__ratchet_past",
                    proc_macro2::Span::call_site(),
                )),
                proc_macro2::TokenTree::Group(proc_macro2::Group::new(
                    proc_macro2::Delimiter::Parenthesis,
                    inner.into_iter().collect(),
                )),
            ]
        }
        fn delta(
            parser: &SvaParser,
            decl_name: &str,
            name: &str,
            cur: Offset,
            cap: Offset,
        ) -> syn::Result<i64> {
            if cur.0 != cap.0 {
                return Err(parser.refused(&format!(
                    "local variable `{name}` used after a variable-length delay in `{decl_name}` (capture/use delta crosses an unbounded or non-branchable variable-length construct; bounded ##[m:n] / [*m:n] branch, a fixed delta from the capture cycle lowers)"
                )));
            }
            let d = cur.1 - cap.1;
            if d < 0 {
                return Err(parser.refused(&format!(
                    "local variable `{name}` used before its capture cycle in `{decl_name}`"
                )));
            }
            Ok(d)
        }
        fn lower_expr(
            parser: &SvaParser,
            decl_name: &str,
            local_names: &[String],
            captures: &std::collections::HashMap<String, (Offset, Toks)>,
            expr: &[proc_macro2::TokenTree],
            at: Offset,
        ) -> syn::Result<Toks> {
            let mut out: Toks = Vec::new();
            let mut prev_dot = false;
            for t in expr {
                match t {
                    proc_macro2::TokenTree::Ident(id) if !prev_dot => {
                        let name = id.to_string();
                        if local_names.contains(&name) {
                            match captures.get(&name) {
                                Some((off, e)) => {
                                    let d = delta(
                                        parser, decl_name, &name, at, *off,
                                    )?;
                                    out.extend(past_call(e, d));
                                }
                                None => {
                                    return Err(parser.err(format!(
                                        "sva!: local variable `{name}` used before capture in `{decl_name}` (named refusal)"
                                    )))
                                }
                            }
                        } else {
                            out.push(t.clone());
                        }
                        prev_dot = false;
                    }
                    proc_macro2::TokenTree::Group(g) => {
                        let inner: Toks = g.stream().into_iter().collect();
                        let lowered = lower_expr(
                            parser,
                            decl_name,
                            local_names,
                            captures,
                            &inner,
                            at,
                        )?;
                        out.push(proc_macro2::TokenTree::Group(
                            proc_macro2::Group::new(
                                g.delimiter(),
                                lowered.into_iter().collect(),
                            ),
                        ));
                        prev_dot = false;
                    }
                    proc_macro2::TokenTree::Punct(punct) => {
                        prev_dot = punct.as_char() == '.';
                        out.push(t.clone());
                    }
                    other => {
                        prev_dot = false;
                        out.push(other.clone());
                    }
                }
            }
            Ok(out)
        }
        fn const_eval(
            parser: &SvaParser,
            toks: &[proc_macro2::TokenTree],
        ) -> Option<i64> {
            if toks.is_empty() {
                return None;
            }
            let mut sub = SvaParser {
                toks: toks.to_vec(),
                pos: 0,
                census: parser.census.clone(),
                sequences: parser.sequences.clone(),
                specs: parser.specs.clone(),
                lets: parser.lets.clone(),
                spec_stack: parser.spec_stack.clone(),
                params: parser.params.clone(),
                clockings: parser.clockings.clone(),
            };
            let v = sub.bound_expr().ok()?;
            if sub.pos != toks.len() {
                return None;
            }
            i64::try_from(v).ok()
        }
        // Split a bound bracket at its top-level colon:
        // (lo toks, hi toks); hi None = no colon, hi
        // Some(empty/$) = unbounded.
        fn split_bound(
            inner: &[proc_macro2::TokenTree],
        ) -> (Toks, Option<Toks>) {
            for (i, t) in inner.iter().enumerate() {
                if matches!(t, proc_macro2::TokenTree::Punct(p) if p.as_char() == ':')
                {
                    return (
                        inner[..i].to_vec(),
                        Some(inner[i + 1..].to_vec()),
                    );
                }
            }
            (inner.to_vec(), None)
        }
        fn is_dollar(toks: &[proc_macro2::TokenTree]) -> bool {
            matches!(toks, [proc_macro2::TokenTree::Punct(p)] if p.as_char() == '$')
        }
        #[allow(clippy::too_many_arguments)]
        fn branch(
            parser: &SvaParser,
            decl_name: &str,
            states: Vec<State>,
            choices: &[i64],
            ctx: Ctx,
            path: &[usize],
            what: &str,
            mut apply: impl FnMut(&mut State, i64),
        ) -> syn::Result<Vec<State>> {
            if ctx == Ctx::Refuse {
                return Err(parser.refused(&format!(
                    "local variable capture/use across a bounded variable-length {what} in `{decl_name}` under first_match/always/until/iff or a bare not/always (alternative expansion is not equivalent there; parenthesize a not operand or use a fixed offset)"
                )));
            }
            if states.len() * choices.len() > 256 {
                return Err(parser.refused(&format!(
                    "local variable capture/use variable-length expansion in `{decl_name}` exceeds 256 alternatives"
                )));
            }
            let mut out = Vec::new();
            for st in &states {
                for &choice in choices {
                    let mut next = st.clone();
                    next.branches += 1;
                    if ctx == Ctx::Neg {
                        next.and_key.push((path.to_vec(), choice));
                    }
                    apply(&mut next, choice);
                    out.push(next);
                }
            }
            Ok(out)
        }
        fn var_offset(st: &mut State) {
            st.next_var += 1;
            st.offset = (Some(st.next_var), 0);
        }
        // End offset of `operand[*k]`: each repetition
        // starts the cycle after the previous match
        // ends, so a length-l operand ends at
        // start + k*(l+1) - 1 (k=0: the empty match,
        // start - 1). None length = variable operand:
        // the caller assigns a fresh variable offset.
        fn composite_end(st: &State, k: i64) -> Option<Offset> {
            st.operand_len.map(|l| {
                (
                    st.operand_start.0,
                    st.operand_start
                        .1
                        .saturating_add(k.saturating_mul(l.saturating_add(1)))
                        .saturating_sub(1),
                )
            })
        }
        // A capture inside a repeated/goto operand is
        // re-taken every iteration/occurrence; the
        // surviving value is from the last one, at its
        // offset relative to the operand match end.
        fn update_operand_captures(st: &mut State, end: Offset) {
            let operand_end = st.offset;
            for name in st.operand_captures.clone() {
                if let Some(cap) = st.captures.get_mut(&name) {
                    if cap.0 .0 == operand_end.0 {
                        cap.0 = (
                            end.0,
                            end.1
                                .saturating_add(cap.0 .1)
                                .saturating_sub(operand_end.1),
                        );
                    }
                }
            }
        }
        #[allow(clippy::too_many_arguments)]
        fn walk(
            parser: &SvaParser,
            decl_name: &str,
            local_names: &[String],
            mut states: Vec<State>,
            toks: &[proc_macro2::TokenTree],
            ctx_in: Ctx,
            path: &[usize],
            arith_ctx: bool,
        ) -> syn::Result<Vec<State>> {
            let punct_at =
                |toks: &[proc_macro2::TokenTree], i: usize| match toks.get(i) {
                    Some(proc_macro2::TokenTree::Punct(p)) => Some(p.as_char()),
                    _ => None,
                };
            let ident_at =
                |toks: &[proc_macro2::TokenTree], i: usize| match toks.get(i) {
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        Some(id.to_string())
                    }
                    _ => None,
                };
            // Top-level operators of this slice decide the
            // polarity of a branch in each segment:
            // implication/implies antecedent flips,
            // until antecedent and iff refuse.
            #[derive(Clone, Copy, PartialEq)]
            enum Op {
                Impl,
                Until,
                Iff,
            }
            let mut ops: Vec<(usize, Op)> = Vec::new();
            let mut j = 0usize;
            while j < toks.len() {
                if punct_at(toks, j) == Some('|')
                    && matches!(punct_at(toks, j + 1), Some('-' | '='))
                    && punct_at(toks, j + 2) == Some('>')
                {
                    ops.push((j, Op::Impl));
                    j += 3;
                    continue;
                }
                if let Some(name) = ident_at(toks, j) {
                    if !local_names.contains(&name) {
                        match name.as_str() {
                            "implies" => ops.push((j, Op::Impl)),
                            "until" | "s_until" | "until_with"
                            | "s_until_with" => ops.push((j, Op::Until)),
                            // `disable iff` is not property iff.
                            "iff"
                                if ident_at(toks, j.wrapping_sub(1))
                                    .as_deref()
                                    != Some("disable") =>
                            {
                                ops.push((j, Op::Iff))
                            }
                            _ => {}
                        }
                    }
                }
                j += 1;
            }
            let flip = |ctx: Ctx| match ctx {
                Ctx::Pos => Ctx::Neg,
                Ctx::Neg => Ctx::Pos,
                Ctx::Refuse => Ctx::Refuse,
            };
            let mut bare_refuse_from: Option<usize> = None;
            let ctx_at = |i: usize, bare: Option<usize>| -> Ctx {
                if bare.is_some_and(|b| i >= b) {
                    return Ctx::Refuse;
                }
                if ops.iter().any(|(_, op)| *op == Op::Iff) {
                    return Ctx::Refuse;
                }
                match ops.iter().find(|(pos, _)| *pos > i) {
                    Some((_, Op::Impl)) => flip(ctx_in),
                    Some((_, Op::Until)) => Ctx::Refuse,
                    _ => ctx_in,
                }
            };
            let mut i = 0usize;
            while i < toks.len() {
                // ## delay.
                if punct_at(toks, i) == Some('#')
                    && punct_at(toks, i + 1) == Some('#')
                {
                    let mut branch_path = path.to_vec();
                    branch_path.push(i);
                    match toks.get(i + 2) {
                        Some(proc_macro2::TokenTree::Group(g))
                            if g.delimiter()
                                == proc_macro2::Delimiter::Bracket =>
                        {
                            let inner: Toks = g.stream().into_iter().collect();
                            let (lo_toks, hi_toks) = split_bound(&inner);
                            let lo = const_eval(parser, &lo_toks);
                            let hi = match &hi_toks {
                                None => lo,
                                Some(h) if is_dollar(h) => None,
                                Some(h) => const_eval(parser, h),
                            };
                            let unbounded = matches!(
                                inner.first(),
                                Some(proc_macro2::TokenTree::Punct(p))
                                    if matches!(p.as_char(), '*' | '+')
                            ) || hi_toks
                                .as_ref()
                                .is_some_and(|h| is_dollar(h));
                            if let (Some(lo), Some(hi)) = (lo, hi) {
                                if lo < hi
                                    && states
                                        .iter()
                                        .any(|st| !st.captures.is_empty())
                                {
                                    if hi.saturating_sub(lo) >= 256 {
                                        return Err(parser.refused(&format!(
                                            "local variable capture/use variable-length expansion in `{decl_name}` exceeds 256 alternatives"
                                        )));
                                    }
                                    let choices: Vec<i64> = (lo..=hi).collect();
                                    states = branch(
                                        parser,
                                        decl_name,
                                        states,
                                        &choices,
                                        ctx_at(i, bare_refuse_from),
                                        &branch_path,
                                        "delay ##[m:n]",
                                        |st, d| {
                                            st.out.push(toks[i].clone());
                                            st.out.push(toks[i + 1].clone());
                                            st.out.push(
                                                proc_macro2::TokenTree::Literal(
                                                    proc_macro2::Literal::i64_unsuffixed(d),
                                                ),
                                            );
                                            st.offset.1 =
                                                st.offset.1.saturating_add(d);
                                            st.operand_captures.clear();
                                            st.operand_branched = false;
                                        },
                                    )?;
                                } else {
                                    for st in &mut states {
                                        st.out.push(toks[i].clone());
                                        st.out.push(toks[i + 1].clone());
                                        st.out.push(toks[i + 2].clone());
                                        if lo == hi {
                                            st.offset.1 =
                                                st.offset.1.saturating_add(lo);
                                        } else {
                                            var_offset(st);
                                        }
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                }
                            } else {
                                let _ = unbounded;
                                for st in &mut states {
                                    st.out.push(toks[i].clone());
                                    st.out.push(toks[i + 1].clone());
                                    st.out.push(toks[i + 2].clone());
                                    var_offset(st);
                                    st.operand_captures.clear();
                                    st.operand_branched = false;
                                }
                            }
                            i += 3;
                        }
                        Some(t) => {
                            // ##n / ##param / ##(const-expr).
                            let fixed = match t {
                                proc_macro2::TokenTree::Group(g)
                                    if g.delimiter()
                                        == proc_macro2::Delimiter::Parenthesis =>
                                {
                                    let inner: Toks =
                                        g.stream().into_iter().collect();
                                    const_eval(parser, &inner)
                                }
                                _ => const_eval(
                                    parser,
                                    std::slice::from_ref(t),
                                ),
                            };
                            for st in &mut states {
                                st.out.push(toks[i].clone());
                                st.out.push(toks[i + 1].clone());
                                st.out.push(t.clone());
                                match fixed {
                                    Some(n) => st.offset.1 += n,
                                    None => var_offset(st),
                                }
                                st.operand_captures.clear();
                                st.operand_branched = false;
                            }
                            i += 3;
                        }
                        None => {
                            for st in &mut states {
                                st.out.push(toks[i].clone());
                                st.out.push(toks[i + 1].clone());
                                var_offset(st);
                                st.operand_captures.clear();
                                st.operand_branched = false;
                            }
                            i += 2;
                        }
                    }
                    continue;
                }
                // |-> / |=> implication; #-# / #=# followed-by.
                if (punct_at(toks, i) == Some('|')
                    && matches!(punct_at(toks, i + 1), Some('-' | '='))
                    && punct_at(toks, i + 2) == Some('>'))
                    || (punct_at(toks, i) == Some('#')
                        && matches!(punct_at(toks, i + 1), Some('-' | '='))
                        && punct_at(toks, i + 2) == Some('#'))
                {
                    let advance = if punct_at(toks, i + 1) == Some('=') {
                        1
                    } else {
                        0
                    };
                    for st in &mut states {
                        st.out.extend(toks[i..i + 3].iter().cloned());
                        st.offset.1 = st.offset.1.saturating_add(advance);
                        st.operand_captures.clear();
                        st.operand_branched = false;
                    }
                    i += 3;
                    continue;
                }
                match &toks[i] {
                    proc_macro2::TokenTree::Group(g)
                        if g.delimiter()
                            == proc_macro2::Delimiter::Parenthesis =>
                    {
                        let inner: Toks = g.stream().into_iter().collect();
                        let parts = SvaParser::split_commas(&inner);
                        let is_match_item = parts.len() > 1
                            && parts[1..].iter().any(|part| {
                                matches!(
                                    part.first(),
                                    Some(proc_macro2::TokenTree::Ident(_))
                                )
                            });
                        let prev_ident =
                            if i > 0 { ident_at(toks, i - 1) } else { None };
                        let group_ctx = match prev_ident.as_deref() {
                            // Parenthesized not operand: the
                            // bare-not refusal applies to an
                            // unparenthesized operand only.
                            Some("not") => flip(ctx_at(
                                i,
                                if bare_refuse_from == Some(i - 1) {
                                    None
                                } else {
                                    bare_refuse_from
                                },
                            )),
                            Some("first_match" | "always" | "s_always") => {
                                Ctx::Refuse
                            }
                            _ => ctx_at(i, bare_refuse_from),
                        };
                        let mut next_states = Vec::new();
                        for st in states {
                            let before_captures = st.captures.clone();
                            let before_branches = st.branches;
                            let before_offset = st.offset;
                            let prefix_len = st.out.len();
                            let mut sub_path = path.to_vec();
                            sub_path.push(i);
                            if is_match_item {
                                let seq_states = walk(
                                    parser,
                                    decl_name,
                                    local_names,
                                    vec![st],
                                    &parts[0],
                                    group_ctx,
                                    &sub_path,
                                    false,
                                )?;
                                for mut st in seq_states {
                                    let cap_off = st.offset;
                                    let mut made: Vec<String> = Vec::new();
                                    for part in &parts[1..] {
                                        let name = match part.first() {
                                            Some(proc_macro2::TokenTree::Ident(id)) => {
                                                id.to_string()
                                            }
                                            _ => {
                                                return Err(parser.refused(
                                                    "sequence match item form (expected (seq, x = expr))",
                                                ))
                                            }
                                        };
                                        if matches!(part.get(1), Some(proc_macro2::TokenTree::Group(g))
                                            if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
                                        {
                                            return Err(parser.refused(&format!(
                                                "sequence match-item subroutine call `{name}(..)` (only x = expr captures)"
                                            )));
                                        }
                                        if !local_names.contains(&name) {
                                            return Err(parser.refused(&format!(
                                                "sequence match item capture `{name}` with no declared local variable `{name}` in `{decl_name}`"
                                            )));
                                        }
                                        if !(matches!(part.get(1), Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '=')
                                            && !matches!(part.get(2), Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '='))
                                        {
                                            return Err(parser.refused(&format!(
                                                "sequence match-item subroutine call `{name}(..)` (only x = expr captures)"
                                            )));
                                        }
                                        let expr = lower_expr(
                                            parser,
                                            decl_name,
                                            local_names,
                                            &st.captures,
                                            &part[2..],
                                            cap_off,
                                        )?;
                                        st.captures.insert(
                                            name.clone(),
                                            (cap_off, expr),
                                        );
                                        made.push(name);
                                    }
                                    let seq_out: Toks =
                                        st.out.split_off(prefix_len);
                                    st.operand_branched =
                                        st.branches > before_branches;
                                    st.operand_start = before_offset;
                                    st.operand_len =
                                        if st.offset.0 == before_offset.0 {
                                            Some(st.offset.1.saturating_sub(
                                                before_offset.1,
                                            ))
                                        } else {
                                            None
                                        };
                                    st.operand_captures = st
                                        .captures
                                        .iter()
                                        .filter(|(name, (off, _))| {
                                            made.contains(name)
                                                || before_captures
                                                    .get(*name)
                                                    .is_none_or(|(boff, _)| {
                                                        boff != off
                                                    })
                                        })
                                        .map(|(name, _)| name.clone())
                                        .collect();
                                    st.out.push(proc_macro2::TokenTree::Group(
                                        proc_macro2::Group::new(
                                            proc_macro2::Delimiter::Parenthesis,
                                            seq_out.into_iter().collect(),
                                        ),
                                    ));
                                    next_states.push(st);
                                }
                            } else {
                                let sub_states = walk(
                                    parser,
                                    decl_name,
                                    local_names,
                                    vec![st],
                                    &inner,
                                    group_ctx,
                                    &sub_path,
                                    arith_ctx,
                                )?;
                                for mut st in sub_states {
                                    let inner_out: Toks =
                                        st.out.split_off(prefix_len);
                                    st.operand_branched =
                                        st.branches > before_branches;
                                    st.operand_start = before_offset;
                                    st.operand_len =
                                        if st.offset.0 == before_offset.0 {
                                            Some(st.offset.1.saturating_sub(
                                                before_offset.1,
                                            ))
                                        } else {
                                            None
                                        };
                                    st.operand_captures = st
                                        .captures
                                        .iter()
                                        .filter(|(name, (off, _))| {
                                            before_captures
                                                .get(*name)
                                                .is_none_or(|(boff, _)| {
                                                    boff != off
                                                })
                                        })
                                        .map(|(name, _)| name.clone())
                                        .collect();
                                    st.out.push(proc_macro2::TokenTree::Group(
                                        proc_macro2::Group::new(
                                            proc_macro2::Delimiter::Parenthesis,
                                            inner_out.into_iter().collect(),
                                        ),
                                    ));
                                    next_states.push(st);
                                }
                            }
                        }
                        if next_states.len() > 256 {
                            return Err(parser.refused(&format!(
                                "local variable capture/use variable-length expansion in `{decl_name}` exceeds 256 alternatives"
                            )));
                        }
                        states = next_states;
                        i += 1;
                    }
                    proc_macro2::TokenTree::Group(g)
                        if g.delimiter() == proc_macro2::Delimiter::Bracket =>
                    {
                        let inner: Toks = g.stream().into_iter().collect();
                        let prev_ident =
                            if i > 0 { ident_at(toks, i - 1) } else { None };
                        let first_punct = match inner.first() {
                            Some(proc_macro2::TokenTree::Punct(p)) => {
                                Some(p.as_char())
                            }
                            _ => None,
                        };
                        if matches!(
                            prev_ident.as_deref(),
                            Some(
                                "always"
                                    | "s_always"
                                    | "eventually"
                                    | "s_eventually"
                                    | "nexttime"
                                    | "s_nexttime"
                            )
                        ) {
                            // Ranged always/eventually or
                            // nexttime [n] bracket.
                            let single = const_eval(parser, &inner);
                            for st in &mut states {
                                st.out.push(toks[i].clone());
                                if matches!(
                                    prev_ident.as_deref(),
                                    Some("nexttime" | "s_nexttime")
                                ) {
                                    match single {
                                        Some(n) => st.offset.1 += n,
                                        None => var_offset(st),
                                    }
                                } else {
                                    var_offset(st);
                                }
                                st.operand_captures.clear();
                                st.operand_branched = false;
                            }
                            i += 1;
                            continue;
                        }
                        if matches!(first_punct, Some('*' | '-' | '=' | '+')) {
                            // Repetition / goto / non-consecutive
                            // postfix on the preceding operand.
                            let is_goto = first_punct == Some('-');
                            let is_noncons = first_punct == Some('=');
                            let mut branch_path = path.to_vec();
                            branch_path.push(i);
                            if is_goto || is_noncons {
                                for st in &mut states {
                                    if st.operand_branched {
                                        return Err(parser.refused(&format!(
                                            "local variable capture/use across a variable-length sequence inside a goto/non-consecutive repetition operand in `{decl_name}` (alternative expansion would mix occurrences)"
                                        )));
                                    }
                                    st.out.push(toks[i].clone());
                                    var_offset(st);
                                    if is_goto {
                                        // Surviving capture is
                                        // from the count-th
                                        // occurrence, at its
                                        // offset relative to
                                        // the operand match end.
                                        let end = st.offset;
                                        update_operand_captures(st, end);
                                    }
                                    st.operand_len = None;
                                    st.operand_captures.clear();
                                    st.operand_branched = false;
                                }
                                i += 1;
                                continue;
                            }
                            // [*..] / [+]: consecutive repetition.
                            let (lo, hi): (Option<i64>, Option<i64>) =
                                if first_punct == Some('+') && inner.len() == 1
                                {
                                    (Some(1), None)
                                } else if inner.len() == 1 {
                                    (Some(0), None)
                                } else {
                                    let (lo_toks, hi_toks) =
                                        split_bound(&inner[1..]);
                                    let lo = const_eval(parser, &lo_toks);
                                    let hi = match &hi_toks {
                                        None => lo,
                                        Some(h) if is_dollar(h) => None,
                                        Some(h) => const_eval(parser, h),
                                    };
                                    (lo, hi)
                                };
                            if states.iter().any(|st| st.operand_branched) {
                                return Err(parser.refused(&format!(
                                    "local variable capture/use across a variable-length sequence inside a repetition operand in `{decl_name}` (alternative expansion would mix iterations)"
                                )));
                            }
                            match (lo, hi) {
                                (Some(lo), Some(hi)) if lo < hi => {
                                    if states
                                        .iter()
                                        .any(|st| !st.captures.is_empty())
                                    {
                                        if lo == 0
                                            && states.iter().any(|st| {
                                                !st.operand_captures.is_empty()
                                            })
                                        {
                                            return Err(parser.refused(&format!(
                                                "local variable capture inside a zero-admitting repetition [*0:{hi}] in `{decl_name}` (the capture may never happen)"
                                            )));
                                        }
                                        if hi.saturating_sub(lo) >= 256 {
                                            return Err(parser.refused(&format!(
                                                "local variable capture/use variable-length expansion in `{decl_name}` exceeds 256 alternatives"
                                            )));
                                        }
                                        let choices: Vec<i64> =
                                            (lo..=hi).collect();
                                        states = branch(
                                            parser,
                                            decl_name,
                                            states,
                                            &choices,
                                            ctx_at(i, bare_refuse_from),
                                            &branch_path,
                                            "repetition [*m:n]",
                                            |st, k| {
                                                if k == 0 {
                                                    restore_zero_rep(st);
                                                }
                                                let end = composite_end(st, k);
                                                if k >= 1 {
                                                    if let Some(end) = end {
                                                        update_operand_captures(
                                                            st, end,
                                                        );
                                                    }
                                                }
                                                st.operand_len =
                                                    st.operand_len.map(|l| {
                                                        k.saturating_mul(
                                                            l.saturating_add(1),
                                                        )
                                                        .saturating_sub(1)
                                                    });
                                                st.out.push(
                                                    proc_macro2::TokenTree::Group(
                                                        proc_macro2::Group::new(
                                                            proc_macro2::Delimiter::Bracket,
                                                            [
                                                                proc_macro2::TokenTree::Punct(proc_macro2::Punct::new('*', proc_macro2::Spacing::Alone)),
                                                                proc_macro2::TokenTree::Literal(proc_macro2::Literal::i64_unsuffixed(k)),
                                                            ]
                                                            .into_iter()
                                                            .collect(),
                                                        ),
                                                    ),
                                                );
                                                match end {
                                                    Some(end) => {
                                                        st.offset = end
                                                    }
                                                    None => var_offset(st),
                                                }
                                                st.operand_captures.clear();
                                                st.operand_branched = false;
                                            },
                                        )?;
                                    } else {
                                        for st in &mut states {
                                            st.out.push(toks[i].clone());
                                            var_offset(st);
                                            st.operand_captures.clear();
                                            st.operand_branched = false;
                                        }
                                    }
                                }
                                (Some(n), Some(m)) if n == m => {
                                    for st in &mut states {
                                        if n == 0 {
                                            restore_zero_rep(st);
                                        }
                                        let end = composite_end(st, n);
                                        if n >= 1 {
                                            if let Some(end) = end {
                                                update_operand_captures(
                                                    st, end,
                                                );
                                            }
                                        }
                                        st.operand_len =
                                            st.operand_len.map(|l| {
                                                n.saturating_mul(
                                                    l.saturating_add(1),
                                                )
                                                .saturating_sub(1)
                                            });
                                        st.out.push(toks[i].clone());
                                        match end {
                                            Some(end) => st.offset = end,
                                            None => var_offset(st),
                                        }
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                }
                                (Some(lo), None) => {
                                    // Unbounded repetition.
                                    for st in &mut states {
                                        st.out.push(toks[i].clone());
                                        var_offset(st);
                                        if lo >= 1 {
                                            let end = st.offset;
                                            update_operand_captures(st, end);
                                        } else {
                                            restore_zero_rep(st);
                                        }
                                        st.operand_len = None;
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                }
                                _ => {
                                    for st in &mut states {
                                        st.out.push(toks[i].clone());
                                        var_offset(st);
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                }
                            }
                            i += 1;
                            continue;
                        }
                        // Select / index / range bracket:
                        // lower local uses inside at the
                        // current offset, offset unchanged.
                        let mut next_states = Vec::new();
                        for st in states {
                            let prefix_len = st.out.len();
                            let saved_offset = st.offset;
                            let mut sub_path = path.to_vec();
                            sub_path.push(i);
                            let sub_states = walk(
                                parser,
                                decl_name,
                                local_names,
                                vec![st],
                                &inner,
                                Ctx::Refuse,
                                &sub_path,
                                true,
                            )?;
                            for mut st in sub_states {
                                let inner_out: Toks =
                                    st.out.split_off(prefix_len);
                                st.offset = saved_offset;
                                st.out.push(proc_macro2::TokenTree::Group(
                                    proc_macro2::Group::new(
                                        proc_macro2::Delimiter::Bracket,
                                        inner_out.into_iter().collect(),
                                    ),
                                ));
                                st.operand_captures.clear();
                                st.operand_branched = false;
                                st.operand_start = saved_offset;
                                st.operand_len = Some(0);
                                next_states.push(st);
                            }
                        }
                        states = next_states;
                        i += 1;
                    }
                    proc_macro2::TokenTree::Group(g) => {
                        // Brace group: concat / inside set /
                        // streaming. Local uses inside are
                        // arithmetic at the current offset.
                        let inner: Toks = g.stream().into_iter().collect();
                        let mut next_states = Vec::new();
                        for st in states {
                            let prefix_len = st.out.len();
                            let saved_offset = st.offset;
                            let mut sub_path = path.to_vec();
                            sub_path.push(i);
                            let sub_states = walk(
                                parser,
                                decl_name,
                                local_names,
                                vec![st],
                                &inner,
                                Ctx::Refuse,
                                &sub_path,
                                true,
                            )?;
                            for mut st in sub_states {
                                let inner_out: Toks =
                                    st.out.split_off(prefix_len);
                                st.offset = saved_offset;
                                st.out.push(proc_macro2::TokenTree::Group(
                                    proc_macro2::Group::new(
                                        g.delimiter(),
                                        inner_out.into_iter().collect(),
                                    ),
                                ));
                                st.operand_captures.clear();
                                st.operand_branched = false;
                                st.operand_start = saved_offset;
                                st.operand_len = Some(0);
                                next_states.push(st);
                            }
                        }
                        states = next_states;
                        i += 1;
                    }
                    proc_macro2::TokenTree::Ident(id) => {
                        let name = id.to_string();
                        if !local_names.contains(&name) {
                            match name.as_str() {
                                "not" | "always" | "s_always" => {
                                    if bare_refuse_from.is_none() {
                                        bare_refuse_from = Some(i);
                                    }
                                    for st in &mut states {
                                        st.out.push(toks[i].clone());
                                        if name != "not" {
                                            var_offset(st);
                                        }
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                    i += 1;
                                    continue;
                                }
                                "intersect" | "throughout" | "within"
                                | "first_match" | "until" | "s_until"
                                | "until_with" | "s_until_with" | "and"
                                | "or" | "implies" | "iff" | "eventually"
                                | "s_eventually" => {
                                    for st in &mut states {
                                        st.out.push(toks[i].clone());
                                        var_offset(st);
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                    i += 1;
                                    continue;
                                }
                                "if" | "case" => {
                                    for st in &mut states {
                                        st.saved_offsets.push(st.offset);
                                        st.out.push(toks[i].clone());
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                    i += 1;
                                    continue;
                                }
                                "else" => {
                                    for st in &mut states {
                                        if let Some(off) =
                                            st.saved_offsets.last()
                                        {
                                            st.offset = *off;
                                        }
                                        st.out.push(toks[i].clone());
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                    i += 1;
                                    continue;
                                }
                                "nexttime" | "s_nexttime" => {
                                    let has_bracket = matches!(
                                        toks.get(i + 1),
                                        Some(proc_macro2::TokenTree::Group(g))
                                            if g.delimiter()
                                                == proc_macro2::Delimiter::Bracket
                                    );
                                    for st in &mut states {
                                        st.out.push(toks[i].clone());
                                        if !has_bracket {
                                            st.offset.1 =
                                                st.offset.1.saturating_add(1);
                                        }
                                        st.operand_captures.clear();
                                        st.operand_branched = false;
                                    }
                                    i += 1;
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        if local_names.contains(&name)
                            && (i == 0 || punct_at(toks, i - 1) != Some('.'))
                        {
                            let next_c = punct_at(toks, i + 1);
                            for st in &mut states {
                                let (cap_off, expr) =
                                    match st.captures.get(&name) {
                                        Some(v) => v.clone(),
                                        None => {
                                            return Err(parser.err(format!(
                                                "sva!: local variable `{name}` used before capture in `{decl_name}` (named refusal)"
                                            )))
                                        }
                                    };
                                let d = delta(
                                    parser, decl_name, &name, st.offset,
                                    cap_off,
                                )?;
                                let call = past_call(&expr, d);
                                let prev_c = match st.out.last() {
                                    Some(proc_macro2::TokenTree::Punct(p)) => {
                                        Some(p.as_char())
                                    }
                                    _ => None,
                                };
                                let arith = arith_ctx
                                    || matches!(
                                        next_c,
                                        Some(
                                            '=' | '!'
                                                | '<'
                                                | '>'
                                                | '+'
                                                | '-'
                                                | '*'
                                                | '/'
                                                | '%'
                                                | '&'
                                                | '|'
                                                | '^'
                                                | '?'
                                        )
                                    )
                                    || matches!(
                                        prev_c,
                                        Some(
                                            '=' | '<'
                                                | '>'
                                                | '+'
                                                | '-'
                                                | '*'
                                                | '/'
                                                | '%'
                                                | '&'
                                                | '|'
                                                | '^'
                                                | '('
                                                | ','
                                        )
                                    );
                                if arith {
                                    st.out.extend(call);
                                } else {
                                    let mut grp: Toks = call;
                                    for c in ['!', '='] {
                                        grp.push(
                                            proc_macro2::TokenTree::Punct(
                                                proc_macro2::Punct::new(
                                                    c,
                                                    proc_macro2::Spacing::Alone,
                                                ),
                                            ),
                                        );
                                    }
                                    grp.push(proc_macro2::TokenTree::Literal(
                                        proc_macro2::Literal::i64_unsuffixed(0),
                                    ));
                                    st.out.push(proc_macro2::TokenTree::Group(
                                        proc_macro2::Group::new(
                                            proc_macro2::Delimiter::Parenthesis,
                                            grp.into_iter().collect(),
                                        ),
                                    ));
                                }
                                st.operand_captures.clear();
                                st.operand_branched = false;
                            }
                            i += 1;
                            continue;
                        }
                        for st in &mut states {
                            st.out.push(toks[i].clone());
                            st.operand_captures.clear();
                            st.operand_branched = false;
                            st.operand_start = st.offset;
                            st.operand_len = Some(0);
                        }
                        i += 1;
                    }
                    other => {
                        for st in &mut states {
                            st.out.push(other.clone());
                        }
                        i += 1;
                    }
                }
            }
            Ok(states)
        }
        fn restore_zero_rep(st: &mut State) {
            for name in st.operand_captures.clone() {
                match st.init_captures.get(&name) {
                    Some(init) => {
                        st.captures.insert(name, init.clone());
                    }
                    None => {
                        st.captures.remove(&name);
                    }
                }
            }
        }
        let mut captures: std::collections::HashMap<String, (Offset, Toks)> =
            std::collections::HashMap::new();
        let local_names: Vec<String> =
            decl.locals.iter().map(|(n, _)| n.clone()).collect();
        for (name, init) in &decl.locals {
            if let Some(expr) = init {
                let lowered = lower_expr(
                    self,
                    decl_name,
                    &local_names,
                    &captures,
                    expr,
                    (None, 0),
                )?;
                captures.insert(name.clone(), ((None, 0), lowered));
            }
        }
        let init_state = State {
            out: Vec::new(),
            offset: (None, 0),
            init_captures: captures.clone(),
            captures,
            and_key: Vec::new(),
            branches: 0,
            operand_captures: Vec::new(),
            operand_branched: false,
            operand_start: (None, 0),
            operand_len: None,
            next_var: 0,
            saved_offsets: Vec::new(),
        };
        // A leading disable/abort prefix factors out of
        // the alternatives: `(disable iff (c) p1) or
        // (disable iff (c) p2)` would spell a nested
        // disable in each alternative, while
        // `disable iff (c) (p1 or p2)` is the same
        // attempt (abort through the combined decision
        // cycle; likewise accept/reject_on).
        let ident_is = |i: usize, name: &str| matches!(toks.get(i), Some(proc_macro2::TokenTree::Ident(id)) if id.to_string() == name);
        let is_group = |i: usize| matches!(toks.get(i), Some(proc_macro2::TokenTree::Group(g)) if g.delimiter() == proc_macro2::Delimiter::Parenthesis);
        let prefix_len =
            if ident_is(0, "disable") && ident_is(1, "iff") && is_group(2) {
                3
            } else if (ident_is(0, "accept_on")
                || ident_is(0, "reject_on")
                || ident_is(0, "sync_accept_on")
                || ident_is(0, "sync_reject_on"))
                && is_group(1)
            {
                2
            } else {
                0
            };
        let states = walk(
            self,
            decl_name,
            &local_names,
            vec![init_state],
            &toks[prefix_len..],
            Ctx::Pos,
            &[],
            false,
        )?;
        if states.len() == 1 {
            let mut out = toks[..prefix_len].to_vec();
            out.extend(states.into_iter().next().unwrap().out);
            return Ok(out);
        }
        // Group alternatives by negative choices: or
        // within a group, and across groups.
        let mut groups: Vec<(Vec<(Vec<usize>, i64)>, Vec<Toks>)> = Vec::new();
        for st in states {
            match groups.iter_mut().find(|(key, _)| *key == st.and_key) {
                Some((_, alts)) => alts.push(st.out),
                None => groups.push((st.and_key, vec![st.out])),
            }
        }
        fn paren(toks: Toks) -> proc_macro2::TokenTree {
            proc_macro2::TokenTree::Group(proc_macro2::Group::new(
                proc_macro2::Delimiter::Parenthesis,
                toks.into_iter().collect(),
            ))
        }
        fn join(alts: Vec<Toks>, op: &str) -> Toks {
            let mut out: Toks = Vec::new();
            for (k, alt) in alts.into_iter().enumerate() {
                if k > 0 {
                    if op == "&&" {
                        // Property and: `and` would parse
                        // as sequence-and when the
                        // alternatives are sequence-form
                        // (e.g. not (seq) alternatives).
                        for _ in 0..2 {
                            out.push(proc_macro2::TokenTree::Punct(
                                proc_macro2::Punct::new(
                                    '&',
                                    proc_macro2::Spacing::Alone,
                                ),
                            ));
                        }
                    } else {
                        out.push(proc_macro2::TokenTree::Ident(
                            proc_macro2::Ident::new(
                                op,
                                proc_macro2::Span::call_site(),
                            ),
                        ));
                    }
                }
                out.push(paren(alt));
            }
            out
        }
        let group_toks: Vec<Toks> = groups
            .into_iter()
            .map(|(_, alts)| {
                if alts.len() == 1 {
                    alts.into_iter().next().unwrap()
                } else {
                    join(alts, "or")
                }
            })
            .collect();
        let combined = if group_toks.len() == 1 {
            group_toks.into_iter().next().unwrap()
        } else {
            join(group_toks, "&&")
        };
        let mut out = toks[..prefix_len].to_vec();
        if prefix_len > 0 {
            out.push(paren(combined));
        } else {
            out.extend(combined);
        }
        Ok(out)
    }

    /// Expand a sequence/property instance (or bare
    /// reference, actuals=None) by formal substitution
    /// + local lowering, then parse as a property.
    /// Resolve instance actuals against formals:
    /// positional, named `.formal(expr)` / `.formal()`,
    /// empty positional = default, defaults. Shared by
    /// sequence/property instances and let expansion
    /// (property and arithmetic position alike).
    fn resolve_actuals(
        &self,
        name: &str,
        decl: &SvaDecl,
        actuals: Option<Vec<Vec<proc_macro2::TokenTree>>>,
    ) -> syn::Result<Vec<Vec<proc_macro2::TokenTree>>> {
        // Resolve actuals: positional, named .formal(expr)
        // / .formal(), defaults.
        let mut bound: Vec<Option<Vec<proc_macro2::TokenTree>>> =
            vec![None; decl.formals.len()];
        if let Some(actuals) = actuals {
            let mut pos = 0usize;
            for part in actuals {
                if part.is_empty() {
                    // Empty positional actual: default.
                    if pos >= decl.formals.len() {
                        return Err(self.err(format!(
                            "sva!: too many actuals for `{name}` ({} formal(s); named refusal)",
                            decl.formals.len()
                        )));
                    }
                    pos += 1;
                    continue;
                }
                let named = matches!(part.first(), Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '.')
                    && matches!(part.get(1), Some(proc_macro2::TokenTree::Ident(_)));
                if named {
                    let fname = match &part[1] {
                        proc_macro2::TokenTree::Ident(id) => id.to_string(),
                        _ => unreachable!(),
                    };
                    let k = decl
                        .formals
                        .iter()
                        .position(|f| f.name == fname)
                        .ok_or_else(|| {
                            self.err(format!(
                                "sva!: `{name}` has no formal `{fname}` (named actual; named refusal)"
                            ))
                        })?;
                    if bound[k].is_some() {
                        return Err(self.err(format!(
                            "sva!: formal `{fname}` of `{name}` bound twice (named refusal)"
                        )));
                    }
                    match part.get(2) {
                        Some(proc_macro2::TokenTree::Group(g))
                            if g.delimiter()
                                == proc_macro2::Delimiter::Parenthesis
                                && part.len() == 3 =>
                        {
                            let inner: Vec<_> =
                                g.stream().into_iter().collect();
                            if !inner.is_empty() {
                                bound[k] = Some(inner);
                            }
                        }
                        _ => {
                            return Err(self.err(format!(
                                "sva!: named actual `.{fname}(..)` expected for `{name}` (named refusal)"
                            )))
                        }
                    }
                } else {
                    if pos >= decl.formals.len() {
                        return Err(self.err(format!(
                            "sva!: too many actuals for `{name}` ({} formal(s); named refusal)",
                            decl.formals.len()
                        )));
                    }
                    if bound[pos].is_some() {
                        return Err(self.err(format!(
                            "sva!: formal `{}` of `{name}` bound twice (named refusal)",
                            decl.formals[pos].name
                        )));
                    }
                    bound[pos] = Some(part);
                    pos += 1;
                }
            }
        }
        let mut args: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
        for (k, formal) in decl.formals.iter().enumerate() {
            match bound[k].take().or_else(|| formal.default.clone()) {
                Some(a) => args.push(a),
                None => {
                    return Err(self.err(format!(
                        "sva!: `{name}` formal `{}` ({}) has no actual and no default (named refusal)",
                        formal.name, formal.kind
                    )))
                }
            }
        }
        Ok(args)
    }

    /// Substitute formals in a declaration body
    /// (leaf-path actuals bare, compound
    /// parenthesized; field access on a compound
    /// actual refuses by name).
    fn substitute_formals(
        &self,
        decl_name: &str,
        toks: &[proc_macro2::TokenTree],
        formals: &[SvaFormal],
        args: &[Vec<proc_macro2::TokenTree>],
        out: &mut Vec<proc_macro2::TokenTree>,
    ) -> syn::Result<()> {
        let mut prev_dot = false;
        for (idx, t) in toks.iter().enumerate() {
            match t {
                proc_macro2::TokenTree::Ident(id) if !prev_dot => {
                    let idname = id.to_string();
                    if let Some(k) =
                        formals.iter().position(|f| f.name == idname)
                    {
                        let arg = &args[k];
                        let bare = arg.len() == 1
                            || arg.iter().all(|a| match a {
                                proc_macro2::TokenTree::Ident(_) => true,
                                proc_macro2::TokenTree::Punct(punct) => {
                                    punct.as_char() == '.'
                                }
                                _ => false,
                            });
                        let field_after = matches!(toks.get(idx + 1), Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '.');
                        if field_after && !bare {
                            return Err(self.refused(&format!(
                                "field access on compound actual for formal `{idname}` of `{decl_name}`"
                            )));
                        }
                        if bare {
                            out.extend(arg.iter().cloned());
                        } else {
                            out.push(proc_macro2::TokenTree::Group(
                                proc_macro2::Group::new(
                                    proc_macro2::Delimiter::Parenthesis,
                                    arg.iter().cloned().collect(),
                                ),
                            ));
                        }
                    } else {
                        out.push(t.clone());
                    }
                    prev_dot = false;
                }
                proc_macro2::TokenTree::Group(g) => {
                    let inner: Vec<_> =
                        g.stream().into_iter().collect();
                    let mut sub_out = Vec::new();
                    self.substitute_formals(
                        decl_name, &inner, formals, args,
                        &mut sub_out,
                    )?;
                    out.push(proc_macro2::TokenTree::Group(
                        proc_macro2::Group::new(
                            g.delimiter(),
                            sub_out.into_iter().collect(),
                        ),
                    ));
                    prev_dot = false;
                }
                proc_macro2::TokenTree::Punct(punct) => {
                    prev_dot = punct.as_char() == '.';
                    out.push(t.clone());
                }
                other => {
                    prev_dot = false;
                    out.push(other.clone());
                }
            }
        }
        Ok(())
    }

    fn expand_decl(
        &mut self,
        name: &str,
        actuals: Option<Vec<Vec<proc_macro2::TokenTree>>>,
    ) -> syn::Result<TokenStream2> {
        self.expand_decl_kind(name, actuals, false)
    }

    /// Expand an IEEE `let` reference (bare or instance)
    /// by the same formal substitution as a sequence
    /// instance; the body is an expression, so the
    /// expansion is identical to the inline spelling.
    fn expand_let(
        &mut self,
        name: &str,
        actuals: Option<Vec<Vec<proc_macro2::TokenTree>>>,
    ) -> syn::Result<TokenStream2> {
        self.expand_decl_kind(name, actuals, true)
    }

    fn expand_decl_kind(
        &mut self,
        name: &str,
        actuals: Option<Vec<Vec<proc_macro2::TokenTree>>>,
        is_let: bool,
    ) -> syn::Result<TokenStream2> {
        if self.spec_stack.iter().any(|n| n == name) {
            return Err(self.err(format!(
                "sva!: recursive {} `{name}` (expansion cycle {} -> {name}; named refusal)",
                if is_let { "let" } else { "sequence/property" },
                self.spec_stack.join(" -> ")
            )));
        }
        if self.spec_stack.len() >= 16 {
            return Err(self.err(format!(
                "sva!: {} expansion depth cap 16 exceeded at `{name}` (named refusal)",
                if is_let { "let" } else { "sequence/property" }
            )));
        }
        let decl = if is_let {
            self.lets.get(name).cloned().unwrap()
        } else {
            self.sequences.get(name).cloned().unwrap()
        };
        let args = self.resolve_actuals(name, &decl, actuals)?;
        // Substitute formals (leaf-path actuals bare,
        // compound parenthesized; field root after a
        // compound actual refuses by name).
        let mut expanded = Vec::new();
        self.substitute_formals(name, &decl.body, &decl.formals, &args, &mut expanded)?;
        let expanded = self.transform_locals(name, &decl, &expanded)?;
        let mut sub = SvaParser {
            toks: expanded,
            pos: 0,
            census: self.census.clone(),
            sequences: self.sequences.clone(),
            specs: self.specs.clone(),
            lets: self.lets.clone(),
            spec_stack: {
                let mut st = self.spec_stack.clone();
                st.push(name.to_string());
                st
            },
            params: self.params.clone(),
            clockings: self.clockings.clone(),
        };
        let inner = sub.prop()?;
        if sub.peek().is_some() {
            return Err(sub.trailing_refusal(&format!(
                "expanded {} `{name}`",
                if is_let {
                    "let"
                } else if decl.property {
                    "property"
                } else {
                    "sequence"
                }
            )));
        }
        Ok(inner)
    }

    /// Expand an in-block sva! spec call by token
    /// substitution. Recursion and depth overflow refuse by
    /// name; substituted leaves are census-validated by the
    /// sub-parse.
    fn expand_sva_spec(&mut self, name: &str) -> syn::Result<TokenStream2> {
        if self.spec_stack.iter().any(|n| n == name) {
            return Err(self.err(format!(
                "sva!: recursive spec `{name}` (expansion cycle {} -> {name}; named refusal)",
                self.spec_stack.join(" -> ")
            )));
        }
        if self.spec_stack.len() >= 16 {
            return Err(self.err(format!(
                "sva!: spec expansion depth cap 16 exceeded at `{name}` (named refusal)"
            )));
        }
        let (params, body) = self.specs.get(name).cloned().unwrap();
        let mut arg_parser = self.group()?;
        // Split argument tokens on top-level commas.
        let mut args: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
        let mut cur: Vec<proc_macro2::TokenTree> = Vec::new();
        while let Some(t) = arg_parser.next() {
            if matches!(&t, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ',') {
                args.push(std::mem::take(&mut cur));
            } else {
                cur.push(t);
            }
        }
        if !cur.is_empty() || !args.is_empty() {
            args.push(cur);
        }
        if args.len() != params.len() {
            return Err(self.err(format!(
                "sva!: spec `{name}` takes {} argument(s), got {} (named refusal)",
                params.len(),
                args.len()
            )));
        }
        fn substitute(
            toks: &[proc_macro2::TokenTree],
            params: &[String],
            args: &[Vec<proc_macro2::TokenTree>],
            out: &mut Vec<proc_macro2::TokenTree>,
        ) {
            let mut prev_dot = false;
            for t in toks {
                match t {
                    proc_macro2::TokenTree::Ident(id) if !prev_dot => {
                        let idname = id.to_string();
                        if let Some(i) = params.iter().position(|p| p == &idname) {
                            // Single-token / leaf-path arguments
                            // substitute bare so leaf comparisons
                            // still parse; compound arguments
                            // parenthesize.
                            let arg = &args[i];
                            let bare = arg.len() == 1
                                || arg.iter().all(|a| match a {
                                    proc_macro2::TokenTree::Ident(_) => true,
                                    proc_macro2::TokenTree::Punct(punct) => {
                                        punct.as_char() == '.'
                                    }
                                    _ => false,
                                });
                            if bare {
                                out.extend(arg.iter().cloned());
                            } else {
                                out.push(proc_macro2::TokenTree::Group(
                                    proc_macro2::Group::new(
                                        proc_macro2::Delimiter::Parenthesis,
                                        arg.iter().cloned().collect(),
                                    ),
                                ));
                            }
                        } else {
                            out.push(t.clone());
                        }
                        prev_dot = false;
                    }
                    proc_macro2::TokenTree::Group(g) => {
                        let inner: Vec<proc_macro2::TokenTree> =
                            g.stream().into_iter().collect();
                        let mut sub_out = Vec::new();
                        substitute(&inner, params, args, &mut sub_out);
                        out.push(proc_macro2::TokenTree::Group(
                            proc_macro2::Group::new(
                                g.delimiter(),
                                sub_out.into_iter().collect(),
                            ),
                        ));
                        prev_dot = false;
                    }
                    proc_macro2::TokenTree::Punct(punct) => {
                        prev_dot = punct.as_char() == '.';
                        out.push(t.clone());
                    }
                    other => {
                        prev_dot = false;
                        out.push(other.clone());
                    }
                }
            }
        }
        let mut expanded = Vec::new();
        substitute(&body, &params, &args, &mut expanded);
        let mut sub = SvaParser {
            toks: expanded,
            pos: 0,
            census: self.census.clone(),
            sequences: self.sequences.clone(),
            specs: self.specs.clone(),
            lets: self.lets.clone(),
            spec_stack: {
                let mut st = self.spec_stack.clone();
                st.push(name.to_string());
                st
            },
            params: self.params.clone(),
            clockings: self.clockings.clone(),
        };
        let inner = sub.prop()?;
        if sub.peek().is_some() {
            return Err(sub.trailing_refusal(&format!("expanded spec `{name}`")));
        }
        self.maybe_repetition(inner)
    }
    /// Expand `forall(i, lo..hi, pred)` / `exists(..)` by
    /// unrolling: substitute the bound variable with each
    /// literal in the range and parse each instance as a
    /// property. Bounds are constant expressions (dynamic
    /// bound refuses by name); nested quantification reusing
    /// the bound variable (shadowing) refuses by name; range
    /// size is capped. Family leaves `req[i].valid` become
    /// `req[0].valid`, census-validated by root.
    fn expand_sva_quantifier(&mut self, kind: &str) -> syn::Result<TokenStream2> {
        let mut arg_parser = self.group()?;
        let mut parts: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
        let mut cur: Vec<proc_macro2::TokenTree> = Vec::new();
        while let Some(t) = arg_parser.next() {
            if matches!(&t, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ',') {
                parts.push(std::mem::take(&mut cur));
            } else {
                cur.push(t);
            }
        }
        if !cur.is_empty() || !parts.is_empty() {
            parts.push(cur);
        }
        if parts.len() != 3 {
            return Err(self.err(format!(
                "sva!: {kind}(var, lo..hi, pred) takes 3 arguments, got {} (named refusal)",
                parts.len()
            )));
        }
        let var = match parts[0].as_slice() {
            [proc_macro2::TokenTree::Ident(id)] => id.to_string(),
            _ => {
                return Err(self.err(format!(
                    "sva!: {kind} bound variable must be an identifier (named refusal)"
                )))
            }
        };
        if self.specs.contains_key(&var) || self.census.contains(&var) {
            return Err(self.err(format!(
                "sva!: {kind} bound variable `{var}` shadows an existing binding (named refusal)"
            )));
        }
        // Range: const-expr .. const-expr |
        // const-expr ..= const-expr (2026-12-27).
        let range = &parts[1];
        let dots = (0..range.len().saturating_sub(1)).find(|&i| {
            matches!(&range[i], proc_macro2::TokenTree::Punct(p) if p.as_char() == '.')
                && matches!(&range[i + 1], proc_macro2::TokenTree::Punct(p) if p.as_char() == '.')
        });
        let (lo, hi) = match dots {
            Some(d) => {
                let inclusive = matches!(
                    range.get(d + 2),
                    Some(proc_macro2::TokenTree::Punct(p)) if p.as_char() == '='
                );
                let hi_toks =
                    &range[d + 2 + usize::from(inclusive)..];
                let eval_side =
                    |toks: &[proc_macro2::TokenTree]| -> syn::Result<i128> {
                        let mut sub = SvaParser {
                            toks: toks.to_vec(),
                            pos: 0,
                            census: self.census.clone(),
                            sequences: self.sequences.clone(),
                            specs: self.specs.clone(),
                            lets: self.lets.clone(),
                            spec_stack: self.spec_stack.clone(),
                            params: self.params.clone(),
                            clockings: self.clockings.clone(),
                        };
                        let v = sub.bound_expr().map_err(|e| {
                            self.err(format!(
                                "sva!: dynamic quantification range bound in {kind}: {e} (named refusal)"
                            ))
                        })?;
                        if sub.peek().is_some() {
                            return Err(self.err(format!(
                                "sva!: dynamic quantification range bound in {kind} (trailing tokens; named refusal)"
                            )));
                        }
                        Ok(v)
                    };
                let lo = eval_side(&range[..d])?;
                let hi = eval_side(hi_toks)?;
                (lo, if inclusive { hi + 1 } else { hi })
            }
            None => {
                return Err(self.err(format!(
                    "sva!: {kind} range must be lo..hi or lo..=hi with constant-expression bounds (named refusal)"
                )))
            }
        };
        if hi - lo > 1024 {
            return Err(self.err(format!(
                "sva!: {kind} range size {} exceeds the named cap 1024 (named refusal)",
                hi - lo
            )));
        }
        // Shadowing scan over body tokens (recursive).
        fn shadows(toks: &[proc_macro2::TokenTree], var: &str) -> bool {
            let mut i = 0;
            while i < toks.len() {
                match &toks[i] {
                    proc_macro2::TokenTree::Ident(id)
                        if id.to_string() == "forall" || id.to_string() == "exists" =>
                    {
                        if let Some(proc_macro2::TokenTree::Group(g)) = toks.get(i + 1) {
                            let inner: Vec<_> = g.stream().into_iter().collect();
                            if matches!(inner.first(),
                                Some(proc_macro2::TokenTree::Ident(v)) if v.to_string() == var)
                            {
                                return true;
                            }
                            if shadows(&inner, var) {
                                return true;
                            }
                        }
                    }
                    proc_macro2::TokenTree::Group(g) => {
                        let inner: Vec<_> = g.stream().into_iter().collect();
                        if shadows(&inner, var) {
                            return true;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            false
        }
        if shadows(&parts[2], &var) {
            return Err(self.err(format!(
                "sva!: {kind} bound variable `{var}` is shadowed by a nested quantification (named refusal)"
            )));
        }
        fn substitute_var(
            toks: &[proc_macro2::TokenTree],
            var: &str,
            lit: &proc_macro2::TokenTree,
            out: &mut Vec<proc_macro2::TokenTree>,
        ) {
            let mut prev_dot = false;
            for t in toks {
                match t {
                    proc_macro2::TokenTree::Ident(id)
                        if !prev_dot && id.to_string() == var =>
                    {
                        out.push(lit.clone());
                        prev_dot = false;
                    }
                    proc_macro2::TokenTree::Group(g) => {
                        let inner: Vec<_> = g.stream().into_iter().collect();
                        let mut sub_out = Vec::new();
                        substitute_var(&inner, var, lit, &mut sub_out);
                        out.push(proc_macro2::TokenTree::Group(
                            proc_macro2::Group::new(
                                g.delimiter(),
                                sub_out.into_iter().collect(),
                            ),
                        ));
                        prev_dot = false;
                    }
                    proc_macro2::TokenTree::Punct(punct) => {
                        prev_dot = punct.as_char() == '.';
                        out.push(t.clone());
                    }
                    other => {
                        prev_dot = false;
                        out.push(other.clone());
                    }
                }
            }
        }
        let mut terms = Vec::new();
        for k in lo..hi {
            let lit = proc_macro2::TokenTree::Literal(
                proc_macro2::Literal::i128_unsuffixed(k),
            );
            let mut expanded = Vec::new();
            substitute_var(&parts[2], &var, &lit, &mut expanded);
            let mut sub = SvaParser {
                toks: expanded,
                pos: 0,
                census: self.census.clone(),
                sequences: self.sequences.clone(),
                specs: self.specs.clone(),
                lets: self.lets.clone(),
                spec_stack: self.spec_stack.clone(),
                params: self.params.clone(),
                clockings: self.clockings.clone(),
            };
            let inner = sub.prop()?;
            if sub.peek().is_some() {
                return Err(self.err(format!(
                    "sva!: trailing tokens in {kind} body instance (named refusal)"
                )));
            }
            terms.push(inner);
        }
        let combined = if kind == "forall" {
            quote!(::ratchet_formal::prop::Prop::And(vec![#(#terms),*]))
        } else {
            quote!(::ratchet_formal::prop::Prop::Or(vec![#(#terms),*]))
        };
        self.maybe_repetition(combined)
    }
    /// `seq.triggered` postfix (IEEE 1800 16.13.6):
    /// boolean, true in the cycle a match ends. Applies
    /// to a named sequence reference, a parenthesized
    /// sequence, first_match(..), and a repetition
    /// result. `.matched` is the multi-clock form
    /// (Prop::Matched, authoring/native-SVA only).
    fn maybe_triggered(
        &mut self,
        base: TokenStream2,
    ) -> syn::Result<TokenStream2> {
        if self.peek_punct('.')
            && matches!(self.toks.get(self.pos + 1),
                Some(proc_macro2::TokenTree::Ident(id))
                    if id.to_string() == "triggered"
                        || id.to_string() == "matched"
                        || id.to_string() == "ended")
        {
            self.pos += 1;
            let method = match self.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => unreachable!(),
            };
            if method == "matched" {
                // Multi-clock sequence method (IEEE 1800
                // 16.13.6): authoring/native-SVA only.
                return Ok(quote!(
                    ::ratchet_formal::prop::Prop::Matched(Box::new(#base))
                ));
            }
            if method == "ended" {
                return Err(self.refused(
                    ".ended sequence method (pre-2009; use .triggered)",
                ));
            }
            return Ok(quote!(
                ::ratchet_formal::prop::Prop::Triggered(Box::new(#base))
            ));
        }
        Ok(base)
    }
    /// Consecutive repetition `[*n]` / `[*m:n]` /
    /// `[*0]` / `[*m:$]` / `[*]` / `[+]` (2026-12-27,
    /// Prop::Repeat; zero lo admits the empty match,
    /// unbounded hi is liveness). Cycle-bounded goto
    /// `[->n within bound]` / non-consecutive
    /// `[=n within bound]` (2026-12-25, respelled
    /// 2026-12-27); IEEE occurrence-range `[->lo:hi]` /
    /// `[=lo:hi]` (liveness); unbounded goto `[->n]` /
    /// `[->n:$]` (2026-12-26, liveness); unbounded
    /// non-consecutive `[=n]` / `[=n:$]` (2026-12-27,
    /// liveness). `[*+]` is not IEEE and refuses.
    fn maybe_repetition(&mut self, base: TokenStream2) -> syn::Result<TokenStream2> {
        if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g)) if g.delimiter() == proc_macro2::Delimiter::Bracket) {
            let mut sub = match self.next() {
                Some(proc_macro2::TokenTree::Group(g)) => SvaParser {
                    toks: g.stream().into_iter().collect(),
                    pos: 0,
                    census: self.census.clone(),
                    sequences: self.sequences.clone(),
                    specs: self.specs.clone(),
                    lets: self.lets.clone(),
                    spec_stack: self.spec_stack.clone(),
                    params: self.params.clone(),
                    clockings: self.clockings.clone(),
                },
                _ => unreachable!(),
            };
            // re-dispatch on bracket contents with a sentinel
            let inner = sub.maybe_repetition_inner(base)?;
            return self.maybe_triggered(inner);
        }
        Ok(base)
    }
    fn maybe_repetition_inner(&mut self, base: TokenStream2) -> syn::Result<TokenStream2> {
        if self.eat_punct('+') {
            if self.peek().is_some() {
                return Err(self.trailing_refusal("[+] repetition"));
            }
            return Ok(quote!(::ratchet_formal::prop::Prop::Repeat(
                Box::new(#base),
                1,
                None
            )));
        }
        if self.eat_punct('*') {
            if self.peek().is_none() {
                return Ok(quote!(::ratchet_formal::prop::Prop::Repeat(
                    Box::new(#base),
                    0,
                    None
                )));
            }
            if self.eat_punct('+') {
                return Err(self.refused(
                    "[*+] repetition (not IEEE 1800; use [*] for zero-or-more or [+] for one-or-more)",
                ));
            }
            let lo = self.bound_expr()?;
            let (lo, hi): (u32, Option<u32>) = if self.eat_punct(':') {
                if self.eat_punct('$') {
                    if lo < 0 || lo > 64 {
                        return Err(self.err(format!(
                            "sva!: bad [*m:$] repetition bound {lo} (lo <= 64, named cap; named refusal)"
                        )));
                    }
                    (lo as u32, None)
                } else {
                    let hi = self.bound_expr()?;
                    if lo < 0 || hi < lo || hi > 64 {
                        return Err(self.err(format!(
                            "sva!: bad [*m:n] repetition range {lo}:{hi} (0 <= m <= n <= 64, named cap; named refusal)"
                        )));
                    }
                    (lo as u32, Some(hi as u32))
                }
            } else {
                if lo < 0 || lo > 64 {
                    return Err(self.err(format!(
                        "sva!: bad [*n] repetition count {lo} (n <= 64, named cap; named refusal)"
                    )));
                }
                (lo as u32, Some(lo as u32))
            };
            if self.peek().is_some() {
                return Err(self.trailing_refusal("consecutive repetition"));
            }
            let hi = match hi {
                Some(h) => quote!(::std::option::Option::Some(#h)),
                None => quote!(::std::option::Option::None),
            };
            return Ok(quote!(::ratchet_formal::prop::Prop::Repeat(
                Box::new(#base),
                #lo,
                #hi
            )));
        }
        // Cycle-bounded goto [->n within bound] /
        // non-consecutive [=n within bound]; IEEE
        // occurrence-range [->lo:hi] / [=lo:hi]
        // (liveness); unbounded goto [->n] / [->n:$].
        // The colon form is the IEEE count range, NOT a
        // cycle bound (2026-12-27 divergence fix).
        let goto = if self.eat_punct('-') {
            if !self.eat_punct('>') {
                return Err(self.err(
                    "sva!: expected [->n], [->n:$], [->lo:hi], or [->n within bound] goto repetition in sva! DSL (named refusal)"
                        .into(),
                ));
            }
            Some(true)
        } else if self.eat_punct('=') {
            Some(false)
        } else {
            None
        };
        if let Some(goto) = goto {
            let n = self.bound_expr()?;
            // Cycle-bounded form: [->n within bound].
            if self.eat_ident("within") {
                let bound = self.bound_expr()?;
                let spelling = if goto {
                    "[->n within bound]"
                } else {
                    "[=n within bound]"
                };
                if self.peek().is_some() {
                    return Err(self.trailing_refusal(&format!("{spelling} repetition")));
                }
                if n <= 0 || bound < 0 || bound > 64 || n > bound + 1 {
                    return Err(self.err(format!(
                        "bad {spelling} repetition: count {n} bound {bound} (count >= 1, bound <= 64, count <= bound+1; named refusal)"
                    )));
                }
                let (n, bound) = (n as u32, bound as u32);
                let ctor = syn::Ident::new(
                    if goto { "Goto" } else { "NonConsecutive" },
                    proc_macro2::Span::call_site(),
                );
                return Ok(quote!(::ratchet_formal::prop::Prop::#ctor(
                    Box::new(#base),
                    #n,
                    #bound
                )));
            }
            // Unbounded forms with $: [->n:$] goto,
            // [=n:$] non-consecutive (count at least n).
            if self.peek_punct(':')
                && matches!(self.toks.get(self.pos + 1),
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == '$')
            {
                self.pos += 2;
                if self.peek().is_some() {
                    return Err(self.trailing_refusal("unbounded repetition"));
                }
                if n <= 0 || n > 64 {
                    return Err(self.err(format!(
                        "bad unbounded repetition count {n} (count >= 1, exceeds the named cap 64; named refusal)"
                    )));
                }
                let n = n as u32;
                return Ok(if goto {
                    quote!(::ratchet_formal::prop::Prop::GotoUnbounded(
                        Box::new(#base),
                        #n
                    ))
                } else {
                    quote!(
                        ::ratchet_formal::prop::Prop::NonConsecutiveUnbounded(
                            Box::new(#base),
                            #n,
                            None
                        )
                    )
                });
            }
            // IEEE occurrence-range form: [->lo:hi].
            if self.eat_punct(':') {
                let hi = self.bound_expr()?;
                let spelling = if goto { "[->lo:hi]" } else { "[=lo:hi]" };
                if self.peek().is_some() {
                    return Err(self.trailing_refusal(&format!("{spelling} repetition")));
                }
                if n <= 0 || hi < n || hi > 64 {
                    return Err(self.err(format!(
                        "bad {spelling} occurrence-range repetition: lo {n} hi {hi} (lo >= 1, lo <= hi, hi <= 64; named refusal; cycle-bounded form spells [->n within bound])"
                    )));
                }
                let (lo, hi) = (n as u32, hi as u32);
                let ctor = syn::Ident::new(
                    if goto {
                        "GotoRange"
                    } else {
                        "NonConsecutiveRange"
                    },
                    proc_macro2::Span::call_site(),
                );
                return Ok(quote!(::ratchet_formal::prop::Prop::#ctor(
                    Box::new(#base),
                    #lo,
                    #hi
                )));
            }
            if self.peek().is_some() {
                return Err(self.trailing_refusal("unbounded repetition"));
            }
            if n <= 0 || n > 64 {
                return Err(self.err(format!(
                    "bad unbounded repetition count {n} (count >= 1, exceeds the named cap 64; named refusal)"
                )));
            }
            let n = n as u32;
            return Ok(if goto {
                quote!(::ratchet_formal::prop::Prop::GotoUnbounded(
                    Box::new(#base),
                    #n
                ))
            } else {
                // [=n]: exactly n occurrences, no cycle bound.
                quote!(
                    ::ratchet_formal::prop::Prop::NonConsecutiveUnbounded(
                        Box::new(#base),
                        #n,
                        Some(#n)
                    )
                )
            });
        }
        Err(self.err(format!(
            "sva!: bracket [{}] is not a repetition (expected [*n], [*m:n], [*m:$], [*], [+], [->n], [->n:$], [->lo:hi], [=n], [=n:$], [=lo:hi], [->n within bound], or [=n within bound]; named refusal)",
            self.toks
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        )))
    }
}


impl SvaParser {
    fn clone_with(
        &self,
        toks: Vec<proc_macro2::TokenTree>,
    ) -> SvaParser {
        SvaParser {
            toks,
            pos: 0,
            census: self.census.clone(),
            sequences: self.sequences.clone(),
            specs: self.specs.clone(),
            lets: self.lets.clone(),
            spec_stack: self.spec_stack.clone(),
            params: self.params.clone(),
            clockings: self.clockings.clone(),
        }
    }

    /// Arithmetic expression in action format-argument /
    /// case position, as a PropExpr token expression.
    /// Reuses the arithmetic-predicate path (census,
    /// spec/let expansion, division guards) by parsing
    /// `expr + 0 == 0` and taking the left operand
    /// (`+ 0` keeps constants and bare leaves in
    /// arithmetic position).
    fn action_expr_ts(
        &self,
        toks: &[proc_macro2::TokenTree],
    ) -> syn::Result<TokenStream2> {
        if toks.is_empty() {
            return Err(self.refused(
                "action block empty format argument",
            ));
        }
        // Boolean-valued argument (`count == 2`,
        // `req && grant`, `!req`): wrap as a ternary so
        // the value is 0/1, not the left operand.
        let punct = |i: usize| match toks.get(i) {
            Some(proc_macro2::TokenTree::Punct(p)) => Some(p.as_char()),
            _ => None,
        };
        let boolean_valued = (0..toks.len()).any(|i| {
            matches!(
                (punct(i), punct(i + 1)),
                (Some('='), Some('='))
                    | (Some('!'), Some('='))
                    | (Some('<'), Some('='))
                    | (Some('>'), Some('='))
                    | (Some('&'), Some('&'))
                    | (Some('|'), Some('|'))
            ) || (matches!(punct(i), Some('<') | Some('>'))
                && punct(i + 1) != punct(i))
        }) || punct(0) == Some('!');
        let toks_owned;
        let toks = if boolean_valued {
            let mut wrapped = vec![proc_macro2::TokenTree::Group(
                proc_macro2::Group::new(
                    proc_macro2::Delimiter::Parenthesis,
                    toks.iter().cloned().collect(),
                ),
            )];
            wrapped.push(proc_macro2::TokenTree::Punct(
                proc_macro2::Punct::new('?', proc_macro2::Spacing::Alone),
            ));
            wrapped.push(proc_macro2::TokenTree::Literal(
                proc_macro2::Literal::i32_unsuffixed(1),
            ));
            wrapped.push(proc_macro2::TokenTree::Punct(
                proc_macro2::Punct::new(':', proc_macro2::Spacing::Alone),
            ));
            wrapped.push(proc_macro2::TokenTree::Literal(
                proc_macro2::Literal::i32_unsuffixed(0),
            ));
            // `+ 0` forces arithmetic position for the
            // ternary (bare ternary parses as a property).
            let mut arith = vec![proc_macro2::TokenTree::Group(
                proc_macro2::Group::new(
                    proc_macro2::Delimiter::Parenthesis,
                    wrapped.into_iter().collect(),
                ),
            )];
            arith.push(proc_macro2::TokenTree::Punct(
                proc_macro2::Punct::new('+', proc_macro2::Spacing::Alone),
            ));
            arith.push(proc_macro2::TokenTree::Literal(
                proc_macro2::Literal::i32_unsuffixed(0),
            ));
            toks_owned = arith;
            &toks_owned
        } else {
            toks
        };
        let mut full = toks.to_vec();
        full.push(proc_macro2::TokenTree::Punct(
            proc_macro2::Punct::new('+', proc_macro2::Spacing::Alone),
        ));
        full.push(proc_macro2::TokenTree::Literal(
            proc_macro2::Literal::i32_unsuffixed(0),
        ));
        full.push(proc_macro2::TokenTree::Punct(
            proc_macro2::Punct::new('=', proc_macro2::Spacing::Joint),
        ));
        full.push(proc_macro2::TokenTree::Punct(
            proc_macro2::Punct::new('=', proc_macro2::Spacing::Alone),
        ));
        full.push(proc_macro2::TokenTree::Literal(
            proc_macro2::Literal::i32_unsuffixed(0),
        ));
        let mut sub = self.clone_with(full);
        let prop_ts = sub.arith_primary(sub.toks.len())?;
        Ok(quote!({
            match #prop_ts {
                ::ratchet_formal::prop::Prop::ArithCmp {
                    lhs:
                        ::ratchet_formal::prop::PropExpr::Bin(
                            "+",
                            inner,
                            zero,
                        ),
                    ..
                } if matches!(
                    *zero,
                    ::ratchet_formal::prop::PropExpr::Const(0)
                ) =>
                {
                    *inner
                }
                ::ratchet_formal::prop::Prop::ArithCmp { lhs, .. } => lhs,
                // Bare leaf: `count == 0` parses as a leaf
                // comparison, the argument is the leaf.
                ::ratchet_formal::prop::Prop::Leaf { name, .. } => {
                    ::ratchet_formal::prop::PropExpr::Leaf(name)
                }
                // Constant argument: `1 == 0` folds to
                // false, `0 == 0` to true.
                ::ratchet_formal::prop::Prop::And(v) if v.is_empty() => {
                    ::ratchet_formal::prop::PropExpr::Const(1)
                }
                ::ratchet_formal::prop::Prop::Or(v) if v.is_empty() => {
                    ::ratchet_formal::prop::PropExpr::Const(0)
                }
                other => panic!(
                    "sva! action format argument refused: not an arithmetic expression: {other:?}"
                ),
            }
        }))
    }

    fn action_guard_ts(
        &self,
        toks: Vec<proc_macro2::TokenTree>,
    ) -> syn::Result<TokenStream2> {
        let mut sub = self.clone_with(toks);
        let guard = sub.bool_expr()?;
        if sub.peek().is_some() {
            return Err(sub.trailing_refusal("action block if guard"));
        }
        Ok(guard)
    }

    fn apply_action_guard(
        stmts: Vec<TokenStream2>,
        guard: &TokenStream2,
    ) -> Vec<TokenStream2> {
        stmts
            .into_iter()
            .map(|stmt| {
                quote!({
                    let mut stmt = #stmt;
                    stmt.guard = Some(match stmt.guard {
                        Some(inner) => {
                            ::ratchet_formal::prop::Prop::And(vec![
                                #guard,
                                inner,
                            ])
                        }
                        None => #guard,
                    });
                    stmt
                })
            })
            .collect()
    }

    /// One action statement (statement_or_null): a
    /// display/severity/termination call with format
    /// arguments, a `begin .. end` statement list, or
    /// an `if`/`case` guarded statement list (guards
    /// flattened onto the statements). Assignments,
    /// user task calls, loops, fork/join, and
    /// continuous `$monitor` refuse by name. The
    /// terminating `;` is the caller's.
    fn action_stmt(&mut self) -> syn::Result<Vec<TokenStream2>> {
        if self.eat_punct(';') {
            return Ok(Vec::new());
        }
        if self.eat_ident("begin") {
            let mut label = None;
            if self.eat_punct(':') {
                match self.next() {
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        label = Some(id.to_string())
                    }
                    _ => {
                        return Err(self.refused(
                            "action block begin label",
                        ))
                    }
                }
            }
            let mut stmts = Vec::new();
            loop {
                if self.eat_ident("end") {
                    break;
                }
                if self.peek().is_none() {
                    return Err(self.refused(
                        "action block begin without end",
                    ));
                }
                stmts.extend(self.action_stmt()?);
                self.eat_punct(';');
            }
            if self.eat_punct(':') {
                match self.next() {
                    Some(proc_macro2::TokenTree::Ident(id))
                        if label.as_deref()
                            == Some(id.to_string().as_str()) => {}
                    _ => {
                        return Err(self.refused(
                            "action block end label does not match begin label",
                        ))
                    }
                }
            }
            return Ok(stmts);
        }
        if self.eat_ident("if") {
            let cond = self.group()?;
            let guard = self.action_guard_ts(cond.toks)?;
            let then_stmts = self.action_stmt()?;
            self.eat_punct(';');
            let mut out = Self::apply_action_guard(then_stmts, &guard);
            if self.eat_ident("else") {
                let else_guard = quote!(
                    ::ratchet_formal::prop::Prop::Not(Box::new(#guard))
                );
                let else_stmts = self.action_stmt()?;
                out.extend(Self::apply_action_guard(
                    else_stmts,
                    &else_guard,
                ));
            }
            return Ok(out);
        }
        // unique/priority case: same first-match
        // execution here (overlap is the user's
        // unique guarantee).
        let case_prefix = self.peek_ident("unique")
            || self.peek_ident("unique0")
            || self.peek_ident("priority");
        if case_prefix {
            self.next();
        }
        if self.eat_ident("case") || self.eat_ident("casez")
            || self.eat_ident("casex")
        {
            let scrut = self.group()?;
            let scrut_ts = self.action_expr_ts(&scrut.toks)?;
            let mut out = Vec::new();
            let mut prior: Vec<TokenStream2> = Vec::new();
            loop {
                if self.eat_ident("endcase") {
                    break;
                }
                if self.peek().is_none() {
                    return Err(self.refused(
                        "action block case without endcase",
                    ));
                }
                // Item values up to `:` (or `default`).
                let is_default = self.eat_ident("default");
                let mut values: Vec<Vec<proc_macro2::TokenTree>> =
                    Vec::new();
                if !is_default {
                    let mut cur = Vec::new();
                    loop {
                        match self.next() {
                            Some(proc_macro2::TokenTree::Punct(p))
                                if p.as_char() == ':' =>
                            {
                                values.push(cur);
                                break;
                            }
                            Some(proc_macro2::TokenTree::Punct(p))
                                if p.as_char() == ',' =>
                            {
                                values.push(cur);
                                cur = Vec::new();
                            }
                            Some(t) => cur.push(t),
                            None => {
                                return Err(self.refused(
                                    "action block case item without `:`",
                                ))
                            }
                        }
                    }
                } else {
                    self.eat_punct(':');
                }
                let item_stmts = self.action_stmt()?;
                self.eat_punct(';');
                let guard = if is_default {
                    if prior.is_empty() {
                        quote!(::ratchet_formal::prop::Prop::And(
                            Vec::new()
                        ))
                    } else {
                        let prior_or = quote!(
                            ::ratchet_formal::prop::Prop::Or(vec![
                                #(#prior),*
                            ])
                        );
                        quote!(::ratchet_formal::prop::Prop::Not(
                            Box::new(#prior_or)
                        ))
                    }
                } else {
                    let mut matches = Vec::new();
                    for value in &values {
                        let value_ts = self.action_expr_ts(value)?;
                        matches.push(quote!(
                            ::ratchet_formal::prop::Prop::ArithCmp {
                                lhs: #scrut_ts,
                                op: "==",
                                rhs: #value_ts,
                            }
                        ));
                    }
                    let matched = quote!(
                        ::ratchet_formal::prop::Prop::Or(vec![
                            #(#matches),*
                        ])
                    );
                    let guard = if prior.is_empty() {
                        matched.clone()
                    } else {
                        let prior_or = quote!(
                            ::ratchet_formal::prop::Prop::Or(vec![
                                #(#prior),*
                            ])
                        );
                        quote!(::ratchet_formal::prop::Prop::And(
                            vec![
                                #matched,
                                ::ratchet_formal::prop::Prop::Not(
                                    Box::new(#prior_or)
                                ),
                            ]
                        ))
                    };
                    prior.push(matched);
                    guard
                };
                out.extend(Self::apply_action_guard(item_stmts, &guard));
            }
            return Ok(out);
        }
        if case_prefix {
            return Err(self.refused(
                "action block unique/priority without case",
            ));
        }
        if !self.eat_punct('$') {
            let what = self
                .peek()
                .map(|t| t.to_string())
                .unwrap_or_default();
            let construct = match what.as_str() {
                "while" | "for" | "foreach" | "repeat" | "forever"
                | "do" => format!(
                    "action block {what} loop (loops may consume time; action statements are display/severity calls, begin/end, if/case)"
                ),
                "fork" => "action block fork/join (concurrent action statements are outside)".to_string(),
                "return" | "break" | "continue" => format!(
                    "action block {what} statement (no enclosing procedural block)"
                ),
                _ => format!(
                    "action block statement `{what}` (assignments and user task calls are outside; action statements are display/severity/$finish/$stop calls, begin/end, if/case)"
                ),
            };
            return Err(self.refused(&construct));
        }
        let fname = match self.next() {
            Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
            _ => String::new(),
        };
        let severity = match fname.as_str() {
            "display" => "Display",
            "displayb" => "DisplayB",
            "displayh" => "DisplayH",
            "displayo" => "DisplayO",
            "write" => "Write",
            "writeb" => "WriteB",
            "writeh" => "WriteH",
            "writeo" => "WriteO",
            "strobe" => "Strobe",
            "strobeb" => "StrobeB",
            "strobeh" => "StrobeH",
            "strobeo" => "StrobeO",
            "info" => "Info",
            "warning" => "Warning",
            "error" => "Error",
            "fatal" => "Fatal",
            "finish" => "Finish",
            "stop" => "Stop",
            "monitor" | "monitoron" | "monitoroff" => {
                return Err(self.refused(&format!(
                    "action block ${fname} call (continuous $monitor is outside; use $display/$strobe in the action block)"
                )))
            }
            "asserton" | "assertoff" | "assertkill"
            | "assertpasson" | "assertpassoff"
            | "assertfailon" | "assertfailoff"
            | "assertnonvacuouson" | "assertvacuousoff" => {
                return Err(self.refused(&format!(
                    "action block ${fname} assertion control task"
                )))
            }
            _ => {
                return Err(self.refused(&format!(
                    "action block ${fname} call (display/severity/$finish/$stop calls only)"
                )))
            }
        };
        // Argument list, split at top-level commas.
        let mut arg_toks: Vec<Vec<proc_macro2::TokenTree>> = Vec::new();
        if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g))
            if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
        {
            let sub = self.group()?;
            if !sub.toks.is_empty() {
                let mut cur = Vec::new();
                for t in sub.toks {
                    if matches!(&t, proc_macro2::TokenTree::Punct(p)
                        if p.as_char() == ',')
                    {
                        arg_toks.push(cur);
                        cur = Vec::new();
                    } else {
                        cur.push(t);
                    }
                }
                arg_toks.push(cur);
            }
        }
        let mut message: Option<String> = None;
        let mut finish: Option<u32> = None;
        let mut rest = arg_toks.as_slice();
        // Optional finish number ($fatal/$finish/$stop).
        if matches!(fname.as_str(), "fatal" | "finish" | "stop") {
            if let Some(first) = rest.first() {
                if first.len() == 1 {
                    if let proc_macro2::TokenTree::Literal(l) = &first[0]
                    {
                        if let Ok(v) = l.to_string().parse::<u32>() {
                            if v > 2 {
                                return Err(self.refused(
                                    &format!(
                                        "${fname} finish number above 2 (0, 1, or 2 only)"
                                    ),
                                ));
                            }
                            finish = Some(v);
                            rest = &rest[1..];
                        }
                    }
                }
            }
        }
        if matches!(fname.as_str(), "finish" | "stop")
            && !rest.is_empty()
        {
            return Err(self.refused(&format!(
                "action block ${fname} message/format arguments (${fname} takes only an optional finish number)"
            )));
        }
        // Optional format string.
        if let Some(first) = rest.first() {
            if first.len() == 1 {
                if let proc_macro2::TokenTree::Literal(l) = &first[0] {
                    if let Ok(lit) =
                        syn::parse_str::<syn::LitStr>(&l.to_string())
                    {
                        message = Some(lit.value());
                        rest = &rest[1..];
                    }
                }
            }
        }
        // Format specifications validate at macro time.
        if let Some(msg) = &message {
            let chars: Vec<char> = msg.chars().collect();
            let mut specs = 0usize;
            let mut i = 0;
            while i < chars.len() {
                if chars[i] != '%' {
                    i += 1;
                    continue;
                }
                i += 1;
                if i >= chars.len() {
                    return Err(self.refused(
                        "action block format string ends with a bare `%`",
                    ));
                }
                if chars[i] == '%' {
                    i += 1;
                    continue;
                }
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(self.refused(
                        "action block format specification has no conversion",
                    ));
                }
                let conv = chars[i];
                i += 1;
                if !"bBhHdDoOxXcCsStT".contains(conv) {
                    return Err(self.refused(&format!(
                        "action block format conversion `%{conv}` (supported %d %b %h %x %o %c %s %t and %%)"
                    )));
                }
                specs += 1;
            }
            if specs > rest.len() {
                return Err(self.refused(&format!(
                    "action block ${fname} format string takes {specs} argument(s), got {}",
                    rest.len()
                )));
            }
        }
        let mut args_ts = Vec::new();
        for arg in rest {
            // String argument (%s), $time / $realtime.
            if arg.len() == 1 {
                if let proc_macro2::TokenTree::Literal(l) = &arg[0] {
                    if let Ok(lit) =
                        syn::parse_str::<syn::LitStr>(&l.to_string())
                    {
                        let text = lit.value();
                        args_ts.push(quote!(
                            ::ratchet_formal::prop::ActionArg::String(
                                #text.to_string()
                            )
                        ));
                        continue;
                    }
                }
            }
            let time_name = match arg.as_slice() {
                [proc_macro2::TokenTree::Punct(p),
                 proc_macro2::TokenTree::Ident(id)]
                    if p.as_char() == '$' =>
                {
                    Some(id.to_string())
                }
                [proc_macro2::TokenTree::Punct(p),
                 proc_macro2::TokenTree::Ident(id),
                 proc_macro2::TokenTree::Group(g)]
                    if p.as_char() == '$'
                        && g.delimiter()
                            == proc_macro2::Delimiter::Parenthesis
                        && g.stream().is_empty() =>
                {
                    Some(id.to_string())
                }
                _ => None,
            };
            match time_name.as_deref() {
                Some("time") => {
                    args_ts.push(quote!(
                        ::ratchet_formal::prop::ActionArg::Time
                    ));
                    continue;
                }
                Some("realtime") => {
                    args_ts.push(quote!(
                        ::ratchet_formal::prop::ActionArg::Realtime
                    ));
                    continue;
                }
                Some(other) => {
                    return Err(self.refused(&format!(
                        "action block format argument ${other} (only $time/$realtime system functions)"
                    )))
                }
                None => {}
            }
            let expr_ts = self.action_expr_ts(arg)?;
            args_ts.push(quote!(
                ::ratchet_formal::prop::ActionArg::Expr(#expr_ts)
            ));
        }
        let sev = syn::Ident::new(severity, proc_macro2::Span::call_site());
        let msg_ts = match &message {
            Some(m) => quote!(::std::option::Option::Some(#m.to_string())),
            None => quote!(::std::option::Option::None),
        };
        let fin_ts = match finish {
            Some(f) => quote!(::std::option::Option::Some(#f)),
            None => quote!(::std::option::Option::None),
        };
        Ok(vec![quote!(::ratchet_formal::prop::ActionStmt {
            severity: ::ratchet_formal::prop::ActionSeverity::#sev,
            message: #msg_ts,
            args: vec![#(#args_ts),*],
            finish: #fin_ts,
            guard: None,
        })])
    }

    /// Action block after a statement body:
    /// `;` (none), `pass_stmt;`, `else fail_stmt;`,
    /// `pass_stmt else fail_stmt;`, begin/end forms.
    /// Cover takes pass only; restrict none (caller
    /// checks restrict before calling with action
    /// present); deferred immediate takes a single
    /// unguarded call per side. Returns ActionBlock
    /// token expression.
    fn action_block(
        &mut self,
        kind: &str,
        form: &str,
    ) -> syn::Result<TokenStream2> {
        if self.eat_punct(';') {
            return Ok(quote!(::std::option::Option::None));
        }
        let mut pass: Vec<TokenStream2> = Vec::new();
        let mut fail: Vec<TokenStream2> = Vec::new();
        if self.eat_ident("else") {
            fail = self.action_stmt()?;
            self.eat_punct(';');
        } else {
            pass = self.action_stmt()?;
            if self.eat_ident("else") {
                fail = self.action_stmt()?;
            }
            self.eat_punct(';');
        }
        if kind == "Cover" && !fail.is_empty() {
            return Err(self.refused(
                "cover action block else fail statement (cover takes a pass statement only)",
            ));
        }
        if matches!(form, "DeferredZero" | "DeferredFinal")
            && (pass.len() > 1 || fail.len() > 1)
        {
            return Err(self.refused(
                "deferred immediate action block with multiple statements (IEEE 1800 deferred assertions take a single subroutine call per side)",
            ));
        }
        if pass.is_empty() && fail.is_empty() {
            return Ok(quote!(::std::option::Option::None));
        }
        Ok(quote!(::std::option::Option::Some(::ratchet_formal::prop::ActionBlock {
            pass: vec![#(#pass),*],
            fail: vec![#(#fail),*],
        })))
    }

    /// Temporal-construct scan for immediate/deferred
    /// expressions: any temporal operator, sequence
    /// reference, or .triggered refuses by name.
    fn check_immediate_tokens(
        &self,
        toks: &[proc_macro2::TokenTree],
        kind: &str,
    ) -> syn::Result<()> {
        fn scan(
            p: &SvaParser,
            toks: &[proc_macro2::TokenTree],
            kind: &str,
            depth: usize,
        ) -> syn::Result<()> {
            let mut prev_punct: Option<char> = None;
            for t in toks {
                match t {
                    proc_macro2::TokenTree::Group(g) => {
                        // Repetition brackets are a Group:
                        // [*n] / [->n] / [=n] temporal.
                        if g.delimiter() == proc_macro2::Delimiter::Bracket {
                            let inner: Vec<_> = g.stream().into_iter().collect();
                            let first = match inner.first() {
                                Some(proc_macro2::TokenTree::Punct(punct)) => Some(punct.as_char()),
                                _ => None,
                            };
                            let what = match first {
                                Some('*') => Some("[*n] repetition"),
                                Some('-') => Some("[->n] goto repetition"),
                                Some('=') => Some("[=n] non-consecutive repetition"),
                                _ => None,
                            };
                            if let Some(what) = what {
                                return Err(p.refused(&format!(
                                    "temporal {what} in immediate/deferred {kind} expression (boolean window-0 expression only; use {kind} property (@(posedge clk) ...))"
                                )));
                            }
                        }
                        scan(p, &g.stream().into_iter().collect::<Vec<_>>(), kind, depth)?;
                        prev_punct = None;
                    }
                    proc_macro2::TokenTree::Punct(punct) => {
                        let c = punct.as_char();
                        let temporal = match (prev_punct, c) {
                            (Some('#'), '#') => Some("## delay"),
                            (Some('|'), '-') => Some("|-> implication"),
                            (Some('|'), '=') => Some("|=> implication"),
                            (Some('#'), '-') => Some("#-# followed-by"),
                            (Some('#'), '=') => Some("#=# followed-by"),
                            (Some('['), '*') => Some("[*n] repetition"),
                            (Some('['), '-') => Some("[->n] goto repetition"),
                            (Some('['), '=') => {
                                Some("[=n] non-consecutive repetition")
                            }
                            _ => None,
                        };
                        if let Some(what) = temporal {
                            return Err(p.refused(&format!(
                                "temporal {what} in immediate/deferred {kind} expression (boolean window-0 expression only; use {kind} property (@(posedge clk) ...))"
                            )));
                        }
                        if c == '.' {
                            return Err(p.refused(&format!(
                                "sequence .triggered/.matched/method in immediate/deferred {kind} expression (boolean window-0 expression only)"
                            )));
                        }
                        if c == '@' {
                            return Err(p.refused(&format!(
                                "clocking event in immediate/deferred {kind} expression (boolean window-0 expression only; multi-clock forms are concurrent property authoring)"
                            )));
                        }
                        prev_punct = Some(c);
                    }
                    proc_macro2::TokenTree::Ident(id) => {
                        let name = id.to_string();
                        let temporal = matches!(
                            name.as_str(),
                            "s_eventually"
                                | "always"
                                | "until"
                                | "s_until"
                                | "until_with"
                                | "s_until_with"
                                | "nexttime"
                                | "s_nexttime"
                                | "intersect"
                                | "throughout"
                                | "within"
                                | "first_match"
                                | "triggered"
                                | "matched"
                                | "implies"
                                | "iff"
                                | "disable"
                        ) && !p.census.iter().any(|c| c == &name);
                        if temporal {
                            return Err(p.refused(&format!(
                                "temporal `{name}` in immediate/deferred {kind} expression (boolean window-0 expression only; use {kind} property (@(posedge clk) ...))"
                            )));
                        }
                        if p.sequences.contains_key(&name) {
                            return Err(p.refused(&format!(
                                "sequence `{name}` in immediate/deferred {kind} expression (boolean window-0 expression only)"
                            )));
                        }
                        if depth < 4 {
                            if let Some((_, body)) = p.specs.get(&name) {
                                scan(p, body, kind, depth + 1)?;
                            }
                            if let Some(decl) = p.lets.get(&name) {
                                scan(p, &decl.body, kind, depth + 1)?;
                            }
                        }
                        prev_punct = None;
                    }
                    proc_macro2::TokenTree::Literal(_) => {
                        prev_punct = None;
                    }
                }
            }
            Ok(())
        }
        scan(self, toks, kind, 0)
    }
}

/// Expand `sva! { ... }` to `Vec<ratchet_formal::prop::NamedProp>`.
pub fn expand_sva(input: TokenStream2) -> syn::Result<TokenStream2> {
    let out = expand_sva_props(input)?;
    Ok(quote!(vec![#(#out),*]))
}

fn expand_sva_props(input: TokenStream2) -> syn::Result<Vec<TokenStream2>> {
    Ok(expand_sva_props_ctx(input, SvaContext::default())?.props)
}

fn expand_sva_props_ctx(
    input: TokenStream2,
    ctx: SvaContext,
) -> syn::Result<SvaExpandOut> {
    let mut p = SvaParser {
        toks: input.into_iter().collect(),
        pos: 0,
        census: ctx.census.clone(),
        sequences: ctx.sequences.clone(),
        specs: ctx.specs.clone(),
        lets: ctx.lets.clone(),
        spec_stack: Vec::new(),
        params: ctx.params.clone(),
        clockings: ctx.clockings.clone(),
    };
    let mut out: Vec<TokenStream2> = Vec::new();
    // Default clocking / clocking blocks / default
    // disable (2026-12-27): sugar over the single tick.
    // A default clocking lets later concurrent
    // statements omit `@(posedge clk)`; a named
    // clocking block may be spelled `@name` /
    // `@(name)` in the clock position; a default
    // disable applies to later concurrent statements
    // without an explicit `disable iff` (explicit
    // overrides, IEEE 1800 16.15, Verilator-checked).
    let mut default_clocking: Option<(String, String)> =
        ctx.default_clocking.clone();
    let mut checkers: std::collections::HashMap<String, SvaChecker> =
        ctx.checkers.clone();
    let checker_stack: Vec<String> = ctx.checker_stack.clone();
    let mut default_disable: Option<Vec<proc_macro2::TokenTree>> =
        ctx.default_disable.clone();
    let mut instantiated: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    // (checker name, out range) of declaration
    // packaging emitted in this scope; suppressed at
    // the end for checkers instantiated in this block.
    let mut decl_ranges: Vec<(String, usize, usize)> = Vec::new();
    let mut instance_names: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    while p.peek().is_some() {
        if p.eat_punct(';') {
            continue;
        }
        if p.eat_ident("census") {
            let mut sub = p.group()?;
            while sub.peek().is_some() {
                match sub.next() {
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        let nm = id.to_string();
                        if checkers.contains_key(&nm)
                            || instance_names.contains(&nm)
                        {
                            return Err(p.err(format!(
                                "sva!: census leaf `{nm}` shadows a checker/instance binding (named refusal)"
                            )));
                        }
                        p.census.push(nm)
                    }
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == ',' => {}
                    other => {
                        return Err(p.err(format!(
                            "sva!: bad census list entry {:?} (named refusal)",
                            other.map(|t| t.to_string())
                        )))
                    }
                }
            }
            p.expect_punct(';')?;
            continue;
        }
        // In-block parameter/localparam constant
        // declarations (2026-12-27 const-expr bounds):
        // `parameter [int] NAME = const-expr [, NAME =
        // const-expr]* ;` — later assignments may use
        // earlier parameters. A label spelled
        // `parameter:` stays a statement label.
        if (p.peek_ident("parameter") || p.peek_ident("localparam"))
            && !matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == ':')
        {
            let kw = if p.eat_ident("parameter") {
                "parameter"
            } else {
                p.expect_ident("localparam")?;
                "localparam"
            };
            if matches!(p.peek(), Some(proc_macro2::TokenTree::Ident(id))
                if matches!(id.to_string().as_str(),
                    "int" | "integer" | "logic" | "bit" | "reg"
                        | "wire" | "time" | "var")
                    && matches!(p.toks.get(p.pos + 1),
                        Some(proc_macro2::TokenTree::Ident(_))))
            {
                p.pos += 1;
            }
            if matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Bracket)
            {
                return Err(p.refused(&format!(
                    "packed-dimension {kw} declaration (scalar integer parameters only)"
                )));
            }
            let mut stmt: Vec<proc_macro2::TokenTree> = Vec::new();
            while let Some(t) = p.peek().cloned() {
                if matches!(&t, proc_macro2::TokenTree::Punct(punct)
                    if punct.as_char() == ';')
                {
                    break;
                }
                stmt.push(p.next().unwrap());
            }
            p.expect_punct(';')?;
            if stmt.is_empty() {
                return Err(p.err(format!(
                    "sva!: {kw} declaration with no assignment (named refusal)"
                )));
            }
            for part in SvaParser::split_commas(&stmt) {
                let name = match part.first() {
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        id.to_string()
                    }
                    _ => {
                        return Err(p.err(format!(
                            "sva!: {kw} name expected in sva! DSL (named refusal)"
                        )))
                    }
                };
                if p.params.contains_key(&name)
                    || p.census.contains(&name)
                    || p.sequences.contains_key(&name)
                    || p.specs.contains_key(&name)
                    || p.lets.contains_key(&name)
                    || p.clockings.contains_key(&name)
                    || checkers.contains_key(&name)
                    || instance_names.contains(&name)
                {
                    return Err(p.err(format!(
                        "sva!: {kw} `{name}` shadows an existing binding (named refusal)"
                    )));
                }
                if !matches!(part.get(1),
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == '=')
                    || matches!(part.get(2),
                        Some(proc_macro2::TokenTree::Punct(punct))
                            if punct.as_char() == '=')
                {
                    return Err(p.err(format!(
                        "sva!: {kw} `{name}` needs `= <const-expr>` (named refusal)"
                    )));
                }
                let mut sub = SvaParser {
                    toks: part[2..].to_vec(),
                    pos: 0,
                    census: p.census.clone(),
                    sequences: p.sequences.clone(),
                    specs: p.specs.clone(),
                    lets: p.lets.clone(),
                    spec_stack: p.spec_stack.clone(),
                    params: p.params.clone(),
                    clockings: p.clockings.clone(),
                };
                let v = sub.bound_expr()?;
                if sub.peek().is_some() {
                    return Err(sub.trailing_refusal(&format!(
                        "{kw} `{name}` initializer"
                    )));
                }
                p.params.insert(name, v);
            }
            continue;
        }
        if p.peek_ident("function")
            && !matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == ':')
        {
            p.parse_function_decl()?;
            continue;
        }

        // IEEE let declaration (2026-12-27):
        // `let name[(formals)] = expression;` — formals
        // as sequence/property ports (typed/untyped/
        // sequence/property, defaults, named/empty
        // actuals, bare reference when all defaulted).
        // Expansion is formal substitution + ordinary
        // parse, identical to the inline spelling in
        // boolean/sequence/property and arithmetic
        // position. A label spelled `let:` stays a
        // statement label.
        if p.peek_ident("let")
            && !matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == ':')
        {
            p.pos += 1;
            let name = match p.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => {
                    return Err(p.err(
                        "sva!: let name expected in sva! DSL (named refusal)"
                            .into(),
                    ))
                }
            };
            if p.lets.contains_key(&name)
                || p.census.contains(&name)
                || p.sequences.contains_key(&name)
                || p.specs.contains_key(&name)
                || p.params.contains_key(&name)
                || p.clockings.contains_key(&name)
                || checkers.contains_key(&name)
                || instance_names.contains(&name)
            {
                return Err(p.err(format!(
                    "sva!: let `{name}` shadows an existing binding (named refusal)"
                )));
            }
            let formals = if matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
            {
                let arg_toks: Vec<proc_macro2::TokenTree> = match p.next() {
                    Some(proc_macro2::TokenTree::Group(g)) => {
                        g.stream().into_iter().collect()
                    }
                    _ => unreachable!(),
                };
                p.parse_formals(&arg_toks, &name)?
            } else {
                Vec::new()
            };
            if !p.eat_punct('=')
                || matches!(p.peek(), Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == '=')
            {
                return Err(p.err(format!(
                    "sva!: let `{name}` needs `= <expression>` (named refusal)"
                )));
            }
            let mut body: Vec<proc_macro2::TokenTree> = Vec::new();
            while let Some(t) = p.peek().cloned() {
                if matches!(&t, proc_macro2::TokenTree::Punct(punct)
                    if punct.as_char() == ';')
                {
                    break;
                }
                body.push(p.next().unwrap());
            }
            p.expect_punct(';')?;
            if body.is_empty() {
                return Err(p.err(format!(
                    "sva!: let `{name}` body is empty (named refusal)"
                )));
            }
            let decl = SvaDecl {
                property: false,
                formals,
                locals: Vec::new(),
                body,
            };
            p.lets.insert(name.clone(), decl);
            // Validate at the declaration (dummy actuals,
            // as sequence/property declarations) so a
            // malformed or recursive body refuses here,
            // not at first use.
            {
                let decl = p.lets.get(&name).cloned().unwrap();
                let mut validator = SvaParser {
                    toks: Vec::new(),
                    pos: 0,
                    census: {
                        let mut c = p.census.clone();
                        c.extend(decl.formals.iter().map(|f| f.name.clone()));
                        c
                    },
                    sequences: p.sequences.clone(),
                    specs: p.specs.clone(),
                    lets: p.lets.clone(),
                    spec_stack: Vec::new(),
                    params: p.params.clone(),
                    clockings: p.clockings.clone(),
                };
                let dummy: Vec<Vec<proc_macro2::TokenTree>> = decl
                    .formals
                    .iter()
                    .map(|f| match &f.default {
                        Some(d) => d.clone(),
                        None if f.kind == "data" => {
                            vec![proc_macro2::TokenTree::Literal(
                                proc_macro2::Literal::i64_unsuffixed(1),
                            )]
                        }
                        None => vec![proc_macro2::TokenTree::Ident(
                            proc_macro2::Ident::new(
                                &f.name,
                                proc_macro2::Span::call_site(),
                            ),
                        )],
                    })
                    .collect();
                validator.expand_let(&name, Some(dummy))?;
            }
            continue;
        }
        // Clocking / default clocking / default disable
        // declarations (2026-12-27). Labels spelled
        // `default:` / `clocking:` stay statement labels.
        if (p.peek_ident("default") || p.peek_ident("clocking"))
            && !matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == ':')
        {
            let is_default = p.eat_ident("default");
            if is_default && p.peek_ident("disable") {
                // `default disable iff <expr>;` (the
                // parenthesized spelling is an ordinary
                // parenthesized expression here).
                if default_disable.is_some() {
                    return Err(p.refused(
                        "second default disable iff declaration (only one per sva! block; IEEE 1800 16.15)",
                    ));
                }
                p.pos += 1;
                p.expect_ident("iff")?;
                let mut body: Vec<proc_macro2::TokenTree> = Vec::new();
                while let Some(t) = p.peek().cloned() {
                    if matches!(&t, proc_macro2::TokenTree::Punct(punct)
                        if punct.as_char() == ';')
                    {
                        break;
                    }
                    body.push(p.next().unwrap());
                }
                p.expect_punct(';')?;
                if body.is_empty() {
                    return Err(p.err(
                        "sva!: default disable iff with no expression (named refusal)"
                            .into(),
                    ));
                }
                // Validate the condition now.
                {
                    let mut sub = SvaParser {
                        toks: body.clone(),
                        pos: 0,
                        census: p.census.clone(),
                        sequences: p.sequences.clone(),
                        specs: p.specs.clone(),
                        lets: p.lets.clone(),
                        spec_stack: Vec::new(),
                        params: p.params.clone(),
                        clockings: p.clockings.clone(),
                    };
                    sub.prop()?;
                    if sub.peek().is_some() {
                        return Err(sub
                            .trailing_refusal("default disable iff expression"));
                    }
                }
                default_disable = Some(body);
                continue;
            }
            if !p.eat_ident("clocking") {
                return Err(p.trailing_refusal(
                    "default declaration (expected `default clocking` or `default disable iff`)",
                ));
            }
            if is_default && default_clocking.is_some() {
                return Err(p.refused(
                    "second default clocking block (only one per sva! block; IEEE 1800 14.12)",
                ));
            }
            // Optional clocking name, then the event.
            let mut cb_name: Option<String> = None;
            if let Some(proc_macro2::TokenTree::Ident(id)) = p.peek().cloned() {
                cb_name = Some(id.to_string());
                p.pos += 1;
            }
            if let Some(name) = &cb_name {
                if p.clockings.contains_key(name)
                    || p.census.contains(name)
                    || p.sequences.contains_key(name)
                    || p.specs.contains_key(name)
                    || p.lets.contains_key(name)
                    || p.params.contains_key(name)
                    || checkers.contains_key(name)
                    || instance_names.contains(name)
                {
                    return Err(p.err(format!(
                        "sva!: clocking `{name}` shadows an existing binding (named refusal)"
                    )));
                }
            }
            if !p.eat_punct('@') {
                return Err(p.trailing_refusal(
                    "clocking declaration (expected `@(posedge sig)`)",
                ));
            }
            let clock = p.group()?;
            let event = p.clock_event(&clock.toks.clone())?;
            p.expect_punct(';')?;
            // Clocking items (input/output skews, signal
            // lists) are outside the fragment: the tick
            // has no skew/sampling model. Refuse by name.
            let mut items: Vec<proc_macro2::TokenTree> = Vec::new();
            loop {
                match p.peek().cloned() {
                    None => {
                        return Err(p.err(
                            "sva!: clocking declaration (expected endclocking; named refusal)"
                                .into(),
                        ))
                    }
                    Some(proc_macro2::TokenTree::Ident(id))
                        if id.to_string() == "endclocking" =>
                    {
                        p.pos += 1;
                        break;
                    }
                    Some(t) => {
                        items.push(t);
                        p.pos += 1;
                    }
                }
            }
            if !items.is_empty() {
                return Err(p.refused(
                    "clocking block items (input/output skews and signal lists; the single tick has no skew model)",
                ));
            }
            if p.eat_punct(':') {
                match p.next() {
                    Some(proc_macro2::TokenTree::Ident(id))
                        if Some(id.to_string()) == cb_name => {}
                    other => {
                        return Err(p.err(format!(
                            "sva!: endclocking label {:?} does not match clocking {:?} (named refusal)",
                            other.map(|t| t.to_string()),
                            cb_name
                        )))
                    }
                }
            }
            p.eat_punct(';');
            if let Some(name) = cb_name {
                p.clockings.insert(name, event.clone());
            }
            if is_default {
                default_clocking = Some(event);
            }
            continue;
        }
        // Checker declaration (IEEE 1800 17, 2026-12-27
        // multi-clock/checker authoring; instantiation
        // same day): `checker name [(formals)];
        // statements endchecker [: name]`. Formals are
        // census ports for the body (`input logic clk2`,
        // `req`, `b = grant` default actual); body
        // statements expand by the ordinary sva! grammar
        // in the declaration scope + formals. The
        // declaration is stored as a template for
        // instantiation (below); if never instantiated
        // in this block its statements flatten wrapped
        // in Prop::InChecker (native-SVA only packaging),
        // if instantiated the packaging is suppressed
        // and each instance expands inline.
        if p.peek_ident("checker")
            && !matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == ':')
        {
            p.pos += 1;
            let name = match p.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => {
                    return Err(p.err(
                        "sva!: checker name expected in sva! DSL (named refusal)"
                            .into(),
                    ))
                }
            };
            if checkers.contains_key(&name)
                || p.census.contains(&name)
                || p.sequences.contains_key(&name)
                || p.specs.contains_key(&name)
                || p.lets.contains_key(&name)
                || p.params.contains_key(&name)
                || p.clockings.contains_key(&name)
                || instance_names.contains(&name)
            {
                return Err(p.err(format!(
                    "sva!: checker `{name}` shadows an existing binding (named refusal)"
                )));
            }
            let mut formals: Vec<SvaFormal> = Vec::new();
            if matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
            {
                let arg_toks: Vec<proc_macro2::TokenTree> = match p.next() {
                    Some(proc_macro2::TokenTree::Group(g)) => {
                        g.stream().into_iter().collect()
                    }
                    _ => unreachable!(),
                };
                if !arg_toks.is_empty() {
                    for part in SvaParser::split_commas(&arg_toks) {
                        if part.is_empty() {
                            return Err(p.err(format!(
                                "sva!: empty formal in checker `{name}` port list (named refusal)"
                            )));
                        }
                        // [input] [type] name [= default];
                        // output/inout/ref and packed
                        // dimensions refuse by name.
                        let eq = part.iter().position(|t| {
                            matches!(t, proc_macro2::TokenTree::Punct(punct)
                                if punct.as_char() == '=')
                        });
                        let (head, default) = match eq {
                            Some(k)
                                if !matches!(part.get(k + 1),
                                    Some(proc_macro2::TokenTree::Punct(punct))
                                        if punct.as_char() == '=') =>
                            {
                                let d = part[k + 1..].to_vec();
                                if d.is_empty() {
                                    return Err(p.err(format!(
                                        "sva!: checker formal default actual missing in checker `{name}` (named refusal)"
                                    )));
                                }
                                (&part[..k], Some(d))
                            }
                            _ => (&part[..], None),
                        };
                        if head.iter().any(|t| matches!(t,
                            proc_macro2::TokenTree::Group(g)
                                if g.delimiter() == proc_macro2::Delimiter::Bracket))
                        {
                            return Err(p.refused(&format!(
                                "packed-dimension checker formal in checker `{name}` (scalar ports only; widths come from the binding)"
                            )));
                        }
                        let idents: Vec<String> = head
                            .iter()
                            .filter_map(|t| match t {
                                proc_macro2::TokenTree::Ident(id) => {
                                    Some(id.to_string())
                                }
                                _ => None,
                            })
                            .collect();
                        if idents.iter().any(|i| {
                            matches!(i.as_str(), "output" | "inout" | "ref")
                        }) {
                            return Err(p.refused(&format!(
                                "directional checker formal (output/inout/ref) in checker `{name}` (input ports only)"
                            )));
                        }
                        if head.len() != idents.len() || idents.is_empty() {
                            return Err(p.refused(&format!(
                                "checker formal form in checker `{name}` (spell [input] [logic] name [= default])"
                            )));
                        }
                        let formal = idents.last().cloned().unwrap();
                        if idents.len() > 3
                            || idents[..idents.len() - 1].iter().any(|i| {
                                !matches!(
                                    i.as_str(),
                                    "input" | "logic" | "bit" | "reg" | "wire"
                                        | "int" | "integer" | "time" | "var"
                                        | "signed" | "unsigned"
                                )
                            })
                        {
                            return Err(p.refused(&format!(
                                "checker formal form in checker `{name}` (spell [input] [logic] name [= default])"
                            )));
                        }
                        if formals.iter().any(|f| f.name == formal) {
                            return Err(p.err(format!(
                                "sva!: checker formal `{formal}` declared twice in checker `{name}` (named refusal)"
                            )));
                        }
                        formals.push(SvaFormal {
                            name: formal,
                            kind: "data",
                            default,
                        });
                    }
                }
            }
            if !p.eat_punct(';') {
                return Err(p.trailing_refusal(&format!(
                    "checker `{name}` declaration header"
                )));
            }
            // Body tokens up to endchecker; nested checker
            // declarations refuse by name (instantiating
            // an earlier checker in the body is supported
            // and expands inline).
            let mut body: Vec<proc_macro2::TokenTree> = Vec::new();
            loop {
                match p.peek().cloned() {
                    None => {
                        return Err(p.err(format!(
                            "sva!: checker `{name}` declaration (expected endchecker; named refusal)"
                        )))
                    }
                    Some(proc_macro2::TokenTree::Ident(id))
                        if id.to_string() == "endchecker" =>
                    {
                        p.pos += 1;
                        break;
                    }
                    Some(proc_macro2::TokenTree::Ident(id))
                        if id.to_string() == "checker"
                            && !matches!(p.toks.get(p.pos + 1),
                                Some(proc_macro2::TokenTree::Punct(punct))
                                    if punct.as_char() == ':') =>
                    {
                        return Err(p.refused(&format!(
                            "nested checker declaration inside checker `{name}` (declare checkers at block level; instantiating an earlier checker in the body is supported)"
                        )));
                    }
                    Some(t) => {
                        body.push(t);
                        p.pos += 1;
                    }
                }
            }
            if p.eat_punct(':') {
                match p.next() {
                    Some(proc_macro2::TokenTree::Ident(id))
                        if id.to_string() == name => {}
                    other => {
                        return Err(p.err(format!(
                            "sva!: endchecker label {:?} does not match checker `{name}` (named refusal)",
                            other.map(|t| t.to_string())
                        )))
                    }
                }
            }
            p.eat_punct(';');
            // An unused formal would silently drop from
            // the emitted checker ports / instance
            // actuals: refuse by name. Use in another
            // formal's default counts.
            fn tok_mentions(
                toks: &[proc_macro2::TokenTree],
                name: &str,
            ) -> bool {
                toks.iter().any(|t| match t {
                    proc_macro2::TokenTree::Ident(id) => {
                        id.to_string() == name
                    }
                    proc_macro2::TokenTree::Group(g) => tok_mentions(
                        &g.stream().into_iter().collect::<Vec<_>>(),
                        name,
                    ),
                    _ => false,
                })
            }
            for formal in &formals {
                let used = tok_mentions(&body, &formal.name)
                    || formals.iter().any(|f| {
                        f.default
                            .as_ref()
                            .is_some_and(|d| tok_mentions(d, &formal.name))
                    });
                if !used {
                    return Err(p.refused(&format!(
                        "unused checker formal `{}` in checker `{name}` (formals are census ports; an unused formal would drop from the emitted checker)",
                        formal.name
                    )));
                }
            }
            // Store the template (declaration scope; the
            // checker sees itself so recursive
            // instantiation refuses by name, and earlier
            // checkers so nested instantiation expands).
            let mut template = SvaChecker {
                formals,
                body: body.clone(),
                census: p.census.clone(),
                sequences: p.sequences.clone(),
                specs: p.specs.clone(),
                lets: p.lets.clone(),
                params: p.params.clone(),
                clockings: p.clockings.clone(),
                checkers: checkers.clone(),
            };
            template
                .checkers
                .insert(name.clone(), template.clone());
            checkers.insert(name.clone(), template.clone());
            // Expand the body in the declaration scope +
            // formals for the declaration packaging
            // (suppressed later if instantiated). The
            // outer default clocking/disable do not leak
            // into the checker scope.
            let mut census = template.census.clone();
            for f in &template.formals {
                if !census.contains(&f.name) {
                    census.push(f.name.clone());
                }
            }
            let inner = expand_sva_props_ctx(
                body.into_iter().collect(),
                SvaContext {
                    census,
                    sequences: template.sequences.clone(),
                    specs: template.specs.clone(),
                    lets: template.lets.clone(),
                    params: template.params.clone(),
                    clockings: template.clockings.clone(),
                    checkers: template.checkers.clone(),
                    checker_stack: {
                        let mut st = checker_stack.clone();
                        st.push(name.clone());
                        st
                    },
                    default_clocking: None,
                    default_disable: None,
                },
            )?;
            if inner.props.is_empty() {
                return Err(p.err(format!(
                    "sva!: checker `{name}` body has no statements (named refusal)"
                )));
            }
            instantiated.extend(inner.instantiated);
            let start = out.len();
            for np in inner.props {
                out.push(quote!(::ratchet_formal::prop::NamedProp {
                    prop: ::ratchet_formal::prop::Prop::InChecker(
                        #name.to_string(),
                        Box::new((#np).prop)
                    ),
                    ..#np
                }));
            }
            decl_ranges.push((name.clone(), start, out.len()));
            continue;
        }
        if p.eat_ident("spec") {
            let name = match p.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => {
                    return Err(p.err(
                        "sva!: spec name expected in sva! DSL (named refusal)"
                            .into(),
                    ))
                }
            };
            let mut params: Vec<String> = Vec::new();
            {
                let mut sub = p.group()?;
                while sub.peek().is_some() {
                    match sub.next() {
                        Some(proc_macro2::TokenTree::Ident(id)) => {
                            params.push(id.to_string())
                        }
                        Some(proc_macro2::TokenTree::Punct(punct))
                            if punct.as_char() == ',' => {}
                        other => {
                            return Err(p.err(format!(
                                "sva!: bad spec parameter list entry {:?} (named refusal)",
                                other.map(|t| t.to_string())
                            )))
                        }
                    }
                }
            }
            p.expect_punct('=')?;
            let mut body: Vec<proc_macro2::TokenTree> = Vec::new();
            while let Some(t) = p.peek().cloned() {
                if matches!(&t, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ';') {
                    break;
                }
                body.push(p.next().unwrap());
            }
            p.expect_punct(';')?;
            if p.lets.contains_key(&name)
                || p.sequences.contains_key(&name)
                || p.params.contains_key(&name)
                || p.clockings.contains_key(&name)
                || checkers.contains_key(&name)
                || instance_names.contains(&name)
            {
                return Err(p.err(format!(
                    "sva!: spec `{name}` shadows an existing binding (named refusal)"
                )));
            }
            if p.specs.insert(name.clone(), (params, body)).is_some() {
                return Err(p.err(format!(
                    "sva!: spec `{name}` defined twice (named refusal)"
                )));
            }
            continue;
        }
        if p.peek_ident("sequence") || p.peek_ident("property") {
            let is_property = p.peek_ident("property");
            // `property` as a declaration only when a name
            // follows; assert/assume/cover property is
            // handled below.
            let decl_form = matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Ident(_)));
            if decl_form {
                p.pos += 1;
                let kw = if is_property { "property" } else { "sequence" };
                let name = match p.next() {
                    Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                    _ => {
                        return Err(p.err(format!(
                            "sva!: {kw} name expected (named refusal)"
                        )))
                    }
                };
                if p.sequences.contains_key(&name)
                    || p.specs.contains_key(&name)
                    || p.lets.contains_key(&name)
                    || p.params.contains_key(&name)
                    || p.clockings.contains_key(&name)
                    || checkers.contains_key(&name)
                    || instance_names.contains(&name)
                {
                    return Err(p.err(format!(
                        "sva!: {kw} `{name}` defined twice (named refusal)"
                    )));
                }
                let formals = if matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
                    if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
                {
                    let arg_toks: Vec<proc_macro2::TokenTree> = match p.next() {
                        Some(proc_macro2::TokenTree::Group(g)) => {
                            g.stream().into_iter().collect()
                        }
                        _ => unreachable!(),
                    };
                    p.parse_formals(&arg_toks, &name)?
                } else {
                    Vec::new()
                };
                if !p.eat_punct(';') {
                    return Err(p.trailing_refusal(&format!(
                        "{kw} declaration header"
                    )));
                }
                // Body tokens up to endsequence/endproperty.
                let end_kw = if is_property {
                    "endproperty"
                } else {
                    "endsequence"
                };
                let mut body: Vec<proc_macro2::TokenTree> = Vec::new();
                loop {
                    match p.peek().cloned() {
                        None => {
                            return Err(p.err(format!(
                                "sva!: {kw} `{name}` declaration (expected {end_kw}; named refusal)"
                            )))
                        }
                        Some(proc_macro2::TokenTree::Ident(id))
                            if id.to_string() == end_kw =>
                        {
                            p.pos += 1;
                            break;
                        }
                        Some(t) => {
                            body.push(t);
                            p.pos += 1;
                        }
                    }
                }
                // Optional end label `: name` must match.
                if p.eat_punct(':') {
                    match p.next() {
                        Some(proc_macro2::TokenTree::Ident(id))
                            if id.to_string() == name => {}
                        other => {
                            return Err(p.err(format!(
                                "sva!: {end_kw} label {:?} does not match {kw} `{name}` (named refusal)",
                                other.map(|t| t.to_string())
                            )))
                        }
                    }
                }
                p.eat_punct(';');
                // Strip the body-terminating `;`.
                if matches!(body.last(), Some(proc_macro2::TokenTree::Punct(punct)) if punct.as_char() == ';')
                {
                    body.pop();
                }
                // Leading local variable declarations:
                // [local] [type] name [= expr] [, ..] ;
                let mut locals: Vec<(
                    String,
                    Option<Vec<proc_macro2::TokenTree>>,
                )> = Vec::new();
                loop {
                    let ident_at = |body: &[proc_macro2::TokenTree], i: usize| {
                        match body.get(i) {
                            Some(proc_macro2::TokenTree::Ident(id)) => {
                                Some(id.to_string())
                            }
                            _ => None,
                        }
                    };
                    let mut i = 0usize;
                    let mut is_local_decl = false;
                    if ident_at(&body, 0).as_deref() == Some("local") {
                        is_local_decl = true;
                        i = 1;
                        if let Some(t) = ident_at(&body, i) {
                            if matches!(
                                t.as_str(),
                                "int" | "integer" | "logic" | "bit" | "reg"
                                    | "wire" | "event" | "time" | "var"
                            ) {
                                i += 1;
                            }
                        }
                    } else if let Some(t) = ident_at(&body, 0) {
                        if matches!(
                            t.as_str(),
                            "int" | "integer" | "logic" | "bit" | "reg"
                                | "wire" | "event" | "time" | "var"
                        ) && ident_at(&body, 1).is_some()
                            && !p.census.contains(&t)
                        {
                            is_local_decl = true;
                            i = 1;
                        }
                    }
                    if !is_local_decl {
                        break;
                    }
                    // Packed dimensions refuse by name.
                    if matches!(body.get(i), Some(proc_macro2::TokenTree::Group(g))
                        if g.delimiter() == proc_macro2::Delimiter::Bracket)
                    {
                        return Err(p.refused(&format!(
                            "packed-dimension local variable in {kw} `{name}` (widths come from the census leaf)"
                        )));
                    }
                    // Statement up to `;`.
                    let semi = body[i..].iter().position(|t| {
                        matches!(t, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ';')
                    });
                    let semi = match semi {
                        Some(s) => i + s,
                        None => {
                            return Err(p.err(format!(
                                "sva!: local variable declaration in {kw} `{name}` (expected `;`; named refusal)"
                            )))
                        }
                    };
                    for part in SvaParser::split_commas(&body[i..semi]) {
                        let lname = match part.first() {
                            Some(proc_macro2::TokenTree::Ident(id)) => {
                                id.to_string()
                            }
                            _ => {
                                return Err(p.err(format!(
                                    "sva!: local variable name expected in {kw} `{name}` (named refusal)"
                                )))
                            }
                        };
                        if p.census.contains(&lname)
                            || formals.iter().any(|f| f.name == lname)
                            || locals.iter().any(|(n, _)| n == &lname)
                        {
                            return Err(p.err(format!(
                                "sva!: local variable `{lname}` shadows an existing binding in {kw} `{name}` (named refusal)"
                            )));
                        }
                        let init = if part.len() > 1 {
                            if matches!(part.get(1), Some(proc_macro2::TokenTree::Punct(punct)) if punct.as_char() == '=')
                                && !matches!(part.get(2), Some(proc_macro2::TokenTree::Punct(punct)) if punct.as_char() == '=')
                            {
                                Some(part[2..].to_vec())
                            } else {
                                return Err(p.trailing_refusal(&format!(
                                    "local variable `{lname}` declaration in {kw} `{name}`"
                                )));
                            }
                        } else {
                            None
                        };
                        locals.push((lname, init));
                    }
                    body = body[semi + 1..].to_vec();
                }
                if body.is_empty() {
                    return Err(p.err(format!(
                        "sva!: {kw} `{name}` body is empty (named refusal)"
                    )));
                }
                let decl = SvaDecl {
                    property: is_property,
                    formals,
                    locals,
                    body,
                };
                p.sequences.insert(name.clone(), decl);
                // Validate the declaration now (dummy
                // actuals = formal names, census extended
                // with them) so a malformed body refuses
                // at the declaration, not first instance.
                {
                    let decl = p.sequences.get(&name).cloned().unwrap();
                    let mut validator = SvaParser {
                        toks: Vec::new(),
                        pos: 0,
                        census: {
                            let mut c = p.census.clone();
                            c.extend(
                                decl.formals.iter().map(|f| f.name.clone()),
                            );
                            c
                        },
                        sequences: p.sequences.clone(),
                        specs: p.specs.clone(),
                        lets: p.lets.clone(),
                        spec_stack: Vec::new(),
                        params: p.params.clone(),
                        clockings: p.clockings.clone(),
                    };
                    // Dummy actuals: the default when
                    // present (a data default may spell a
                    // delay bound), else a literal for
                    // data formals, else the formal name
                    // as a census leaf.
                    let dummy: Vec<Vec<proc_macro2::TokenTree>> = decl
                        .formals
                        .iter()
                        .map(|f| match &f.default {
                            Some(d) => d.clone(),
                            None if f.kind == "data" => {
                                vec![proc_macro2::TokenTree::Literal(
                                    proc_macro2::Literal::i64_unsuffixed(1),
                                )]
                            }
                            None => vec![proc_macro2::TokenTree::Ident(
                                proc_macro2::Ident::new(
                                    &f.name,
                                    proc_macro2::Span::call_site(),
                                ),
                            )],
                        })
                        .collect();
                    validator.expand_decl(&name, Some(dummy))?;
                }
                continue;
            }
        }
        // Statement-level $ assertion control tasks
        // refuse by name.
        if p.peek_punct('$') {
            let save = p.pos;
            p.pos += 1;
            let fname = match p.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => String::new(),
            };
            p.pos = save;
            return Err(p.refused(&format!(
                "${fname} assertion control/system task at statement level"
            )));
        }
        // Checker instantiation (IEEE 1800 17):
        // `chk u1 (.a(req), .b(grant)), u2 (reset, req);`
        // Positional / named `.formal(expr)` / empty =
        // default actuals, formal defaults; the body
        // expands by formal substitution in the
        // declaration scope (actuals resolve against the
        // instance scope census), identical to the
        // inline spelling on every route, statement
        // names prefixed `instance.`. A label spelled
        // with the checker name (`chk: assert ...`)
        // stays a label. Parameter overrides and array
        // instance ranges refuse by name.
        if let Some(proc_macro2::TokenTree::Ident(id)) = p.peek().cloned() {
            let nm = id.to_string();
            let label_form = matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == ':');
            if checkers.contains_key(&nm) && !label_form {
                if checker_stack.iter().any(|n| n == &nm) {
                    return Err(p.err(format!(
                        "sva!: recursive checker instantiation `{nm}` (expansion cycle {} -> {nm}; named refusal)",
                        checker_stack.join(" -> ")
                    )));
                }
                if checker_stack.len() >= 16 {
                    return Err(p.err(format!(
                        "sva!: checker instantiation depth cap 16 exceeded at `{nm}` (named refusal)"
                    )));
                }
                let template = checkers.get(&nm).cloned().unwrap();
                p.pos += 1;
                if p.peek_punct('#') {
                    return Err(p.refused(&format!(
                        "checker parameter override `#{nm}(..)` / `{nm} #(..)` (checker parameters are in-block parameter declarations; no override surface)"
                    )));
                }
                loop {
                    let inst = match p.next() {
                        Some(proc_macro2::TokenTree::Ident(id)) => {
                            id.to_string()
                        }
                        Some(proc_macro2::TokenTree::Group(g))
                            if g.delimiter()
                                == proc_macro2::Delimiter::Parenthesis =>
                        {
                            return Err(p.refused(&format!(
                                "unnamed checker instantiation `{nm}(..)` (spell `{nm} instance_name (..)`)"
                            )));
                        }
                        other => {
                            return Err(p.err(format!(
                                "sva!: checker instance name expected after `{nm}`, got {:?} (named refusal)",
                                other.map(|t| t.to_string())
                            )));
                        }
                    };
                    if instance_names.contains(&inst)
                        || checkers.contains_key(&inst)
                        || p.census.contains(&inst)
                        || p.sequences.contains_key(&inst)
                        || p.specs.contains_key(&inst)
                        || p.lets.contains_key(&inst)
                        || p.params.contains_key(&inst)
                        || p.clockings.contains_key(&inst)
                    {
                        return Err(p.err(format!(
                            "sva!: checker instance `{inst}` shadows an existing binding or duplicates an instance name (named refusal)"
                        )));
                    }
                    instance_names.insert(inst.clone());
                    if matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
                        if g.delimiter() == proc_macro2::Delimiter::Bracket)
                    {
                        return Err(p.refused(&format!(
                            "checker array instance range `{nm} {inst} [..]` (instantiate each element by name)"
                        )));
                    }
                    // Port connections optional when every
                    // formal has a default (or none).
                    let actuals: Vec<Vec<proc_macro2::TokenTree>> =
                        if matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
                            if g.delimiter()
                                == proc_macro2::Delimiter::Parenthesis)
                        {
                            let arg_toks: Vec<proc_macro2::TokenTree> =
                                match p.next() {
                                    Some(proc_macro2::TokenTree::Group(g)) => {
                                        g.stream().into_iter().collect()
                                    }
                                    _ => unreachable!(),
                                };
                            if arg_toks.is_empty() {
                                Vec::new()
                            } else {
                                SvaParser::split_commas(&arg_toks)
                            }
                        } else {
                            Vec::new()
                        };
                    let decl = SvaDecl {
                        property: false,
                        formals: template.formals.clone(),
                        locals: Vec::new(),
                        body: template.body.clone(),
                    };
                    let args =
                        p.resolve_actuals(&nm, &decl, Some(actuals))?;
                    let mut expanded = Vec::new();
                    p.substitute_formals(
                        &nm,
                        &template.body,
                        &template.formals,
                        &args,
                        &mut expanded,
                    )?;
                    // Declaration scope for the body,
                    // instance scope for the actuals:
                    // census union; sequences/specs/lets/
                    // params/clockings merge with the
                    // declaration scope winning conflicts.
                    let mut census = template.census.clone();
                    for c in &p.census {
                        if !census.contains(c) {
                            census.push(c.clone());
                        }
                    }
                    let mut sequences = p.sequences.clone();
                    sequences.extend(template.sequences.clone());
                    let mut specs = p.specs.clone();
                    specs.extend(template.specs.clone());
                    let mut lets = p.lets.clone();
                    lets.extend(template.lets.clone());
                    let mut params = p.params.clone();
                    params.extend(template.params.clone());
                    let mut clockings = p.clockings.clone();
                    clockings.extend(template.clockings.clone());
                    let inner = expand_sva_props_ctx(
                        expanded.into_iter().collect(),
                        SvaContext {
                            census,
                            sequences,
                            specs,
                            lets,
                            params,
                            clockings,
                            checkers: template.checkers.clone(),
                            checker_stack: {
                                let mut st = checker_stack.clone();
                                st.push(nm.clone());
                                st
                            },
                            default_clocking: None,
                            default_disable: None,
                        },
                    )?;
                    instantiated.insert(nm.clone());
                    instantiated.extend(inner.instantiated);
                    let total = inner.props.len();
                    for (i, np) in inner.props.into_iter().enumerate() {
                        out.push(quote!({
                            let __ratchet_np = #np;
                            ::ratchet_formal::prop::NamedProp {
                                name: Some(match __ratchet_np.name {
                                    Some(__n) => format!("{}.{}", #inst, __n),
                                    None if #total > 1 => {
                                        format!("{}.{}", #inst, #i)
                                    }
                                    None => #inst.to_string(),
                                }),
                                ..__ratchet_np
                            }
                        }));
                    }
                    if p.eat_punct(',') {
                        continue;
                    }
                    p.expect_punct(';')?;
                    break;
                }
                continue;
            }
            // Instantiation-shaped statement naming no
            // declared checker: refuse by name rather
            // than a generic expected-assert error.
            let inst_shaped = !label_form
                && p.keyword_refusal(&nm).is_none()
                && !matches!(
                    nm.as_str(),
                    "assert" | "assume" | "cover" | "restrict"
                        | "expect" | "sequence" | "property"
                        | "checker" | "let" | "spec" | "census"
                        | "clocking" | "default" | "parameter"
                        | "localparam" | "function" | "bind"
                        | "module" | "interface" | "program"
                        | "package" | "class" | "typedef"
                        | "enum" | "struct" | "union" | "generate"
                        | "initial" | "always" | "always_ff"
                        | "always_comb" | "always_latch" | "assign"
                        | "task" | "import" | "export" | "extends"
                        | "implements" | "virtual" | "static"
                        | "const" | "var" | "genvar" | "wire"
                        | "logic" | "bit" | "reg" | "int"
                        | "integer" | "time" | "event" | "input"
                        | "output" | "inout" | "ref" | "local"
                        | "untyped" | "signed" | "unsigned"
                )
                && matches!(p.toks.get(p.pos + 1),
                    Some(proc_macro2::TokenTree::Ident(_)))
                && matches!(p.toks.get(p.pos + 2),
                    Some(proc_macro2::TokenTree::Group(g))
                        if g.delimiter()
                            == proc_macro2::Delimiter::Parenthesis);
            if inst_shaped {
                return Err(p.refused(&format!(
                    "checker instantiation `{nm} ..` with no checker `{nm}` declared earlier in this sva! block (declare the checker before instantiating it)"
                )));
            }
        }
        // A label may spell a keyword (`weak: assert
        // property ...`); only unlabelled statement
        // keywords refuse here. restrict/expect are
        // supported statement forms, not refusals.
        let label_form = matches!(p.peek(), Some(proc_macro2::TokenTree::Ident(_)))
            && matches!(p.toks.get(p.pos + 1),
                Some(proc_macro2::TokenTree::Punct(punct))
                    if punct.as_char() == ':');
        if !label_form && !p.peek_ident("restrict") && !p.peek_ident("expect") {
            if let Some(e) = p.peek_keyword_refusal() {
                return Err(e);
            }
        }
        // optional label: ident ':'
        let mut label: Option<String> = None;
        if let Some(proc_macro2::TokenTree::Ident(id)) = p.peek().cloned() {
            let save = p.pos;
            p.pos += 1;
            if p.eat_punct(':') {
                label = Some(id.to_string());
            } else {
                p.pos = save;
            }
        }
        if !p.peek_ident("restrict") && !p.peek_ident("expect") {
            if let Some(e) = p.peek_keyword_refusal() {
                return Err(e);
            }
        }
        let kind = if p.eat_ident("assert") {
            "Assert"
        } else if p.eat_ident("assume") {
            "Assume"
        } else if p.eat_ident("cover") {
            "Cover"
        } else if p.eat_ident("restrict") {
            "Restrict"
        } else if p.eat_ident("expect") {
            "Expect"
        } else {
            return Err(p.err(format!(
                "sva!: expected assert/assume/cover/restrict property, cover sequence, immediate assert/assume/cover, expect, sequence, spec, or census in sva! DSL, got {:?} (named refusal)",
                p.peek().map(|t| t.to_string())
            )));
        };
        let kind_lower = kind.to_lowercase();
        // Statement form: property / sequence /
        // immediate / deferred. Expect takes the
        // property_spec group directly.
        let mut form = "Property";
        if kind == "Expect" {
            if !matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
            {
                return Err(p.trailing_refusal(
                    "expect statement (expected `expect (@(posedge clk) ...)` )",
                ));
            }
        } else if p.eat_ident("sequence") {
            if kind != "Cover" {
                return Err(p.refused(&format!(
                    "{kind_lower} sequence (only cover sequence; use {kind_lower} property (@(posedge clk) ...))"
                )));
            }
            form = "Sequence";
        } else if p.peek_punct('#') {
            if kind == "Restrict" {
                return Err(p.refused(
                    "deferred restrict assertion (restrict property (@(posedge clk) ...) only)",
                ));
            }
            p.pos += 1;
            match p.next() {
                Some(proc_macro2::TokenTree::Literal(l))
                    if l.to_string() == "0" =>
                {
                    form = "DeferredZero";
                }
                other => {
                    return Err(p.refused(&format!(
                        "deferred {kind_lower} #{} assertion (only #0 / final deferred forms)",
                        other.map(|t| t.to_string()).unwrap_or_default()
                    )))
                }
            }
        } else if p.eat_ident("final") {
            if kind == "Restrict" {
                return Err(p.refused(
                    "deferred restrict assertion (restrict property (@(posedge clk) ...) only)",
                ));
            }
            form = "DeferredFinal";
        } else if matches!(p.peek(), Some(proc_macro2::TokenTree::Group(g))
            if g.delimiter() == proc_macro2::Delimiter::Parenthesis)
        {
            if kind == "Restrict" {
                return Err(p.refused(
                    "immediate restrict assertion (restrict property (@(posedge clk) ...) only)",
                ));
            }
            form = "Immediate";
        } else if !p.eat_ident("property") {
            return Err(p.trailing_refusal(&format!(
                "{kind_lower} statement (expected `property`)"
            )));
        }
        let mut sub = p.group()?;
        sub.census = p.census.clone();
        sub.sequences = p.sequences.clone();
        sub.specs = p.specs.clone();
        sub.lets = p.lets.clone();
        sub.spec_stack = p.spec_stack.clone();
        let immediate = matches!(form, "Immediate" | "DeferredZero" | "DeferredFinal");
        let mut disable: Option<TokenStream2> = None;
        // Statement clocking event (multi-clock
        // authoring): non-`@(posedge clk)` wraps the
        // statement in Prop::Clocked (native-SVA only).
        let mut stmt_event: Option<(String, String)> = None;
        if immediate {
            // Boolean window-0 expression only.
            p.check_immediate_tokens(&sub.toks.clone(), &kind_lower)?;
        } else {
            // Clock: explicit `@(posedge sig)` /
            // `@(negedge sig)` / `@(edge sig)`, a declared
            // clocking block `@cb` / `@(cb)`, or omitted
            // under a default clocking declaration. A
            // non-single-tick event is multi-clock
            // authoring (Prop::Clocked, native-SVA only).
            if sub.eat_punct('@') {
                if let Some(proc_macro2::TokenTree::Ident(id)) =
                    sub.peek().cloned()
                {
                    // @cb form.
                    let cb = id.to_string();
                    match p.clockings.get(&cb) {
                        Some(ev) => stmt_event = Some(ev.clone()),
                        None => {
                            return Err(p.refused(&format!(
                                "clocking event @{cb} (no clocking block `{cb}` declared; spell @(posedge sig) or declare `clocking {cb} @(posedge sig); endclocking`)"
                            )));
                        }
                    }
                    sub.pos += 1;
                } else {
                    let clock = sub.group()?;
                    stmt_event = Some(p.clock_event(&clock.toks.clone())?);
                }
            } else if let Some(ev) = &default_clocking {
                stmt_event = Some(ev.clone());
            } else {
                return Err(p.refused(
                    "omitted clocking event (explicit @(posedge clk) required, or declare a default clocking block)",
                ));
            }
            // disable iff (expr); cover sequence takes
            // no disable (IEEE cover sequence form).
            if sub.peek_ident("disable") && form == "Sequence" {
                return Err(p.refused(
                    "disable iff in cover sequence (use cover property (@(posedge clk) disable iff (..) ...))",
                ));
            }
            if sub.eat_ident("disable") {
                sub.expect_ident("iff")?;
                let mut dsub = sub.group()?;
                dsub.census = sub.census.clone();
                dsub.sequences = sub.sequences.clone();
                dsub.specs = sub.specs.clone();
                dsub.lets = sub.lets.clone();
                dsub.spec_stack = sub.spec_stack.clone();
                let d = dsub.prop()?;
                if dsub.peek().is_some() {
                    return Err(dsub.trailing_refusal("disable iff (..) expression"));
                }
                disable = Some(d);
            }
            // Default disable: applies when the statement
            // carries no explicit disable iff (explicit
            // overrides). Cover sequence takes the
            // default too (it has no explicit form).
            if disable.is_none() {
                if let Some(body) = &default_disable {
                    let mut dsub = SvaParser {
                        toks: body.clone(),
                        pos: 0,
                        census: sub.census.clone(),
                        sequences: sub.sequences.clone(),
                        specs: sub.specs.clone(),
                        lets: sub.lets.clone(),
                        spec_stack: sub.spec_stack.clone(),
                        params: sub.params.clone(),
                        clockings: sub.clockings.clone(),
                    };
                    let d = dsub.prop()?;
                    if dsub.peek().is_some() {
                        return Err(dsub.trailing_refusal(
                            "default disable iff expression",
                        ));
                    }
                    disable = Some(d);
                }
            }
            if form == "Sequence" {
                // Property-form operand scan.
                fn scan_seq(
                    p: &SvaParser,
                    toks: &[proc_macro2::TokenTree],
                ) -> syn::Result<()> {
                    let mut prev: Option<char> = None;
                    for t in toks {
                        match t {
                            proc_macro2::TokenTree::Group(g) => {
                                scan_seq(p, &g.stream().into_iter().collect::<Vec<_>>())?;
                                prev = None;
                            }
                            proc_macro2::TokenTree::Punct(punct) => {
                                let c = punct.as_char();
                                let what = match (prev, c) {
                                    (Some('|'), '-') => Some("|-> implication"),
                                    (Some('|'), '=') => Some("|=> implication"),
                                    (Some('#'), '-') => Some("#-# followed-by"),
                                    (Some('#'), '=') => Some("#=# followed-by"),
                                    _ => None,
                                };
                                if let Some(what) = what {
                                    return Err(p.refused(&format!(
                                        "cover sequence operand is a property form ({what}; use cover property (@(posedge clk) ...))"
                                    )));
                                }
                                prev = Some(c);
                            }
                            proc_macro2::TokenTree::Ident(id) => {
                                let name = id.to_string();
                                if matches!(
                                    name.as_str(),
                                    "implies"
                                        | "iff"
                                        | "s_eventually"
                                        | "always"
                                        | "until"
                                        | "s_until"
                                        | "until_with"
                                        | "s_until_with"
                                        | "nexttime"
                                        | "s_nexttime"
                                ) && !p.census.iter().any(|c| c == &name)
                                {
                                    return Err(p.refused(&format!(
                                        "cover sequence operand is a property form (`{name}`; use cover property (@(posedge clk) ...))"
                                    )));
                                }
                                prev = None;
                            }
                            _ => prev = None,
                        }
                    }
                    Ok(())
                }
                scan_seq(&p, &sub.toks.clone())?;
            }
        }
        let body = sub.prop()?;
        if sub.peek().is_some() {
            return Err(sub.trailing_refusal("sva! property"));
        }
        // Action block / terminating `;`. Restrict
        // takes no action block.
        let action_ts = if kind == "Restrict" {
            if !p.eat_punct(';') {
                return Err(
                    p.refused("restrict property action block (restrict takes no action block)")
                );
            }
            quote!(::std::option::Option::None)
        } else {
            p.action_block(kind, form)?
        };
        let prop_ts = match disable {
            Some(d) => quote!(::ratchet_formal::prop::Prop::DisableIf(
                Box::new(#d),
                Box::new(#body)
            )),
            None => body,
        };
        let prop_ts = match &stmt_event {
            Some(ev) => SvaParser::clocked_ts(ev, prop_ts),
            None => prop_ts,
        };
        let kind_ident = syn::Ident::new(kind, proc_macro2::Span::call_site());
        let form_ident = syn::Ident::new(form, proc_macro2::Span::call_site());
        let name_ts = match &label {
            Some(n) => quote!(::std::option::Option::Some(#n.to_string())),
            None => quote!(::std::option::Option::None),
        };
        out.push(quote!(::ratchet_formal::prop::NamedProp {
            kind: ::ratchet_formal::prop::PropKind::#kind_ident,
            form: ::ratchet_formal::prop::StmtForm::#form_ident,
            name: #name_ts,
            prop: #prop_ts,
            action: #action_ts,
        }));
    }
    // Suppress declaration packaging for checkers
    // instantiated in this block (the instance
    // expansion is what executes; emitting both would
    // double every statement natively).
    let suppressed: std::collections::HashSet<usize> = decl_ranges
        .iter()
        .filter(|(name, _, _)| instantiated.contains(name))
        .flat_map(|(_, lo, hi)| *lo..*hi)
        .collect();
    let props = out
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !suppressed.contains(i))
        .map(|(_, np)| np)
        .collect();
    Ok(SvaExpandOut {
        props,
        instantiated,
    })
}

// ============================ contract attributes ============================
// `#[requires(pred)]` / `#[ensures(pred)]` on #[callee] methods
// inside #[cl_impl] (C2 interface contracts). Census at macro
// time: every leaf root in the predicate must be a method
// argument, `ret`/`result`, `ok` (ensures only), `self`
// (field leaves re-validated against the encoded census by
// the formal crate), `old(..)`/`post(..)`, or an ALL_CAPS
// const parameter. Anything else is a hard compile error
// naming the leaf, never silently dropped.

/// Tier 2 totality / axiom markers: `#[never_panics]` is
/// bare; `#[total]` is bare or
/// `#[total(variant = <expr>)]` (termination variant);
/// `#[axiom]` is bare or `#[axiom(name = "...")]` with a
/// flat listing name. Any other argument refuses by name.
fn validate_totality_attr(kind: &str, attr: &Attribute) -> syn::Result<()> {
    match &attr.meta {
        syn::Meta::Path(_) => Ok(()),
        syn::Meta::List(l) if kind == "total" => {
            let nv: syn::MetaNameValue =
                syn::parse2(l.tokens.clone()).map_err(|_| {
                    Error::new_spanned(
                        attr,
                        "#[total] takes no arguments or variant = <expr> (named refusal)",
                    )
                })?;
            if !nv.path.is_ident("variant") {
                return Err(Error::new_spanned(
                    attr,
                    "#[total] takes no arguments or variant = <expr> (named refusal)",
                ));
            }
            Ok(())
        }
        syn::Meta::List(l) if kind == "axiom" => {
            let toks = l.tokens.to_string();
            // name = "..." only; parse as a name-value pair.
            let nv: syn::MetaNameValue = syn::parse2(l.tokens.clone()).map_err(|_| {
                Error::new_spanned(
                    attr,
                    "#[axiom] takes no argument or name = \"...\" (named refusal)",
                )
            })?;
            if !nv.path.is_ident("name") {
                return Err(Error::new_spanned(
                    attr,
                    "#[axiom] takes no argument or name = \"...\" (named refusal)",
                ));
            }
            let name = match &nv.value {
                syn::Expr::Lit(el) => match &el.lit {
                    syn::Lit::Str(s) => s.value(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            {
                return Err(Error::new_spanned(
                    attr,
                    format!(
                        "#[axiom(name = ...)] name `{name}` is not a flat listing name (ASCII alphanumeric, `_`, `-`, `.`; named refusal) [{toks}]"
                    ),
                ));
            }
            Ok(())
        }
        _ => Err(Error::new_spanned(
            attr,
            if kind == "total" {
                "#[total] takes no arguments or variant = <expr> (named refusal)"
                    .to_string()
            } else {
                format!("#[{kind}] takes no arguments (named refusal)")
            },
        )),
    }
}

pub fn expand_totality_attr_item(
    kind: &str,
    attr: TokenStream2,
    item: TokenStream2,
) -> syn::Result<TokenStream2> {
    // Outside #[cl_impl] the marker is inert: validate its
    // argument shape, emit the item unchanged. Inside
    // #[cl_impl], expand_impl strips and kind-validates it
    // before this macro would ever run.
    if !attr.is_empty() {
        if kind == "never_panics" {
            return Err(Error::new(
                proc_macro2::Span::call_site(),
                "#[never_panics] takes no arguments (named refusal)"
                    .to_string(),
            ));
        }
        let fake: Attribute = if kind == "total" {
            syn::parse_quote!(#[total(#attr)])
        } else {
            syn::parse_quote!(#[axiom(#attr)])
        };
        validate_totality_attr(kind, &fake)?;
    }
    Ok(item)
}

pub fn expand_contract_attr_item(
    kind: &str,
    attr: TokenStream2,
    item: TokenStream2,
) -> syn::Result<TokenStream2> {
    // Outside #[cl_impl] the attribute is inert: validate the
    // predicate parses, emit the item unchanged. Inside
    // #[cl_impl], expand_impl strips and census-validates it
    // before this macro would ever run.
    let _: syn::Expr = syn::parse2(attr).map_err(|e| {
        Error::new(
            proc_macro2::Span::call_site(),
            format!("#[{kind}] predicate does not parse: {e}"),
        )
    })?;
    Ok(item)
}

fn validate_contract_attr(
    kind: &str,
    attr: &Attribute,
    m: &syn::ImplItemFn,
) -> syn::Result<()> {
    let toks = match &attr.meta {
        syn::Meta::List(l) => l.tokens.clone(),
        _ => {
            return Err(Error::new_spanned(
                attr,
                format!("#[{kind}] needs a predicate"),
            ))
        }
    };
    let expr: syn::Expr = syn::parse2(toks).map_err(|e| {
        Error::new_spanned(attr, format!("#[{kind}] predicate does not parse: {e}"))
    })?;
    let mut census: Vec<String> = vec!["self".into(), "ret".into(), "result".into()];
    if kind == "ensures" {
        census.push("ok".into());
    }
    for input in &m.sig.inputs {
        if let syn::FnArg::Typed(t) = input {
            if let syn::Pat::Ident(p) = &*t.pat {
                census.push(p.ident.to_string());
            }
        }
    }
    let mut roots = Vec::new();
    collect_contract_roots(&expr, &mut roots, &[]);
    for root in roots {
        let is_const = root.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && root
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !census.contains(&root) && !is_const {
            return Err(Error::new_spanned(
                attr,
                format!(
                    "#[{kind}] leaf `{root}` is not a method argument, ret, ok, self field, or const parameter (census: {}; named refusal)",
                    census.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

fn collect_contract_roots(e: &syn::Expr, out: &mut Vec<String>, bound: &[String]) {
    match e {
        syn::Expr::Path(p) => {
            if let Some(seg) = p.path.segments.first() {
                let name = seg.ident.to_string();
                if !bound.contains(&name) {
                    out.push(name);
                }
            }
        }
        syn::Expr::Field(f) => collect_contract_roots(&f.base, out, bound),
        syn::Expr::Index(ix) => {
            collect_contract_roots(&ix.expr, out, bound);
            collect_contract_roots(&ix.index, out, bound);
        }
        syn::Expr::MethodCall(mc) => {
            collect_contract_roots(&mc.receiver, out, bound);
            for a in &mc.args {
                collect_contract_roots(a, out, bound);
            }
        }
        syn::Expr::Range(r) => {
            if let Some(start) = &r.start {
                collect_contract_roots(start, out, bound);
            }
            if let Some(end) = &r.end {
                collect_contract_roots(end, out, bound);
            }
        }
        syn::Expr::Call(c) => {
            // old(..) / post(..) are phase wrappers, not leaves.
            // forall(var, lo..hi, pred) / exists(..) bind var
            // for the predicate; range roots are census-checked
            // (the formal crate refuses dynamic ranges by name).
            // Any other plain call is a #[spec] reference: the
            // formal crate verifies the spec exists; argument
            // roots are census-checked.
            let fname = match &*c.func {
                syn::Expr::Path(p) if p.path.segments.len() == 1 => {
                    Some(p.path.segments[0].ident.to_string())
                }
                _ => None,
            };
            match fname.as_deref() {
                Some("forall") | Some("exists") if c.args.len() == 3 => {
                    collect_contract_roots(&c.args[1], out, bound);
                    let mut inner = bound.to_vec();
                    if let syn::Expr::Path(p) = &c.args[0] {
                        if p.path.segments.len() == 1 {
                            inner.push(p.path.segments[0].ident.to_string());
                        }
                    }
                    collect_contract_roots(&c.args[2], out, &inner);
                }
                Some(_) => {
                    for a in &c.args {
                        collect_contract_roots(a, out, bound);
                    }
                }
                None => {
                    collect_contract_roots(&c.func, out, bound);
                    for a in &c.args {
                        collect_contract_roots(a, out, bound);
                    }
                }
            }
        }
        syn::Expr::Binary(b) => {
            collect_contract_roots(&b.left, out, bound);
            collect_contract_roots(&b.right, out, bound);
        }
        syn::Expr::Unary(u) => collect_contract_roots(&u.expr, out, bound),
        syn::Expr::Paren(p) => collect_contract_roots(&p.expr, out, bound),
        syn::Expr::Group(g) => collect_contract_roots(&g.expr, out, bound),
        syn::Expr::Cast(c) => collect_contract_roots(&c.expr, out, bound),
        _ => {}
    }
}

// ============================ #[cl_interface] ============================
//
// API/impl split (§3, ruled Q1/Q2/Q3 2026-12-22): a trait declaring
// callee signatures plus a per-method summary bound.
//
// ```ignore
// #[cl_interface]
// pub trait QueueIfc<T> {
//     #[callee(vis = bypass, sets = 1, calls = 0)]
//     fn enq(&mut self, msg: T);
//     #[callee(sets = 2, reads = 4, calls = 0)]
//     fn deq(&mut self) -> T;
// }
// ```
//
// Expansion: the trait itself (bound attrs stripped, signatures
// rustc-checked at the impl shim), a `__cl_contracts()` default
// method carrying the bounds as data, one marker type per method
// (`QueueIfcEnq<T>`, aliased `queue_ifc::Enq<T>`) implementing
// `MethodContract` for `ContractCaller<..>`, and nothing else.
// Selection stays elaboration-time (Q1): no choice point, no
// post-elaboration selection.

fn camel_case(s: &str) -> String {
    s.split('_')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut c = p.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn snake_case(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Bound tokens from `#[callee(vis = pipe, sets = 1, ...)]` on an
/// interface method. Unknown keys are named errors; omitted parts
/// are unbounded.
fn interface_bound_fields(
    attr: Option<&Attribute>,
) -> syn::Result<Vec<(String, String)>> {
    let mut fields: Vec<(String, String)> = Vec::new();
    if let Some(attr) = attr {
        for (key, value) in parse_attr_args(attr)? {
            let value = value.ok_or_else(|| {
                Error::new_spanned(&key, "interface bound requires a value (e.g. sets = 1)")
            })?;
            match key.to_string().as_str() {
                "vis" => {
                    let v = match parse_vis_value(&value)? {
                        VisKind::Bypass => "bypass",
                        VisKind::Pipe => "pipe",
                    };
                    fields.push(("vis".to_string(), v.to_string()));
                }
                "sets" | "consumes" | "payload" | "valid" | "peeks" | "consumed"
                | "control" | "pushes" | "gets" | "takes" | "field_reads"
                | "field_writes" | "calls" | "reads" | "writes" => {
                    fields.push((
                        key.to_string(),
                        value.to_token_stream().to_string(),
                    ));
                }
                other => {
                    return Err(Error::new_spanned(
                        &key,
                        format!(
                            "unknown interface bound `{other}` (expected vis, sets, consumes, payload, valid, peeks, consumed, control, pushes, gets, takes, field_reads, field_writes, calls, reads, or writes; §3 API/impl)"
                        ),
                    ));
                }
            }
        }
    }
    Ok(fields)
}

fn interface_bound_tokens(attr: Option<&Attribute>) -> syn::Result<TokenStream2> {
    let mut fields: Vec<TokenStream2> = Vec::new();
    for (key, value) in interface_bound_fields(attr)? {
        if key == "vis" {
            let vt = if value == "bypass" {
                VisKind::Bypass.tokens()
            } else {
                VisKind::Pipe.tokens()
            };
            fields.push(quote!(vis: Some(#vt)));
        } else {
            let field = format_ident!(
                "{}",
                match key.as_str() {
                    "sets" => "max_sets",
                    "consumes" => "max_consumes",
                    "payload" => "max_payload_writes",
                    "valid" => "max_valid_tests",
                    "peeks" => "max_peeks",
                    "consumed" => "max_consumed_tests",
                    "control" => "max_control_tests",
                    "pushes" => "max_batch_pushes",
                    "gets" => "max_gets",
                    "takes" => "max_takes",
                    "field_reads" => "max_field_reads",
                    "field_writes" => "max_field_writes",
                    "calls" => "max_calls",
                    "reads" => "max_reads",
                    _ => "max_writes",
                }
            );
            let value: TokenStream2 = value
                .parse()
                .unwrap_or_else(|_| quote!(::ratchet::__cl_missing_bound));
            fields.push(quote!(#field: Some(#value)));
        }
    }
    Ok(quote!(::ratchet::MethodBound {
        #(#fields,)*
        ..::std::default::Default::default()
    }))
}

pub fn expand_interface_item(item: TokenStream2) -> syn::Result<TokenStream2> {
    let tr: syn::ItemTrait = syn::parse2(item)?;
    check_attrs(&tr.attrs)?;
    if !tr.supertraits.is_empty() {
        return Err(Error::new_spanned(
            &tr.supertraits,
            "#[cl_interface] supertraits are not supported in v1 (§3 API/impl): declare one flat contract trait",
        ));
    }
    let name = &tr.ident;
    let name_str = name.to_string();
    let vis = &tr.vis;
    let generics = &tr.generics;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let type_params: Vec<&Ident> = generics
        .params
        .iter()
        .map(|p| match p {
            syn::GenericParam::Type(t) => Ok(&t.ident),
            other => Err(Error::new_spanned(
                other,
                "#[cl_interface] v1 supports type parameters only (§3 API/impl)",
            )),
        })
        .collect::<syn::Result<_>>()?;
    let marker_generics = if type_params.is_empty() {
        quote!()
    } else {
        quote!(<#(#type_params),*>)
    };
    let phantom = if type_params.is_empty() {
        quote!(::std::marker::PhantomData<()>)
    } else {
        quote!(::std::marker::PhantomData<fn() -> (#(#type_params,)*)>)
    };

    let mut trait_methods: Vec<TokenStream2> = Vec::new();
    let mut contracts: Vec<TokenStream2> = Vec::new();
    let mut markers: Vec<TokenStream2> = Vec::new();
    let mut aliases: Vec<TokenStream2> = Vec::new();
    for item in &tr.items {
        let m = match item {
            syn::TraitItem::Fn(m) => m,
            other => {
                return Err(Error::new_spanned(
                    other,
                    "#[cl_interface] declares callee methods only in v1 (§3 API/impl): no associated types/consts",
                ));
            }
        };
        if m.default.is_some() {
            return Err(Error::new_spanned(
                &m.sig,
                "#[cl_interface] methods have no default body (§3 API/impl): the impl component provides the body",
            ));
        }
        let mname = &m.sig.ident;
        let mname_str = mname.to_string();
        let bound_attr = m
            .attrs
            .iter()
            .find(|a| attr_ident(a).as_deref() == Some("callee"));
        let bound = interface_bound_tokens(bound_attr)?;
        let kept: Vec<&Attribute> = m
            .attrs
            .iter()
            .filter(|a| attr_ident(a).as_deref() != Some("callee"))
            .collect();
        check_attrs(&kept.iter().map(|a| (*a).clone()).collect::<Vec<_>>())?;
        let sig = &m.sig;
        trait_methods.push(quote!(#(#kept)* #sig;));
        contracts.push(quote!(
            ::ratchet::ContractInfo::new(#name_str, #mname_str, #bound)
        ));
        // Marker type for ContractCaller<..>.
        let arg_tys: Vec<Type> = m
            .sig
            .inputs
            .iter()
            .filter_map(|a| match a {
                syn::FnArg::Typed(t) => Some((*t.ty).clone()),
                _ => None,
            })
            .collect();
        let arg_ty: TokenStream2 = caller_arg_ty(&arg_tys);
        let ret_ty: TokenStream2 = match &m.sig.output {
            syn::ReturnType::Default => quote!(()),
            syn::ReturnType::Type(_, t) => quote!(#t),
        };
        let camel = camel_case(&mname_str);
        let marker = format_ident!("{}{}", name_str, camel);
        let alias = format_ident!("{}", camel);
        markers.push(quote!(
            /// Contract marker for one interface method (§3 API/impl):
            /// `ContractCaller<#marker<..>>` is the contract-typed
            /// caller field for this method.
            #vis struct #marker #marker_generics(#phantom);
            impl #impl_generics ::ratchet::MethodContract for #marker #ty_generics #where_clause {
                type Arg = #arg_ty;
                type Ret = #ret_ty;
                const INTERFACE: &'static str = #name_str;
                const METHOD: &'static str = #mname_str;
                fn bound() -> ::ratchet::MethodBound {
                    #bound
                }
            }
        ));
        aliases.push(quote!(
            #vis use super::#marker as #alias;
        ));
    }
    if trait_methods.is_empty() {
        return Err(Error::new_spanned(
            name,
            "#[cl_interface] declares at least one callee method (§3 API/impl)",
        ));
    }
    let module = format_ident!("{}", snake_case(&name_str));
    let attrs = &tr.attrs;
    Ok(quote!(
        #(#attrs)*
        #vis trait #name #generics #where_clause {
            #(#trait_methods)*
            /// Per-method contract bounds as data (§3 API/impl);
            /// registration records these for elaboration checks.
            #[doc(hidden)]
            fn __cl_contracts() -> ::std::vec::Vec<::ratchet::ContractInfo> {
                vec![#(#contracts),*]
            }
        }
        #(#markers)*
        /// Method marker aliases: `ContractCaller<#module::Method<..>>`.
        #[allow(non_snake_case)]
        #vis mod #module {
            #(#aliases)*
        }
    ))
}

// ============================ #[spec] ============================
// Tier 1 spec reuse: `#[spec]` on a pure predicate helper
// (bool return only, scalar/bool parameters, single
// predicate-expression body), callable from
// #[requires]/#[ensures]/invariant/property predicates and
// expanded at census time by the formal crate, which reads
// the definition from source text. The macro validates the
// signature shape and strips the attribute; the function
// itself is emitted unchanged (it remains ordinary Rust).
// Value-returning specs are Tier 2 and refuse by name.

fn validate_spec_sig(sig: &syn::Signature) -> syn::Result<()> {
    let name = sig.ident.to_string();
    if !sig.generics.params.is_empty() {
        return Err(Error::new_spanned(
            sig,
            format!("#[spec] `{name}`: generic spec parameters are outside the spec fragment (named refusal)"),
        ));
    }
    // Tier 2 value specs: bool predicate or integer value.
    let ret_ok = match &sig.output {
        syn::ReturnType::Type(_, ty) => matches!(&**ty, syn::Type::Path(p)
            if p.path.segments.len() == 1 && matches!(
                p.path.segments[0].ident.to_string().as_str(),
                "bool" | "u8" | "i8" | "u16" | "i16" | "u32" | "i32" | "u64"
                    | "i64" | "u128" | "i128" | "usize" | "isize"
            )),
        syn::ReturnType::Default => false,
    };
    if !ret_ok {
        return Err(Error::new_spanned(
            sig,
            format!("#[spec] `{name}` must return bool (predicate spec) or an integer scalar (Tier 2 value spec; named refusal)"),
        ));
    }
    for input in &sig.inputs {
        match input {
            syn::FnArg::Receiver(_) => {
                return Err(Error::new_spanned(
                    sig,
                    format!("#[spec] `{name}` takes no self receiver (named refusal)"),
                ))
            }
            syn::FnArg::Typed(t) => {
                let ty_name = match &*t.ty {
                    syn::Type::Path(p) if p.path.segments.len() == 1 => {
                        p.path.segments[0].ident.to_string()
                    }
                    _ => String::new(),
                };
                if !matches!(
                    ty_name.as_str(),
                    "bool"
                        | "u8" | "i8" | "u16" | "i16" | "u32" | "i32" | "u64" | "i64"
                        | "u128" | "i128" | "usize" | "isize"
                ) {
                    return Err(Error::new_spanned(
                        &t.ty,
                        format!("#[spec] `{name}` parameter type outside scalar/bool fragment (named refusal)"),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn expand_spec_item(item: TokenStream2) -> syn::Result<TokenStream2> {
    if let Ok(mut f) = syn::parse2::<syn::ItemFn>(item.clone()) {
        validate_spec_sig(&f.sig)?;
        if !matches!(f.block.stmts.as_slice(), [syn::Stmt::Expr(_, None)]) {
            return Err(Error::new_spanned(
                &f.sig,
                format!(
                    "#[spec] `{}` body must be a single expression (predicate or value; named refusal)",
                    f.sig.ident
                ),
            ));
        }
        f.attrs.retain(|a| {
            a.path()
                .segments
                .last()
                .is_none_or(|s| s.ident != "spec")
        });
        return Ok(quote!(#f));
    }
    let mut m: syn::ImplItemFn = syn::parse2(item).map_err(|e| {
        Error::new(
            proc_macro2::Span::call_site(),
            format!("#[spec] applies to a free or associated predicate function: {e}"),
        )
    })?;
    validate_spec_sig(&m.sig)?;
    if !matches!(m.block.stmts.as_slice(), [syn::Stmt::Expr(_, None)]) {
        return Err(Error::new_spanned(
            &m.sig,
            format!(
                "#[spec] `{}` body must be a single expression (predicate or value; named refusal)",
                m.sig.ident
            ),
        ));
    }
    m.attrs.retain(|a| {
        a.path()
            .segments
            .last()
            .is_none_or(|s| s.ident != "spec")
    });
    Ok(quote!(#m))
}

#[cfg(test)]
mod cfg_retired_tests {
    #[test]
    fn cfg_type_position_named_error() {
        let item: proc_macro2::TokenStream = quote::quote! {
            pub struct Bad {
                pub width: usize,
                pub data: Bits<{ cfg.width }>,
            }
        };
        let err = super::expand_component_item(proc_macro2::TokenStream::new(), item)
            .expect_err("cfg type position must reject");
        let msg = err.to_string();
        assert!(msg.contains("cfg struct is retired"), "{msg}");
        assert!(msg.contains("const generic"), "{msg}");
    }
}

/// `#[latency(..)]` outside `#[cl_impl]`: named refusal.
pub fn expand_latency_attr_item(
    _attr: TokenStream2,
    item: TokenStream2,
) -> syn::Result<TokenStream2> {
    let _ = item;
    Err(Error::new(
        proc_macro2::Span::call_site(),
        "latency: #[latency(N, pipelined|multicycle)] applies only to a pure compute method inside #[cl_impl]; it is not an action or free-function annotation (named refusal)",
    ))
}

#[cfg(test)]
mod latency_tests {
    fn expand(src: proc_macro2::TokenStream) -> syn::Result<proc_macro2::TokenStream> {
        super::expand_impl_item(proc_macro2::TokenStream::new(), src)
    }
    #[test]
    fn latency_named_errors() {
        for (src, needle) in [
            (
                quote::quote!(impl F { #[latency(0, pipelined)] pub fn d(&self, a: u64) -> u64 { a } }),
                "cycle count 0",
            ),
            (
                quote::quote!(impl F { #[latency(3)] pub fn d(&self, a: u64) -> u64 { a } }),
                "missing variant",
            ),
            (
                quote::quote!(impl F { #[latency(3, bogus)] pub fn d(&self, a: u64) -> u64 { a } }),
                "unknown variant",
            ),
            (
                quote::quote!(impl F { #[once] #[latency(3, pipelined)] pub fn d(&mut self) -> u64 { 1 } }),
                "not an action",
            ),
            (
                quote::quote!(impl F { #[latency(3, multicycle)] pub fn d(&mut self, a: u64) -> u64 { a } }),
                "pure (&self",
            ),
        ] {
            let err = expand(src).expect_err("must reject");
            assert!(err.to_string().contains(needle), "{} vs {needle}", err);
        }
        // Outside cl_impl.
        let err = super::expand_latency_attr_item(
            quote::quote!(3, pipelined),
            quote::quote!(fn d(a: u64) -> u64 { a }),
        )
        .expect_err("outside cl_impl must reject");
        assert!(err.to_string().contains("inside #[cl_impl]"));
        // Valid form expands with accept/resp/ref.
        let out = expand(quote::quote!(
            impl F {
                #[latency(3, pipelined)]
                pub fn div(&self, a: f64, b: f64) -> f64 { a / b }
            }
        ))
        .expect("valid latency expands");
        let text = out.to_string();
        assert!(text.contains("div_resp_valid"), "{text}");
        assert!(text.contains("LatencyMethodRef"), "{text}");
    }
}
