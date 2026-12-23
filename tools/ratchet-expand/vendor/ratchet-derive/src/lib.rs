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
        let mut parts: Vec<TokenStream2> = Vec::new();
        let slot_vec = |name: &str, v: &[(String, ElemKind)]| -> Vec<TokenStream2> {
            let field = format_ident!("{}", name);
            v.iter()
                .map(|(f, e)| {
                    let elem = e.tokens();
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
        for (f, e, desc) in &self.helper_calls {
            let elem = e.tokens();
            parts.push(quote!(#desc(&mut s, #f, #elem);));
        }
        for (f, e, form) in &self.calls {
            let elem = e.tokens();
            let form_ident = format_ident!("{}", form);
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
}

impl TouchKind {
    fn suffix(&self) -> &'static str {
        match self {
            TouchKind::Touch => "touch",
            TouchKind::Control => "control",
            TouchKind::Call => "call",
            TouchKind::Const => "const",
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
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MethodKind {
    Callee,
    Once,
    Commit,
    Pure,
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

/// Path-expression rule (§2): a value path in a body or checked helper
/// is a local, a single-segment const, or `Type::Variant` /
/// `Type::CONST` (both segments capitalized). A longer path
/// (`std::f64::consts::PI`, `crate::config::MAX`) or a module path
/// (`config::MAX`) reads a static/const from unchecked code and is
/// rejected. Syntactic ceiling, recorded in §2: a single-segment
/// SCREAMING name and `Type::CONST` cannot be distinguished from a
/// const/enum variant without type resolution; they are value reads
/// only — mutation through them is closed by the method whitelist,
/// the reference-escape rule, and the `unsafe` ban.
fn check_path_expr(expr: &Expr) -> Option<Error> {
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
        if qself.as_token.is_none()
            && segs.last().map(|s| is_capitalized(s)).unwrap_or(false)
        {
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
    // unqualified form; a longer path ending in a lowercase segment
    // (`config::MAX`, `std::f64::consts::PI`) is a static/const
    // read from unchecked code. A static spelled `Type::Value` is
    // caught by the driver's static-reference walk.
    let ok = segs.len() == 1
        || (segs.len() >= 2
            && is_capitalized(&segs[segs.len() - 2])
            && is_capitalized(&segs[segs.len() - 1]));
    if ok {
        None
    } else {
        Some(Error::new_spanned(
            expr,
            format!(
                "purity (§2): path `{}` in a CL body or #[cl_pure] function \
                 reads a static/const from unchecked code; only locals, \
                 single-segment consts, and `Type::Variant` are allowed",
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
                        "call" | "try_call" | "rdy" => {
                            let form = match op.as_str() {
                                "call" => "Call",
                                "try_call" => "TryCall",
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
                    if segs.len() > 1 || (segs.len() == 1 && is_screaming(&segs[0])) {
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
                    if segs.len() > 1 || (segs.len() == 1 && is_screaming(&segs[0])) {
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
                    if segs.len() > 1 || (segs.len() == 1 && is_screaming(&segs[0])) {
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

/// Parsed `#[probe(...)]` attribute: flat layer name plus either
/// a computed `expr` (read probe, Q6) or `rw` + storage `target`
/// (force/release, Q7). Exactly one of expr/target, and target
/// requires rw -- a computed expression is not invertible, so
/// force is only defined on a direct storage field.
#[derive(Clone)]
pub struct ProbeAttr {
    pub layer: String,
    pub expr: Option<Expr>,
    pub rw: bool,
    pub target: Option<Expr>,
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
                                other => {
                                    return Err(Error::new_spanned(
                                        &key,
                                        format!(
                                            "unknown #[probe] argument `{other}` (expected layer = \"...\" and expr = ..., or rw + target = self.<field>)"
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
                        if !rw && expr.is_none() {
                            return Err(Error::new(
                                f_name.span(),
                                "#[probe] requires expr = ... (computed probe, spec §1 Q6): the expression is evaluated end-of-tick against the settled component",
                            ));
                        }
                        probe = Some(ProbeAttr { layer, expr, rw, target });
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
            if probe.is_some() && inner_of(&ty, "Probe").is_none() {
                return Err(Error::new(
                    f_name.span(),
                    "#[probe] field must have type Probe<T> (spec §1 probe layers): Probe<T> is not T, carries no arithmetic, and is sampled end-of-tick into a typed ProbeHandle<T>",
                ));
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
        "CompHandle", "Caller", "ContractCaller", "MethodRef", "Pending", "PendingBatch", "Next",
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
            if name == "Option" || name == "Const" {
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
        "CompHandle", "Caller", "ContractCaller", "MethodRef", "Pending", "PendingBatch", "Next",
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
const HANDLE_TYPES: &[&str] = &["CompHandle", "Caller", "ContractCaller", "MethodRef"];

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
        for tt in ts.clone() {
            match tt {
                proc_macro2::TokenTree::Ident(id) => {
                    let s = id.to_string();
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
                operand_width: None,
                divisor_const: Some(#dc),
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
fn check_default_expr(expr: &Expr) -> Option<Error> {
    let err = |msg: &str| Some(Error::new_spanned(expr, msg.to_string()));
    match expr {
        Expr::Lit(_) => None,
        Expr::Path(_) => check_path_expr(expr),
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
            let container = seg.and_then(|seg| {
                if matches!(seg.ident.to_string().as_str(), "Vec" | "Option") {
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
                Some((_, elem)) => {
                    let inner = embedded_probe_tokens(&elem, quote!(__cl_e));
                    quote!(match #expr {
                        ::std::option::Option::Some(__cl_e) => #inner,
                        ::std::option::Option::None => ::std::vec::Vec::new(),
                    })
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
        FieldClassKind::Caller | FieldClassKind::Probe => {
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
    }
    // rw probe targets (Q7), validated once: probe field name ->
    // resolved storage target. Two rw probes forcing one target
    // in a component is a named error (held forces would fight
    // in registration order).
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
    let name = &comp.name;
    let vis = &comp.vis;
    let attrs = &comp.attrs;
    let (impl_generics, ty_generics, where_clause) = comp.generics.split_for_impl();

    // Next pairing (§1, ruled 2026-12-21): `x_next` pairs with state
    // field `x` by name AND shape — `Next<T>` with `T`, including array
    // state (`Next<[i64; 8]>` with `[i64; 8]`), and `[Next<T>; N]` with
    // `[T; N]`. An `x_next` whose `x` exists with a mismatched shape is
    // a compile error, never a silent non-pairing; no `x` at all is a
    // standalone next field.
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
            FieldClassKind::State | FieldClassKind::Pending | FieldClassKind::Next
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
                FieldClassKind::Plain => wiring.iter().any(|w| w == "Caller" || w == "ContractCaller"),
                FieldClassKind::State
                | FieldClassKind::Pending
                | FieldClassKind::Next
                | FieldClassKind::Probe => true,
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
                || f.class == FieldClassKind::Probe;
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
            _ => {
                if f.default.is_some() || f.uninit {
                    return Err(Error::new_spanned(
                        &f.name,
                        "only #[state] fields carry defaults (§1); #[probe] fields carry layer + expr in the attribute",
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
            let class_name = match f.class {
                FieldClassKind::State => "state",
                FieldClassKind::Pending => "pending",
                FieldClassKind::Next => "next",
                FieldClassKind::Caller => "caller",
                FieldClassKind::Plain => "plain",
                FieldClassKind::Probe => "probe",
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
                let ctor = if type_head_name(&f.ty) == "ContractCaller"
                    || (shape != ShapeKind::Single
                        && f.ty.to_token_stream().to_string().contains("ContractCaller"))
                {
                    quote!(::ratchet::ContractCaller::unbound())
                } else {
                    quote!(::ratchet::Caller::unbound())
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
            FieldClassKind::Probe => quote!(::ratchet::Probe::__cl_new()),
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
            };
            let fvis = match f.field_vis {
                Some(v) => {
                    let vt = v.tokens();
                    quote!(Some(#vt))
                }
                None => quote!(None),
            };
            let n = &f.name;
            let shape = match shape_of(&f.ty) {
                ShapeKind::Single => quote!(::ratchet::Shape::Single),
                ShapeKind::Array => quote!(::ratchet::Shape::Array(rc.borrow().#n.len())),
                ShapeKind::Vec => quote!(::ratchet::Shape::Vec(rc.borrow().#n.len())),
            };
            let paired = if f.class == FieldClassKind::Next {
                match next_pair.get(&f.name.to_string()) {
                    Some(base) => quote!(Some(#base.to_string())),
                    None => quote!(None),
                }
            } else {
                quote!(None)
            };
            let batch = f.class == FieldClassKind::Pending && is_batch_type(&f.ty);
            let probe_layer = match &f.probe {
                Some(pa) => {
                    let layer = &pa.layer;
                    quote!(Some(#layer.to_string()))
                }
                None => quote!(None),
            };
            let probe_target = match probe_targets.get(&f.name.to_string()) {
                Some(t) => {
                    let d = &t.display;
                    quote!(Some(#d.to_string()))
                }
                None => quote!(None),
            };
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
        let contract = f.ty.to_token_stream().to_string().contains("ContractCaller");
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
                        None,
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
                            Some(i),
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
    // force value into the target.
    let trace_bound_probe = trace_bound_params(&comp.generics);
    let mut probe_regs: Vec<TokenStream2> = Vec::new();
    let mut probe_methods: Vec<TokenStream2> = Vec::new();
    for f in &comp.fields {
        let Some(pa) = &f.probe else { continue };
        let layer = &pa.layer;
        let n = &f.name;
        let fname = f.name.to_string();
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
                    quote!(None),
                    quote!(None),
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
                    quote!(Some(#display.to_string())),
                    quote!(Some({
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
    // 6 probe field. Action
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
                FieldClassKind::Probe => 6,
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
        let mut kept_attrs: Vec<Attribute> = Vec::new();
        for attr in &m.attrs {
            match attr_ident(attr).as_deref() {
                Some("callee") => {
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
                Some("once") | Some("commit") => {}
                Some("requires") | Some("ensures") => {
                    // Formal contract attribute (C2): census-
                    // validated here, stripped from the emitted
                    // item; the formal crate reads it from
                    // source text and re-validates against the
                    // encoded leaf census.
                    let ckind = attr_ident(attr).unwrap();
                    if kind != MethodKind::Callee {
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
                    quote!(Self::#class_const != 5 && Self::#class_const != 3 && Self::#class_const != 6),
                    format!(
                        "interface-only access (§3): `{mname_str}` touches field \
                         `{field}` directly in an action body, but `{field}` is a \
                         subcomponent handle field or a #[caller] interface field; \
                         a component reaches subcomponents only through a #[caller] \
                         interface (call/try_call/rdy) — for observability add a \
                         query #[callee] on the child and call it through a caller \
                         field, or read the child from testbench code via borrow(); \
                         construct/bind code may touch handles; a #[probe] field                          (probe layers, §1) likewise may not be read in checked                          code — probes are observation only and never feed design                          logic; read the sampled value from testbench code via                          Sim::probe::<T>(...) ProbeHandle::sample()"
                    ),
                ),
                TouchKind::Control => (
                    quote!(Self::#class_const != 5),
                    format!(
                        "interface-only access (§3): `{mname_str}` reads the shape \
                         of handle container field `{field}` in an action body; \
                         indexing or measuring a subcomponent handle array is \
                         direct access — keep the count in config, reach children \
                         through #[caller] interfaces (call/try_call/rdy), and use \
                         a query #[callee] for observability"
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
        let synth_scan = if kind == MethodKind::Pure {
            SynthScan::default()
        } else {
            synth_scan(&mname_str, &m.block, callee_args.guard.as_ref())
        };
        if kind != MethodKind::Pure {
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
            MethodKind::Pure => syn::parse_quote!(#[cfg_attr(ratchet_driver, ratchet_cl::pure)]),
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
        out_methods.push(m_out.to_token_stream());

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
                        quote!(Some(#vt))
                    }
                    None => quote!(None),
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
                let arg_ty: TokenStream2 = match call_args.len() {
                    0 => quote!(()),
                    1 => {
                        let t = &call_args[0].1;
                        quote!(#t)
                    }
                    _ => {
                        let tys: Vec<&Type> = call_args.iter().map(|(_, t)| t).collect();
                        quote!((#(#tys),*))
                    }
                };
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
                                Some(#idx_ident),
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
                                None,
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
                    if segs.len() > 1 || (segs.len() == 1 && is_screaming(&segs[0])) {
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
                    if segs.len() > 1 || (segs.len() == 1 && is_screaming(&segs[0])) {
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
                    if segs.len() > 1 || (segs.len() == 1 && is_screaming(&segs[0])) {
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
                        let _c = Cursor::At(config::MAX as usize);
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
                    || msg.contains("static/const")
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
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let _ = config::MAX;
                }
            }
        ));
        assert!(msg.contains("unchecked code"), "{msg}");
        let msg = impl_err(quote!(
            impl C {
                #[once]
                pub fn up(&mut self) {
                    let _ = std::f64::consts::PI;
                }
            }
        ));
        assert!(msg.contains("unchecked code"), "{msg}");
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
    if f.class == FieldClassKind::Probe {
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
    let sv_layout_body: TokenStream2 = match &input.data {
        syn::Data::Struct(data) => {
            let fields = fields_of(&data.fields);
            let parts: Vec<TokenStream2> = fields
                .iter()
                .map(|(seg, ty, _, _)| {
                    quote!((#seg.to_string(), { use ::ratchet::sv::LayoutDispatch as _; ::ratchet::sv::LayoutProbe::<#ty>::new().__cl_layout()? }))
                })
                .collect();
            quote!(::std::option::Option::Some(
                ::ratchet::TypeLayout::struct_of(#name_str, vec![#(#parts),*])
            ))
        }
        syn::Data::Enum(data) => {
            let parts: Vec<TokenStream2> = data
                .variants
                .iter()
                .map(|v| {
                    let vname = v.ident.to_string();
                    let fields = fields_of(&v.fields);
                    if fields.is_empty() {
                        quote!((#vname.to_string(), ::std::option::Option::None))
                    } else if fields.len() == 1 {
                        let ty = &fields[0].1;
                        quote!((#vname.to_string(), ::std::option::Option::Some(
                            { use ::ratchet::sv::LayoutDispatch as _; ::ratchet::sv::LayoutProbe::<#ty>::new().__cl_layout()? }
                        )))
                    } else {
                        let tys: Vec<&Type> =
                            fields.iter().map(|f| &f.1).collect();
                        let elems: Vec<TokenStream2> = tys
                            .iter()
                            .map(|ty| quote!({ use ::ratchet::sv::LayoutDispatch as _; ::ratchet::sv::LayoutProbe::<#ty>::new().__cl_layout()? }))
                            .collect();
                        quote!((#vname.to_string(), ::std::option::Option::Some(
                            ::ratchet::TypeLayout::tuple_of(vec![#(#elems),*])
                        )))
                    }
                })
                .collect();
            quote!(::std::option::Option::Some(
                ::ratchet::TypeLayout::enum_of(#name_str, vec![#(#parts),*])
            ))
        }
        syn::Data::Union(_) => quote!(::std::option::Option::None),
    };

    Ok(quote!(
        impl #sv_impl_generics ::ratchet::SvLayout for #name #sv_ty_generics #sv_where_clause {
            fn sv_layout() -> ::std::option::Option<::ratchet::TypeLayout> {
                #sv_layout_body
            }
        }
        impl #impl_generics ::ratchet::TraceValue for #name #ty_generics #where_clause {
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
    for t in &flat {
        match t {
            proc_macro2::TokenTree::Ident(id) => {
                let name = id.to_string();
                if named && !seen_first_ident {
                    seen_first_ident = true;
                    prev_was_dot = false;
                    continue;
                }
                seen_first_ident = true;
                if prev_was_dot
                    || name.starts_with("__formal_")
                    || FORMAL_COMBINATORS.contains(&name.as_str())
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
// unknown leaf = compile error naming the leaf. Refused loudly,
// naming the construct: unbounded `##[m:$]`, goto/non-consecutive
// repetition `[->n]`/`[=n]`, strong/weak until, multi-clock.

struct SvaParser {
    toks: Vec<proc_macro2::TokenTree>,
    pos: usize,
    census: Vec<String>,
    sequences: std::collections::HashMap<String, TokenStream2>,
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
        } else {
            Err(self.err(format!("expected `{s}` in sva! DSL")))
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
        } else {
            Err(self.err(format!("expected `{c}` in sva! DSL")))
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
    /// Take a parenthesized group, returning a sub-parser over it.
    fn group(&mut self) -> syn::Result<SvaParser> {
        match self.next() {
            Some(proc_macro2::TokenTree::Group(g))
                if g.delimiter() == proc_macro2::Delimiter::Parenthesis =>
            {
                Ok(SvaParser {
                    toks: g.stream().into_iter().collect(),
                    pos: 0,
                    census: self.census.clone(),
                    sequences: self.sequences.clone(),
                })
            }
            _ => Err(self.err("expected parenthesized group in sva! DSL".into())),
        }
    }
    fn int_lit(&mut self) -> syn::Result<i128> {
        let neg = self.eat_punct('-');
        match self.next() {
            Some(proc_macro2::TokenTree::Literal(l)) => {
                let v: i128 = l
                    .to_string()
                    .trim_end_matches(|c: char| c.is_ascii_alphabetic())
                    .parse()
                    .map_err(|_| self.err("bad integer literal in sva! DSL".into()))?;
                Ok(if neg { -v } else { v })
            }
            _ => Err(self.err("expected integer literal in sva! DSL".into())),
        }
    }

    // prop := implication
    fn prop(&mut self) -> syn::Result<TokenStream2> {
        let lhs = self.seq_expr()?;
        // |-> / |=> : '|' '-' '>' or '|' '=' '>'
        if self.peek_punct('|') {
            let save = self.pos;
            self.pos += 1;
            if self.eat_punct('-') && self.eat_punct('>') {
                let rhs = self.seq_expr()?;
                return Ok(quote!(::ratchet_formal::prop::Prop::Overlap(
                    Box::new(#lhs),
                    Box::new(#rhs)
                )));
            }
            self.pos = save + 1;
            if self.eat_punct('=') && self.eat_punct('>') {
                let rhs = self.seq_expr()?;
                return Ok(quote!(::ratchet_formal::prop::Prop::NonOverlap(
                    Box::new(#lhs),
                    Box::new(#rhs)
                )));
            }
            self.pos = save;
        }
        Ok(lhs)
    }

    // seq := bool (##n bool | ##[m:n] bool)*
    fn seq_expr(&mut self) -> syn::Result<TokenStream2> {
        // Leading ## delay (e.g. `a |-> ##[1:3] b`): antecedent
        // is the attempt cycle itself.
        let mut cur = if self.peek_punct('#') {
            quote!(::ratchet_formal::prop::Prop::And(vec![]))
        } else {
            self.bool_expr()?
        };
        loop {
            if self.peek_punct('#') {
                self.pos += 1;
                if !self.eat_punct('#') {
                    return Err(self.err("expected `##` delay in sva! DSL".into()));
                }
                if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g)) if g.delimiter() == proc_macro2::Delimiter::Bracket) {
                    // ##[m:n] bracket group
                    let mut sub = match self.next() {
                        Some(proc_macro2::TokenTree::Group(g)) => SvaParser {
                            toks: g.stream().into_iter().collect(),
                            pos: 0,
                            census: self.census.clone(),
                            sequences: self.sequences.clone(),
                        },
                        _ => unreachable!(),
                    };
                    let m = sub.int_lit()?;
                    sub.expect_punct(':')?;
                    if sub.eat_punct('$') {
                        return Err(self.refused("##[m:$] unbounded delay"));
                    }
                    let n = sub.int_lit()?;
                    if m < 0 || n < m {
                        return Err(self.err("bad ##[m:n] bounds in sva! DSL".into()));
                    }
                    let rhs = self.bool_expr()?;
                    let (m, n) = (m as u32, n as u32);
                    cur = quote!(::ratchet_formal::prop::Prop::And(vec![
                        #cur,
                        ::ratchet_formal::prop::Prop::DelayRange(
                            #m,
                            #n,
                            Box::new(#rhs)
                        ),
                    ]));
                } else {
                    let n = self.int_lit()?;
                    if n < 0 {
                        return Err(self.err("negative ## delay".into()));
                    }
                    let rhs = self.bool_expr()?;
                    let n = n as u32;
                    cur = quote!(::ratchet_formal::prop::Prop::And(vec![
                        #cur,
                        ::ratchet_formal::prop::Prop::Delay(#n, Box::new(#rhs)),
                    ]));
                }
            } else {
                break;
            }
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
    fn unary(&mut self) -> syn::Result<TokenStream2> {
        if self.eat_punct('!') {
            let inner = self.unary()?;
            return Ok(quote!(::ratchet_formal::prop::Prop::Not(Box::new(#inner))));
        }
        self.primary()
    }
    fn primary(&mut self) -> syn::Result<TokenStream2> {
        // $past/$rose/$fell/$stable
        if self.eat_punct('$') {
            let fname = match self.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => return Err(self.err("expected system function after `$`".into())),
            };
            let mut sub = self.group()?;
            sub.census = self.census.clone();
            sub.sequences = self.sequences.clone();
            let inner = sub.prop()?;
            return Ok(match fname.as_str() {
                "past" => quote!(::ratchet_formal::prop::Prop::Past(Box::new(#inner))),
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
            let inner = sub.prop()?;
            return self.maybe_repetition(inner);
        }
        // leaf / sequence reference / predicate
        let name = match self.next() {
            Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
            other => {
                return Err(self.err(format!(
                    "expected predicate in sva! DSL, got {:?}",
                    other.map(|t| t.to_string())
                )))
            }
        };
        if ["strong", "weak", "s_until", "until", "s_eventually"].contains(&name.as_str()) {
            return Err(self.refused(&name));
        }
        // field path a.b.c
        let mut leaf = name.clone();
        while self.peek_punct('.') {
            self.pos += 1;
            match self.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => {
                    leaf = format!("{leaf}.{}", id);
                }
                _ => return Err(self.err("bad field path in sva! DSL".into())),
            }
        }
        // sequence reference (no comparison following)
        if leaf == name {
            if let Some(seq) = self.sequences.get(&name).cloned() {
                return self.maybe_repetition(seq);
            }
        }
        // census validation (root ident)
        if !self.census.is_empty() && !self.census.contains(&name) {
            return Err(self.err(format!(
                "sva!: leaf `{name}` is not in the declared census ({}) — unknown leaf",
                self.census.join(", ")
            )));
        }
        // comparison?
        let op = if self.eat_punct('=') {
            if self.eat_punct('=') {
                Some("==")
            } else {
                return Err(self.err("expected `==` in sva! predicate".into()));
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
    /// `[*n]` bounded repetition: holds n consecutive cycles.
    /// `[*]` unbounded and `[->n]`/`[=n]` goto are refused.
    fn maybe_repetition(&mut self, base: TokenStream2) -> syn::Result<TokenStream2> {
        if matches!(self.peek(), Some(proc_macro2::TokenTree::Group(g)) if g.delimiter() == proc_macro2::Delimiter::Bracket) {
            let mut sub = match self.next() {
                Some(proc_macro2::TokenTree::Group(g)) => SvaParser {
                    toks: g.stream().into_iter().collect(),
                    pos: 0,
                    census: self.census.clone(),
                    sequences: self.sequences.clone(),
                },
                _ => unreachable!(),
            };
            // re-dispatch on bracket contents with a sentinel
            let inner = sub.maybe_repetition_inner(base)?;
            return Ok(inner);
        }
        Ok(base)
    }
    fn maybe_repetition_inner(&mut self, base: TokenStream2) -> syn::Result<TokenStream2> {
        if self.eat_punct('*') {
            if self.peek().is_none() {
                return Err(self.refused("[*] unbounded repetition"));
            }
            let n = self.int_lit()?;
            if self.eat_punct(':') {
                return Err(self.refused("[*m:n] repetition range"));
            }
            if n <= 0 {
                return Err(self.err("bad [*n] repetition count".into()));
            }
            let mut terms = Vec::new();
            for k in 0..n as u32 {
                if k == 0 {
                    terms.push(base.clone());
                } else {
                    terms.push(quote!(::ratchet_formal::prop::Prop::Delay(
                        #k,
                        Box::new(#base.clone())
                    )));
                }
            }
            return Ok(quote!(::ratchet_formal::prop::Prop::And(vec![#(#terms),*])));
        }
        if self.peek_punct('-') || self.peek_punct('=') {
            return Err(self.refused("[->n]/[=n] goto/non-consecutive repetition"));
        }
        Err(self.err("expected [*n] repetition in sva! DSL".into()))
    }
}

/// Expand `sva! { ... }` to `Vec<ratchet_formal::prop::NamedProp>`.
pub fn expand_sva(input: TokenStream2) -> syn::Result<TokenStream2> {
    let mut p = SvaParser {
        toks: input.into_iter().collect(),
        pos: 0,
        census: Vec::new(),
        sequences: std::collections::HashMap::new(),
    };
    let mut out: Vec<TokenStream2> = Vec::new();
    while p.peek().is_some() {
        if p.eat_punct(';') {
            continue;
        }
        if p.eat_ident("census") {
            let mut sub = p.group()?;
            while sub.peek().is_some() {
                match sub.next() {
                    Some(proc_macro2::TokenTree::Ident(id)) => {
                        p.census.push(id.to_string())
                    }
                    Some(proc_macro2::TokenTree::Punct(punct))
                        if punct.as_char() == ',' => {}
                    _ => return Err(p.err("bad census list in sva! DSL".into())),
                }
            }
            p.expect_punct(';')?;
            continue;
        }
        if p.eat_ident("sequence") {
            let name = match p.next() {
                Some(proc_macro2::TokenTree::Ident(id)) => id.to_string(),
                _ => return Err(p.err("sequence name expected".into())),
            };
            p.expect_punct(';')?;
            let body = p.prop()?;
            p.expect_punct(';')?;
            p.expect_ident("endsequence")?;
            p.eat_punct(';');
            p.sequences.insert(name, body);
            continue;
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
        let kind = if p.eat_ident("assert") {
            "Assert"
        } else if p.eat_ident("assume") {
            "Assume"
        } else if p.eat_ident("cover") {
            "Cover"
        } else {
            return Err(p.err(
                "expected assert/assume/cover property, sequence, or census in sva! DSL"
                    .into(),
            ));
        };
        p.expect_ident("property")?;
        let mut sub = p.group()?;
        sub.census = p.census.clone();
        sub.sequences = p.sequences.clone();
        // @(posedge clk) — canonical clock, checked.
        sub.expect_punct('@')?;
        let mut clock = sub.group()?;
        if !(clock.eat_ident("posedge") && clock.eat_ident("clk") && clock.peek().is_none())
        {
            return Err(p.refused("clocking other than @(posedge clk) (single-tick)"));
        }
        // disable iff (expr)
        let mut disable: Option<TokenStream2> = None;
        if sub.eat_ident("disable") {
            sub.expect_ident("iff")?;
            let mut dsub = sub.group()?;
            dsub.census = sub.census.clone();
            dsub.sequences = sub.sequences.clone();
            disable = Some(dsub.prop()?);
        }
        let body = sub.prop()?;
        if sub.peek().is_some() {
            return Err(p.err("trailing tokens in sva! property".into()));
        }
        p.expect_punct(';')?;
        let prop_ts = match disable {
            Some(d) => quote!(::ratchet_formal::prop::Prop::DisableIf(
                Box::new(#d),
                Box::new(#body)
            )),
            None => body,
        };
        let kind_ident = syn::Ident::new(kind, proc_macro2::Span::call_site());
        let name_ts = match &label {
            Some(n) => quote!(Some(#n.to_string())),
            None => quote!(None),
        };
        out.push(quote!(::ratchet_formal::prop::NamedProp {
            kind: ::ratchet_formal::prop::PropKind::#kind_ident,
            name: #name_ts,
            prop: #prop_ts,
        }));
    }
    Ok(quote!(vec![#(#out),*]))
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
    collect_contract_roots(&expr, &mut roots);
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

fn collect_contract_roots(e: &syn::Expr, out: &mut Vec<String>) {
    match e {
        syn::Expr::Path(p) => {
            if let Some(seg) = p.path.segments.first() {
                out.push(seg.ident.to_string());
            }
        }
        syn::Expr::Field(f) => collect_contract_roots(&f.base, out),
        syn::Expr::Index(ix) => {
            collect_contract_roots(&ix.expr, out);
            collect_contract_roots(&ix.index, out);
        }
        syn::Expr::MethodCall(mc) => {
            collect_contract_roots(&mc.receiver, out);
            for a in &mc.args {
                collect_contract_roots(a, out);
            }
        }
        syn::Expr::Call(c) => {
            // old(..) / post(..) are phase wrappers, not leaves.
            let is_phase = match &*c.func {
                syn::Expr::Path(p) => p
                    .path
                    .segments
                    .last()
                    .map(|s| matches!(s.ident.to_string().as_str(), "old" | "post"))
                    .unwrap_or(false),
                _ => false,
            };
            if !is_phase {
                collect_contract_roots(&c.func, out);
            }
            for a in &c.args {
                collect_contract_roots(a, out);
            }
        }
        syn::Expr::Binary(b) => {
            collect_contract_roots(&b.left, out);
            collect_contract_roots(&b.right, out);
        }
        syn::Expr::Unary(u) => collect_contract_roots(&u.expr, out),
        syn::Expr::Paren(p) => collect_contract_roots(&p.expr, out),
        syn::Expr::Group(g) => collect_contract_roots(&g.expr, out),
        syn::Expr::Cast(c) => collect_contract_roots(&c.expr, out),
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
fn interface_bound_tokens(attr: Option<&Attribute>) -> syn::Result<TokenStream2> {
    let mut fields: Vec<TokenStream2> = Vec::new();
    if let Some(attr) = attr {
        for (key, value) in parse_attr_args(attr)? {
            let value = value.ok_or_else(|| {
                Error::new_spanned(&key, "interface bound requires a value (e.g. sets = 1)")
            })?;
            match key.to_string().as_str() {
                "vis" => {
                    let v = parse_vis_value(&value)?.tokens();
                    fields.push(quote!(vis: Some(#v)));
                }
                "sets" => fields.push(quote!(max_sets: Some(#value))),
                "consumes" => fields.push(quote!(max_consumes: Some(#value))),
                "payload" => fields.push(quote!(max_payload_writes: Some(#value))),
                "valid" => fields.push(quote!(max_valid_tests: Some(#value))),
                "peeks" => fields.push(quote!(max_peeks: Some(#value))),
                "consumed" => fields.push(quote!(max_consumed_tests: Some(#value))),
                "control" => fields.push(quote!(max_control_tests: Some(#value))),
                "pushes" => fields.push(quote!(max_batch_pushes: Some(#value))),
                "gets" => fields.push(quote!(max_gets: Some(#value))),
                "takes" => fields.push(quote!(max_takes: Some(#value))),
                "field_reads" => fields.push(quote!(max_field_reads: Some(#value))),
                "field_writes" => fields.push(quote!(max_field_writes: Some(#value))),
                "calls" => fields.push(quote!(max_calls: Some(#value))),
                "reads" => fields.push(quote!(max_reads: Some(#value))),
                "writes" => fields.push(quote!(max_writes: Some(#value))),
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
        let arg_ty: TokenStream2 = match arg_tys.len() {
            0 => quote!(()),
            1 => {
                let t = &arg_tys[0];
                quote!(#t)
            }
            _ => quote!((#(#arg_tys),*)),
        };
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
