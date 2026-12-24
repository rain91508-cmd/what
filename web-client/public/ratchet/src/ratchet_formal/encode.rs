//! Source-text encoder (D10 route, as ratchet-sv): one CL
//! component from Rust source text to a [`TransitionSystem`].
//! C1 subset (shape ledger: docs/FORMAL_C1_LEDGER.md):
//!
//! - fields: `#[state]` scalars/`Bits<W>`/structs/enums/
//!   `Option`/tuples/fixed arrays (incl. `Poison<T>` elements
//!   and scalar `Poison<T>`), `#[pending]` single slots,
//!   slot families (`Vec<Pending<T>>` / `[Pending<T>; N]`,
//!   frozen length from config), `PendingBatch<T, N>`
//!   (occupancy Int-sorted, entries payload leaves),
//!   `#[next]` scalars/arrays/structs, `#[caller]` fields as
//!   a named environment abstraction, plain config fields
//!   specialized from config values;
//! - methods: `#[callee]` (guard, vis, family, multi-site),
//!   `#[once]`, `#[commit]`, plain methods and `#[cl_pure]`
//!   helpers inlined (incl. the `&mut self.field` form);
//! - bodies: if/else, match, if-let, let-else, bounded
//!   while/for unrolling, early return, break/continue,
//!   struct/tuple/array/Option/enum values, slot/batch/next/
//!   poison/caller operations, wrapping/saturating/checked
//!   arithmetic, `Bits` operations, casts (sign-aware),
//!   assert macros as safety obligations;
//! - tick = COMMIT (auto-commit, commit blocks, end-of-COMMIT
//!   clearing) then ONCE actions (callee calls + once blocks)
//!   interleaved in the derived schedule: edges are exactly
//!   the elaborator's (next RAW, vis-generated, order
//!   witnesses), ambiguity is refused by name, and callee
//!   legality is guard + the exact derived-`rdy` formula
//!   (set-writes minus consume-before-set, batch capacity
//!   segments), evaluated at the call's schedule point.
//!
//! Safety obligations (overflow/OOB/shift/div-zero, slot and
//! batch lifecycle, poison, next, assert, unwrap) are
//! collected per class during lowering into
//! `TransitionSystem::obligations`; discharge is the
//! caller's gate. Anything outside the subset is a named
//! error, never a silent skip.

use crate::contract::{lower_contract_expr, Contract, ContractCensus};
use crate::prop::Prop;
use crate::smt::{Expr, Sort};
use crate::ts::{Env, TransitionSystem, Var};
use std::collections::{BTreeMap, BTreeSet};
use syn::parse::Parser as _;

#[derive(Clone, Debug, Default)]
pub struct EncodeConfig {
    pub component: String,
    pub type_params: BTreeMap<String, String>,
    pub const_params: BTreeMap<String, i64>,
    pub bool_params: BTreeMap<String, bool>,
    /// Frozen `Vec<..>` field lengths, by field name.
    pub field_lens: BTreeMap<String, usize>,
    /// Plain config-field values, as Rust expression text.
    pub config_values: BTreeMap<String, String>,
    /// Schedule order witnesses (action names; callee names
    /// resolve to their external pseudo-action).
    pub order_before: Vec<(String, String)>,
    /// External call sites per callee method (default 1),
    /// chained in program order at the schedule point.
    pub method_sites: BTreeMap<String, usize>,
    /// Explicit ONCE action order by action index (indices are
    /// those of `Encoded::schedule_dag` from a base encode of
    /// the same sources/config). Validated as a legal linear
    /// extension of the derived DAG. With `schedule_subset`,
    /// exactly these actions execute (COMMIT skipped): the
    /// C4 pair-commutativity encoding. Without it, this must
    /// be a permutation of all actions.
    pub schedule_order: Option<Vec<usize>>,
    /// Execute only `schedule_order` actions, skipping COMMIT
    /// (mid-tick leaf state is the symbolic pre-state).
    pub schedule_subset: bool,
    /// Encoder-level mutation for formal negative controls:
    /// drop these derived schedule edges (action indices)
    /// before ambiguity/order validation. Recorded in the
    /// transition system's assumptions; never set by corpus
    /// configs.
    pub schedule_drop_edges: Vec<(usize, usize)>,
}

impl EncodeConfig {
    pub fn new(component: &str) -> Self {
        EncodeConfig {
            component: component.into(),
            ..Default::default()
        }
    }
    pub fn type_param(mut self, k: &str, v: &str) -> Self {
        self.type_params.insert(k.into(), v.into());
        self
    }
    pub fn const_param(mut self, k: &str, v: i64) -> Self {
        self.const_params.insert(k.into(), v);
        self
    }
    pub fn bool_param(mut self, k: &str, v: bool) -> Self {
        self.bool_params.insert(k.into(), v);
        self
    }
    pub fn field_len(mut self, k: &str, v: usize) -> Self {
        self.field_lens.insert(k.into(), v);
        self
    }
    pub fn config_value(mut self, k: &str, v: &str) -> Self {
        self.config_values.insert(k.into(), v.into());
        self
    }
    pub fn order_before(mut self, a: &str, b: &str) -> Self {
        self.order_before.push((a.into(), b.into()));
        self
    }
    pub fn method_sites(mut self, k: &str, v: usize) -> Self {
        self.method_sites.insert(k.into(), v);
        self
    }
    pub fn schedule_order(mut self, order: Vec<usize>) -> Self {
        self.schedule_order = Some(order);
        self
    }
    pub fn schedule_subset(mut self, order: Vec<usize>) -> Self {
        self.schedule_order = Some(order);
        self.schedule_subset = true;
        self
    }
    pub fn schedule_drop_edge(mut self, a: usize, b: usize) -> Self {
        self.schedule_drop_edges.push((a, b));
        self
    }
}

/// One ONCE schedule action (callee pseudo-action or once
/// block), as exposed for C4 schedule-invariance checking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleAction {
    pub index: usize,
    pub name: String,
    pub display: String,
    /// "once" or "callee".
    pub kind: String,
    pub family_idx: Option<usize>,
    pub site: usize,
}

/// The derived schedule DAG plus the order this encoding
/// executed. Edges are (before, after) action indices:
/// next RAW + vis-generated + accepted order witnesses
/// (minus any explicitly dropped mutation edges).
#[derive(Clone, Debug, Default)]
pub struct ScheduleDag {
    pub actions: Vec<ScheduleAction>,
    pub edges: Vec<(usize, usize)>,
    pub order: Vec<usize>,
}

pub type EncResult<T> = Result<T, String>;
fn err<T>(m: impl Into<String>) -> EncResult<T> {
    Err(m.into())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Vis {
    Bypass,
    Pipe,
}

impl Vis {
    fn name(&self) -> &'static str {
        match self {
            Vis::Bypass => "bypass",
            Vis::Pipe => "pipe",
        }
    }
}

/// Resolved value type. Leaves are flattened: scalar leaf at
/// suffix "", struct `.field`, tuple `.0`, array `[i]`,
/// Option `.is_some` + `.value<suffix>`, enum `.tag` +
/// `.v<variant><suffix>`.
#[derive(Clone, Debug, PartialEq)]
enum Ty {
    Bool,
    /// Plain integer (overflow faults) or `Bits<W>`
    /// (wrapping); both BV-sorted at declared width.
    Int { width: u32, signed: bool, bits: bool },
    Unit,
    Struct(String, Vec<(String, Ty)>),
    Tuple(Vec<Ty>),
    Array(Box<Ty>, usize),
    Option(Box<Ty>),
    Enum(String, Vec<(String, Vec<Ty>)>),
}

impl Ty {
    fn scalar_sort(&self) -> Option<Sort> {
        match self {
            Ty::Bool => Some(Sort::Bool),
            Ty::Int { width, .. } => Some(Sort::Bv(*width)),
            _ => None,
        }
    }
    fn is_bits(&self) -> bool {
        matches!(self, Ty::Int { bits: true, .. })
    }
    fn is_signed(&self) -> bool {
        matches!(self, Ty::Int { signed: true, .. })
    }
    fn width(&self) -> Option<u32> {
        match self {
            Ty::Int { width, .. } => Some(*width),
            _ => None,
        }
    }
    fn leaves(&self, out: &mut Vec<(String, Sort)>) {
        self.leaves_at("", out);
    }
    fn leaves_at(&self, prefix: &str, out: &mut Vec<(String, Sort)>) {
        match self {
            Ty::Bool => out.push((prefix.into(), Sort::Bool)),
            Ty::Int { width, .. } => out.push((prefix.into(), Sort::Bv(*width))),
            Ty::Unit => {}
            Ty::Struct(_, fields) => {
                for (n, t) in fields {
                    t.leaves_at(&format!("{prefix}.{n}"), out);
                }
            }
            Ty::Tuple(ts) => {
                for (i, t) in ts.iter().enumerate() {
                    t.leaves_at(&format!("{prefix}.{i}"), out);
                }
            }
            Ty::Array(t, n) => {
                for i in 0..*n {
                    t.leaves_at(&format!("{prefix}[{i}]"), out);
                }
            }
            Ty::Option(t) => {
                out.push((format!("{prefix}.is_some"), Sort::Bool));
                t.leaves_at(&format!("{prefix}.value"), out);
            }
            Ty::Enum(_, variants) => {
                out.push((format!("{prefix}.tag"), Sort::Bv(8)));
                for (i, (_, ts)) in variants.iter().enumerate() {
                    for (j, t) in ts.iter().enumerate() {
                        t.leaves_at(&format!("{prefix}.v{i}.{j}"), out);
                    }
                }
            }
        }
    }
    fn describe(&self) -> String {
        match self {
            Ty::Bool => "bool".into(),
            Ty::Int { width, signed, bits } => {
                if *bits {
                    format!("Bits<{width}>")
                } else if *signed {
                    format!("i{width}")
                } else {
                    format!("u{width}")
                }
            }
            Ty::Unit => "()".into(),
            Ty::Struct(n, _) => n.clone(),
            Ty::Tuple(ts) => format!(
                "({})",
                ts.iter().map(|t| t.describe()).collect::<Vec<_>>().join(", ")
            ),
            Ty::Array(t, n) => format!("[{}; {n}]", t.describe()),
            Ty::Option(t) => format!("Option<{}>", t.describe()),
            Ty::Enum(n, _) => n.clone(),
        }
    }
}

/// A lowered value: flattened leaves keyed by suffix.
#[derive(Clone, Debug)]
struct Val {
    ty: Ty,
    leaves: BTreeMap<String, Expr>,
}

impl Val {
    fn scalar(ty: Ty, e: Expr) -> Val {
        let mut leaves = BTreeMap::new();
        leaves.insert(String::new(), e);
        Val { ty, leaves }
    }
    fn bool_v(e: Expr) -> Val {
        Val::scalar(Ty::Bool, e)
    }
    fn unit() -> Val {
        Val { ty: Ty::Unit, leaves: BTreeMap::new() }
    }
    fn zero(ty: Ty) -> Val {
        let mut spec = Vec::new();
        ty.leaves(&mut spec);
        let leaves = spec
            .into_iter()
            .map(|(s, sort)| (s, zero_expr(sort)))
            .collect();
        Val { ty, leaves }
    }
    /// The scalar leaf; unit reads as true (placeholder).
    fn expr(&self) -> Expr {
        self.leaves
            .get("")
            .cloned()
            .unwrap_or(Expr::Bool(true))
    }
    fn sub(&self, prefix: &str, ty: Ty) -> Val {
        let mut leaves = BTreeMap::new();
        for (k, v) in &self.leaves {
            if let Some(rest) = k.strip_prefix(prefix) {
                leaves.insert(rest.to_string(), v.clone());
            }
        }
        Val { ty, leaves }
    }
    fn with_prefix(&self, prefix: &str, out: &mut BTreeMap<String, Expr>) {
        for (k, v) in &self.leaves {
            out.insert(format!("{prefix}{k}"), v.clone());
        }
    }
}

/// Expand a `None` placeholder value (Option<()>, is_some
/// leaf only) to the resolved Option<T> shape, zero-filling
/// the don't-care value leaves. Recurses through struct /
/// tuple / array fields so `AllocReq { data: None, .. }`
/// carries the full leaf set of AllocReq<T>. Any other
/// shape mismatch is left untouched for the caller's
/// missing-leaf refusal to name.
fn expand_none(val: &Val, ty: &Ty) -> Val {
    match (ty, &val.ty) {
        (Ty::Option(inner), Ty::Option(vinner)) => {
            if **vinner == Ty::Unit {
                let mut leaves = BTreeMap::new();
                leaves.insert(
                    ".is_some".to_string(),
                    val.leaves
                        .get(".is_some")
                        .cloned()
                        .unwrap_or(Expr::Bool(false)),
                );
                Val::zero((**inner).clone()).with_prefix(".value", &mut leaves);
                Val { ty: ty.clone(), leaves }
            } else {
                let sub = val.sub(".value", (**vinner).clone());
                let sub = expand_none(&sub, inner);
                let mut leaves = BTreeMap::new();
                leaves.insert(
                    ".is_some".to_string(),
                    val.leaves
                        .get(".is_some")
                        .cloned()
                        .unwrap_or(Expr::Bool(false)),
                );
                sub.with_prefix(".value", &mut leaves);
                Val { ty: ty.clone(), leaves }
            }
        }
        (Ty::Struct(_, fields), Ty::Struct(_, _)) => {
            let mut leaves = BTreeMap::new();
            for (fname, fty) in fields {
                let sub = val.sub(&format!(".{fname}"), fty.clone());
                // sub() loses the value's own type; only
                // recurse when the leaf shape is Option-like.
                let sub = if matches!(fty, Ty::Option(_))
                    && !sub.leaves.contains_key(".value")
                    && sub.leaves.contains_key(".is_some")
                {
                    expand_none(
                        &Val {
                            ty: Ty::Option(Box::new(Ty::Unit)),
                            leaves: sub.leaves.clone(),
                        },
                        fty,
                    )
                } else {
                    sub
                };
                sub.with_prefix(&format!(".{fname}"), &mut leaves);
            }
            // Preserve auxiliary leaves.
            for (k, v) in &val.leaves {
                leaves.entry(k.clone()).or_insert_with(|| v.clone());
            }
            Val { ty: ty.clone(), leaves }
        }
        _ => val.clone(),
    }
}

fn zero_expr(sort: Sort) -> Expr {
    match sort {
        Sort::Bool => Expr::Bool(false),
        Sort::Bv(w) => Expr::bv(0, w),
        Sort::Int => Expr::int(0),
    }
}

fn attr_name(a: &syn::Attribute) -> String {
    a.path()
        .segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

/// Const generic argument value: `Bits<8>`, `Bits<W>` (syn
/// parses the latter as a type path naming the const).
fn generic_arg_const(
    a: &syn::GenericArgument,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> Option<i64> {
    match a {
        syn::GenericArgument::Const(e) => {
            const_eval_int(e, cfg, subst, world).ok()
        }
        syn::GenericArgument::Type(syn::Type::Path(tp))
            if tp.path.segments.len() == 1 =>
        {
            let id = tp.path.segments.last().unwrap().ident.to_string();
            subst
                .consts
                .get(&id)
                .copied()
                .or_else(|| cfg.const_params.get(&id).copied())
        }
        _ => None,
    }
}

fn ty_text(ty: &syn::Type) -> String {
    quote::ToTokens::to_token_stream(ty)
        .to_string()
        .replace(' ', "")
}

// ---------- world: structs, enums, helpers, consts ----------

#[derive(Clone)]
struct StructDef {
    type_params: Vec<String>,
    const_params: Vec<String>,
    fields: Vec<(String, syn::Type)>,
    tuple_fields: Option<Vec<syn::Type>>,
}

#[derive(Clone)]
struct EnumDef {
    type_params: Vec<String>,
    const_params: Vec<String>,
    variants: Vec<(String, Vec<syn::Type>)>,
    /// Struct-variant field names, parallel to variants.
    variant_fields: Vec<Vec<Option<String>>>,
}

#[derive(Clone)]
struct FnDef {
    name: String,
    type_params: Vec<String>,
    const_params: Vec<String>,
    args: Vec<(String, syn::Type)>,
    ret: Option<syn::Type>,
    block: syn::Block,
}

#[derive(Default)]
struct World {
    structs: BTreeMap<String, StructDef>,
    enums: BTreeMap<String, EnumDef>,
    fns: Vec<FnDef>,
    consts: BTreeMap<String, syn::Expr>,
    /// `#[cl_interface]` contracts (§3 API/impl): interface name ->
    /// (type params, methods (name, arg types, ret type)). A
    /// contract caller encodes as Caller<Arg, Ret>; the bound is
    /// the assume/guarantee boundary checked at elaboration, not
    /// re-proved here.
    interfaces: BTreeMap<String, (Vec<String>, Vec<(String, Vec<syn::Type>, syn::Type)>)>,
}

fn generic_names(g: &syn::Generics) -> (Vec<String>, Vec<String>) {
    let mut tys = Vec::new();
    let mut consts = Vec::new();
    for p in &g.params {
        match p {
            syn::GenericParam::Type(t) => tys.push(t.ident.to_string()),
            syn::GenericParam::Const(c) => consts.push(c.ident.to_string()),
            syn::GenericParam::Lifetime(_) => {}
        }
    }
    (tys, consts)
}

fn collect_world(items: &[syn::Item], world: &mut World) {
    for item in items {
        match item {
            syn::Item::Struct(s) => {
                let (tp, cp) = generic_names(&s.generics);
                let (fields, tuple_fields) = match &s.fields {
                    syn::Fields::Named(named) => (
                        named
                            .named
                            .iter()
                            .map(|f| {
                                (f.ident.as_ref().unwrap().to_string(), f.ty.clone())
                            })
                            .collect(),
                        None,
                    ),
                    syn::Fields::Unnamed(u) => (
                        Vec::new(),
                        Some(u.unnamed.iter().map(|f| f.ty.clone()).collect()),
                    ),
                    syn::Fields::Unit => (Vec::new(), None),
                };
                world.structs.entry(s.ident.to_string()).or_insert(StructDef {
                    type_params: tp,
                    const_params: cp,
                    fields,
                    tuple_fields,
                });
            }
            syn::Item::Enum(e) => {
                let (tp, cp) = generic_names(&e.generics);
                let variants = e
                    .variants
                    .iter()
                    .map(|v| {
                        let ts = match &v.fields {
                            syn::Fields::Unnamed(u) => {
                                u.unnamed.iter().map(|f| f.ty.clone()).collect()
                            }
                            syn::Fields::Named(named) => {
                                named.named.iter().map(|f| f.ty.clone()).collect()
                            }
                            syn::Fields::Unit => Vec::new(),
                        };
                        (v.ident.to_string(), ts)
                    })
                    .collect();
                let variant_fields = e
                    .variants
                    .iter()
                    .map(|v| match &v.fields {
                        syn::Fields::Named(named) => named
                            .named
                            .iter()
                            .map(|f| f.ident.as_ref().map(|i| i.to_string()))
                            .collect(),
                        syn::Fields::Unnamed(u) => {
                            vec![None; u.unnamed.len()]
                        }
                        syn::Fields::Unit => Vec::new(),
                    })
                    .collect();
                world.enums.entry(e.ident.to_string()).or_insert(EnumDef {
                    type_params: tp,
                    const_params: cp,
                    variants,
                    variant_fields,
                });
            }
            syn::Item::Trait(t)
                if t.attrs.iter().any(|a| attr_name(a) == "cl_interface") =>
            {
                let (tp, _) = generic_names(&t.generics);
                let mut methods = Vec::new();
                for it in &t.items {
                    if let syn::TraitItem::Fn(m) = it {
                        let args: Vec<syn::Type> = m
                            .sig
                            .inputs
                            .iter()
                            .filter_map(|a| match a {
                                syn::FnArg::Typed(pt) => Some((*pt.ty).clone()),
                                _ => None,
                            })
                            .collect();
                        let ret: syn::Type = match &m.sig.output {
                            syn::ReturnType::Default => syn::parse_quote!(()),
                            syn::ReturnType::Type(_, ty) => (**ty).clone(),
                        };
                        methods.push((m.sig.ident.to_string(), args, ret));
                    }
                }
                world
                    .interfaces
                    .entry(t.ident.to_string())
                    .or_insert((tp, methods));
            }
            syn::Item::Fn(f) => {
                let (tp, cp) = generic_names(&f.sig.generics);
                let mut args = Vec::new();
                for input in &f.sig.inputs {
                    if let syn::FnArg::Typed(t) = input {
                        let name = match &*t.pat {
                            syn::Pat::Ident(p) => p.ident.to_string(),
                            _ => continue,
                        };
                        args.push((name, (*t.ty).clone()));
                    }
                }
                let ret = match &f.sig.output {
                    syn::ReturnType::Default => None,
                    syn::ReturnType::Type(_, ty) => Some((**ty).clone()),
                };
                world.fns.push(FnDef {
                    name: f.sig.ident.to_string(),
                    type_params: tp,
                    const_params: cp,
                    args,
                    ret,
                    block: (*f.block).clone(),
                });
            }
            syn::Item::Const(c) => {
                world
                    .consts
                    .entry(c.ident.to_string())
                    .or_insert((*c.expr).clone());
            }
            syn::Item::Mod(m) => {
                if let Some((_, items)) = &m.content {
                    collect_world(items, world);
                }
            }
            syn::Item::Impl(imp) => {
                // Plain methods are collected per-component in
                // parse_component; helper impls on payload
                // structs are collected here by method name.
                // Associated consts: `Type::NAME` key.
                let self_ty = match &*imp.self_ty {
                    syn::Type::Path(tp) => tp
                        .path
                        .segments
                        .last()
                        .map(|seg| seg.ident.to_string()),
                    _ => None,
                };
                for it in &imp.items {
                    if let syn::ImplItem::Const(c) = it {
                        if let Some(st) = &self_ty {
                            world
                                .consts
                                .entry(format!("{st}::{}", c.ident))
                                .or_insert(c.expr.clone());
                        }
                    }
                    if let syn::ImplItem::Fn(m) = it {
                        let kind = m
                            .attrs
                            .iter()
                            .map(attr_name)
                            .find(|a| ["callee", "once", "commit"].contains(&a.as_str()));
                        if kind.is_some() {
                            continue;
                        }
                        let (tp, cp) = generic_names(&m.sig.generics);
                        let mut args = Vec::new();
                        for input in &m.sig.inputs {
                            if let syn::FnArg::Typed(t) = input {
                                let name = match &*t.pat {
                                    syn::Pat::Ident(p) => p.ident.to_string(),
                                    _ => continue,
                                };
                                args.push((name, (*t.ty).clone()));
                            }
                        }
                        let ret = match &m.sig.output {
                            syn::ReturnType::Default => None,
                            syn::ReturnType::Type(_, ty) => Some((**ty).clone()),
                        };
                        world.fns.push(FnDef {
                            name: m.sig.ident.to_string(),
                            type_params: tp,
                            const_params: cp,
                            args,
                            ret,
                            block: m.block.clone(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

impl World {
    fn find_fn(&self, name: &str) -> Option<&FnDef> {
        self.fns.iter().find(|f| f.name == name)
    }
}

// ---------- type resolution ----------

#[derive(Clone, Default)]
struct Subst {
    types: BTreeMap<String, Ty>,
    consts: BTreeMap<String, i64>,
}

fn const_eval_int(
    e: &syn::Expr,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> EncResult<i64> {
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => i
                .base10_parse::<i64>()
                .map_err(|e| format!("const int: {e}")),
            syn::Lit::Bool(b) => Ok(b.value as i64),
            _ => err("const literal form outside formal subset"),
        },
        syn::Expr::Path(p) => {
            let id = p.path.segments.last().unwrap().ident.to_string();
            if let Some(v) = subst.consts.get(&id) {
                return Ok(*v);
            }
            if let Some(v) = cfg.const_params.get(&id) {
                return Ok(*v);
            }
            if let Some(v) = cfg.bool_params.get(&id) {
                return Ok(*v as i64);
            }
            if let Some(ce) = world.consts.get(&id) {
                return const_eval_int(ce, cfg, subst, world);
            }
            err(format!("const `{id}` not in encode config (named refusal)"))
        }
        syn::Expr::Paren(p) => const_eval_int(&p.expr, cfg, subst, world),
        syn::Expr::Group(g) => const_eval_int(&g.expr, cfg, subst, world),
        syn::Expr::Unary(u) => {
            let v = const_eval_int(&u.expr, cfg, subst, world)?;
            match u.op {
                syn::UnOp::Neg(_) => Ok(-v),
                syn::UnOp::Not(_) => Ok((v == 0) as i64),
                _ => err("const unary form outside formal subset"),
            }
        }
        syn::Expr::Binary(b) => {
            use syn::BinOp::*;
            let a = const_eval_int(&b.left, cfg, subst, world)?;
            let c = const_eval_int(&b.right, cfg, subst, world)?;
            Ok(match b.op {
                Add(_) => a + c,
                Sub(_) => a - c,
                Mul(_) => a * c,
                Div(_) => {
                    if c == 0 {
                        return err("const division by zero");
                    }
                    a / c
                }
                Rem(_) => a % c,
                Shl(_) => a << c,
                Shr(_) => a >> c,
                BitAnd(_) => a & c,
                BitOr(_) => a | c,
                BitXor(_) => a ^ c,
                Eq(_) => (a == c) as i64,
                Ne(_) => (a != c) as i64,
                Lt(_) => (a < c) as i64,
                Le(_) => (a <= c) as i64,
                Gt(_) => (a > c) as i64,
                Ge(_) => (a >= c) as i64,
                And(_) => (a != 0 && c != 0) as i64,
                Or(_) => (a != 0 || c != 0) as i64,
                _ => return err("const binary form outside formal subset"),
            })
        }
        syn::Expr::Cast(c) => const_eval_int(&c.expr, cfg, subst, world),
        other => err(format!(
            "const expression form outside formal subset: {}",
            quote::ToTokens::to_token_stream(other)
        )),
    }
}

fn resolve_ty(
    ty: &syn::Type,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> EncResult<Ty> {
    match ty {
        syn::Type::Reference(r) => resolve_ty(&r.elem, cfg, subst, world),
        syn::Type::Paren(p) => resolve_ty(&p.elem, cfg, subst, world),
        syn::Type::Group(g) => resolve_ty(&g.elem, cfg, subst, world),
        syn::Type::Tuple(t) => {
            if t.elems.is_empty() {
                Ok(Ty::Unit)
            } else {
                let ts = t
                    .elems
                    .iter()
                    .map(|e| resolve_ty(e, cfg, subst, world))
                    .collect::<EncResult<Vec<_>>>()?;
                Ok(Ty::Tuple(ts))
            }
        }
        syn::Type::Array(arr) => {
            let len = const_eval_int(&arr.len, cfg, subst, world)?;
            if len < 0 {
                return err("array length negative");
            }
            Ok(Ty::Array(
                Box::new(resolve_ty(&arr.elem, cfg, subst, world)?),
                len as usize,
            ))
        }
        syn::Type::Path(p) => {
            let seg = p.path.segments.last().unwrap();
            let name = seg.ident.to_string();
            // Type-parameter substitution (config or local).
            if p.path.segments.len() == 1 {
                if let Some(t) = subst.types.get(&name) {
                    return Ok(t.clone());
                }
                if let Some(text) = cfg.type_params.get(&name) {
                    let parsed: syn::Type = syn::parse_str(text)
                        .map_err(|e| format!("type param {name}={text}: {e}"))?;
                    return resolve_ty(&parsed, cfg, subst, world);
                }
            }
            let args: Vec<&syn::GenericArgument> = match &seg.arguments {
                syn::PathArguments::AngleBracketed(ab) => ab.args.iter().collect(),
                _ => Vec::new(),
            };
            let type_args: Vec<&syn::Type> = args
                .iter()
                .filter_map(|a| match a {
                    syn::GenericArgument::Type(t) => Some(t),
                    _ => None,
                })
                .collect();
            let const_args: Vec<i64> = args
                .iter()
                .filter_map(|a| match a {
                    syn::GenericArgument::Const(e) => {
                        const_eval_int(e, cfg, subst, world).ok()
                    }
                    // `Bits<W>`: syn parses the const generic
                    // argument as a type path naming the const.
                    syn::GenericArgument::Type(syn::Type::Path(tp))
                        if tp.path.segments.len() == 1 =>
                    {
                        let id = tp
                            .path
                            .segments
                            .last()
                            .unwrap()
                            .ident
                            .to_string();
                        subst
                            .consts
                            .get(&id)
                            .copied()
                            .or_else(|| cfg.const_params.get(&id).copied())
                    }
                    _ => None,
                })
                .collect();
            let int_ty = |width: u32, signed: bool| Ty::Int {
                width,
                signed,
                bits: false,
            };
            Ok(match name.as_str() {
                "bool" => Ty::Bool,
                "u8" => int_ty(8, false),
                "i8" => int_ty(8, true),
                "u16" => int_ty(16, false),
                "i16" => int_ty(16, true),
                "u32" => int_ty(32, false),
                "i32" => int_ty(32, true),
                "u64" | "usize" => int_ty(64, false),
                "i64" | "isize" => int_ty(64, true),
                "u128" => int_ty(128, false),
                "i128" => int_ty(128, true),
                "Bits" => {
                    let w = const_args.first().copied().ok_or_else(|| {
                        format!("Bits width not const-evaluable in `{}`", ty_text(ty))
                    })?;
                    if !(1..=128).contains(&w) {
                        return err(format!(
                            "Bits<{w}> width outside formal subset (1..=128; wider Bits refused by name)"
                        ));
                    }
                    Ty::Int { width: w as u32, signed: false, bits: true }
                }
                "Option" => {
                    let inner = type_args
                        .first()
                        .ok_or("Option without type argument")?;
                    Ty::Option(Box::new(resolve_ty(inner, cfg, subst, world)?))
                }
                "Poison" => {
                    let inner = type_args
                        .first()
                        .ok_or("Poison without type argument")?;
                    resolve_ty(inner, cfg, subst, world)?
                }
                // Const<T> (§1): an elaboration constant; encodes
                // as its inner type with the config value, exactly
                // as the plain config field it was minted from.
                "Const" => {
                    let inner = type_args
                        .first()
                        .ok_or("Const without type argument")?;
                    resolve_ty(inner, cfg, subst, world)?
                }
                _ => {
                    if let Some(def) = world.structs.get(&name) {
                        let mut sub = subst.clone();
                        for (i, tp) in def.type_params.iter().enumerate() {
                            if let Some(t) = type_args.get(i) {
                                sub.types
                                    .insert(tp.clone(), resolve_ty(t, cfg, subst, world)?);
                            }
                        }
                        for (i, cp) in def.const_params.iter().enumerate() {
                            if let Some(v) = const_args.get(i) {
                                sub.consts.insert(cp.clone(), *v);
                            }
                        }
                        if let Some(tfs) = &def.tuple_fields {
                            let ts = tfs
                                .iter()
                                .map(|t| resolve_ty(t, cfg, &sub, world))
                                .collect::<EncResult<Vec<_>>>()?;
                            Ty::Tuple(ts)
                        } else {
                            let fields = def
                                .fields
                                .iter()
                                .map(|(n, t)| {
                                    Ok((n.clone(), resolve_ty(t, cfg, &sub, world)?))
                                })
                                .collect::<EncResult<Vec<_>>>()?;
                            Ty::Struct(name.clone(), fields)
                        }
                    } else if let Some(def) = world.enums.get(&name) {
                        let mut sub = subst.clone();
                        for (i, tp) in def.type_params.iter().enumerate() {
                            if let Some(t) = type_args.get(i) {
                                sub.types
                                    .insert(tp.clone(), resolve_ty(t, cfg, subst, world)?);
                            }
                        }
                        for (i, cp) in def.const_params.iter().enumerate() {
                            if let Some(v) = const_args.get(i) {
                                sub.consts.insert(cp.clone(), *v);
                            }
                        }
                        let variants = def
                            .variants
                            .iter()
                            .map(|(n, ts)| {
                                Ok((
                                    n.clone(),
                                    ts.iter()
                                        .map(|t| resolve_ty(t, cfg, &sub, world))
                                        .collect::<EncResult<Vec<_>>>()?,
                                ))
                            })
                            .collect::<EncResult<Vec<_>>>()?;
                        Ty::Enum(name.clone(), variants)
                    } else {
                        return err(format!(
                            "unsupported type `{}` in formal subset (named refusal)",
                            ty_text(ty)
                        ));
                    }
                }
            })
        }
        other => err(format!(
            "type form outside formal subset: {}",
            quote::ToTokens::to_token_stream(other)
        )),
    }
}

/// Infer generic substitutions from an argument type against a
/// parameter type pattern (`Bits<W>`, `[T; N]`, `Struct<T>`).
fn infer_subst(
    pat: &syn::Type,
    arg: &Ty,
    cfg: &EncodeConfig,
    subst: &mut Subst,
    world: &World,
) {
    if let syn::Type::Path(p) = pat {
        let seg = p.path.segments.last().unwrap();
        let name = seg.ident.to_string();
        let args: Vec<&syn::GenericArgument> = match &seg.arguments {
            syn::PathArguments::AngleBracketed(ab) => ab.args.iter().collect(),
            _ => Vec::new(),
        };
        match name.as_str() {
            "Bits" => {
                if let Some(w) = arg.width() {
                    // Bits<W>: syn may parse W as a const
                    // argument or as a type path.
                    let id = match args.first() {
                        Some(syn::GenericArgument::Const(syn::Expr::Path(cp))) => {
                            Some(cp.path.segments.last().unwrap().ident.to_string())
                        }
                        Some(syn::GenericArgument::Type(syn::Type::Path(tp)))
                            if tp.path.segments.len() == 1 =>
                        {
                            Some(
                                tp.path
                                    .segments
                                    .last()
                                    .unwrap()
                                    .ident
                                    .to_string(),
                            )
                        }
                        _ => None,
                    };
                    if let Some(id) = id {
                        subst.consts.entry(id).or_insert(w as i64);
                    }
                }
            }
            "Option" => {
                if let (Some(syn::GenericArgument::Type(t)), Ty::Option(inner)) =
                    (args.first(), arg)
                {
                    // `None` placeholder: Option<()> carries no
                    // payload type information.
                    if **inner != Ty::Unit {
                        infer_subst(t, inner, cfg, subst, world);
                    }
                }
            }
            _ => {
                if args.is_empty() && p.path.segments.len() == 1 {
                    // Bare type parameter: a unit value binds
                    // () (e.g. PacketBeat param: ()); the None
                    // placeholder is Option<()> and is skipped
                    // in the Option arm above, not here.
                    subst.types.entry(name).or_insert_with(|| arg.clone());
                    return;
                }
                // Struct pattern: infer from field types
                // (CounterState<W> against resolved fields
                // gives W from the Bits<W> field).
                if let Ty::Struct(_, fields) = arg {
                    if let Some(def) = world.structs.get(&name).cloned() {
                        for (fname, fty) in &def.fields {
                            if let Some((_, aty)) =
                                fields.iter().find(|(n, _)| n == fname)
                            {
                                infer_subst(fty, aty, cfg, subst, world);
                            }
                        }
                        if let (Some(tfs), Ty::Tuple(ts)) =
                            (&def.tuple_fields, arg)
                        {
                            for (fty, aty) in tfs.iter().zip(ts.iter()) {
                                infer_subst(fty, aty, cfg, subst, world);
                            }
                        }
                    }
                }
                // Const generic arguments naming parameters
                // whose value is already known stay; type
                // arguments that are bare parameters bind to
                // the corresponding resolved field type via
                // the struct walk above.
            }
        }
    } else if let syn::Type::Array(arr) = pat {
        if let Ty::Array(inner, n) = arg {
            if let syn::Expr::Path(cp) = &arr.len {
                let id = cp.path.segments.last().unwrap().ident.to_string();
                subst.consts.entry(id).or_insert(*n as i64);
            }
            infer_subst(&arr.elem, inner, cfg, subst, world);
        }
    } else if let syn::Type::Reference(r) = pat {
        infer_subst(&r.elem, arg, cfg, subst, world);
    }
    let _ = cfg;
}

// ---------- component parse ----------

#[derive(Clone, Debug)]
enum FieldKind {
    State { ty: Ty, poison: bool },
    Pending { payload: Ty, vis: Option<Vis>, family: Option<usize> },
    Batch { payload: Ty, cap: usize, vis: Option<Vis>, family: Option<usize> },
    Next { ty: Ty },
    Caller { arg: Ty, ret: Ty, family: Option<usize> },
    /// Plain field: config-specialized value type if known.
    Plain { ty: Option<Ty> },
    /// Probe field (probe layers): observation only, excluded
    /// from the transition system — no state variable, no
    /// schedule touch, no property leaf. Referencing it in a
    /// body/property is a named refusal (checked code may not
    /// read probes; the macro/driver layers reject it first).
    /// An `rw` probe (force/release Q7) is excluded likewise:
    /// force is a testbench action, not modeled as an input;
    /// proofs are stated under no-force (named exclusion).
    Probe { ty: Ty, rw: bool },
}

#[derive(Clone)]
struct Field {
    name: String,
    kind: FieldKind,
    default: Option<syn::Expr>,
    uninit: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MethodKind {
    Callee,
    Once,
    Commit,
    Plain,
}

#[derive(Clone)]
struct Method {
    name: String,
    kind: MethodKind,
    guard: Option<syn::Expr>,
    vis: Option<Vis>,
    family: bool,
    family_param: Option<String>,
    args: Vec<(String, Ty)>,
    ret: Ty,
    block: syn::Block,
    /// `#[requires]`/`#[ensures]` contract predicates (C2),
    /// callee methods only; lowered in encode().
    requires: Option<syn::Expr>,
    ensures: Option<syn::Expr>,
    /// False for plain methods whose signature is outside the
    /// subset (constructors returning Self, Sim arguments):
    /// they are never inlined; calling one refuses by name.
    usable: bool,
}

struct Component {
    fields: Vec<Field>,
    methods: Vec<Method>,
    invariant: Option<Prop>,
    props: Vec<(String, Prop)>,
    assumes: Vec<(String, Prop)>,
    covers: Vec<(String, Prop)>,
    /// Hierarchy (C2): internal caller field (owner__field)
    /// -> callee method (owner__method), resolved exactly
    /// by inlining at the call site.
    binds: BTreeMap<String, String>,
    /// Forwarded top caller field -> callee method: these
    /// are the hierarchy's external interface.
    forwarded: BTreeMap<String, String>,
    /// Subcomponent instance names (field prefixes).
    instances: Vec<String>,
    /// Per-instance generic substitution (const/type params
    /// from the CompHandle type), applied while lowering
    /// that instance's method bodies.
    instance_substs: BTreeMap<String, Subst>,
}

pub struct Encoded {
    pub ts: TransitionSystem,
    pub invariant: Option<Prop>,
    pub props: Vec<(String, Prop)>,
    pub assumes: Vec<(String, Prop)>,
    pub covers: Vec<(String, Prop)>,
    /// Callee contracts parsed from `#[requires]`/`#[ensures]`
    /// attributes (C2), lowered to abstract-leaf predicates.
    pub contracts: Vec<Contract>,
    /// Caller-field call sites with argument expressions and
    /// attempt conditions, for contract composition (C2).
    pub caller_sites: Vec<CallerSite>,
    /// Per-external-action callee summaries (call-point
    /// snapshots, readiness formula) for contract discharge.
    pub methods: Vec<MethodSummary>,
    /// Derived schedule DAG + executed order (C4).
    pub schedule_dag: ScheduleDag,
}

/// One textual caller-field site (per family element when
/// the field is a family): the attempt condition under which
/// the call executes, the argument leaves passed, and the
/// environment inputs carrying downstream ok/return. In a
/// hierarchy encoding, bound sites are resolved exactly and
/// do not appear here; only environment sites do.
#[derive(Clone, Debug)]
pub struct CallerSite {
    /// Display name of the ONCE action containing the site
    /// (stable identity across schedule orders; `site`
    /// numbering itself is lowering-order dependent).
    pub action: String,
    pub field: String,
    pub site: usize,
    pub op: String,
    pub elem: Option<usize>,
    pub attempt: Expr,
    pub arg_name: String,
    pub arg_leaves: Vec<(String, Expr)>,
    pub ok_input: String,
    pub ret_inputs: Vec<(String, String, Sort)>,
}

/// One external callee action's summary for contract
/// discharge: readiness formula at the call point and
/// boundary-state snapshots immediately before/after the
/// body runs (SSA expressions over one tick).
#[derive(Clone, Debug)]
pub struct MethodSummary {
    pub name: String,
    pub base: String,
    pub family_idx: Option<usize>,
    pub called_input: String,
    pub arg_inputs: Vec<(String, Vec<(String, String)>)>,
    pub input_sorts: BTreeMap<String, Sort>,
    pub ret_exprs: Vec<(String, Expr)>,
    pub rdy: Expr,
    pub pre: BTreeMap<String, Expr>,
    pub post: BTreeMap<String, Expr>,
}

fn parse_vis_tokens(text: &str) -> Option<Vis> {
    if text.contains("bypass") {
        Some(Vis::Bypass)
    } else if text.contains("pipe") {
        Some(Vis::Pipe)
    } else {
        None
    }
}

/// Split `Outer<...>` type into (outer, type args, const args).
fn generic_parts(
    ty: &syn::Type,
) -> Option<(String, Vec<syn::Type>, Vec<syn::Expr>)> {
    if let syn::Type::Path(p) = ty {
        let seg = p.path.segments.last()?;
        let mut tys = Vec::new();
        let mut consts = Vec::new();
        if let syn::PathArguments::AngleBracketed(ab) = &seg.arguments {
            for arg in &ab.args {
                match arg {
                    syn::GenericArgument::Type(t) => {
                        tys.push(t.clone());
                        // `PendingBatch<T, MAX>`: syn parses
                        // the const parameter as a type path.
                        if let syn::Type::Path(tp) = t {
                            if tp.path.segments.len() == 1 {
                                let id = &tp.path.segments[0].ident;
                                let ids = id.to_string();
                                if ids.len() > 1
                                    && ids.chars().all(|c| {
                                        c.is_ascii_uppercase()
                                            || c.is_ascii_digit()
                                            || c == '_'
                                    })
                                {
                                    consts.push(syn::parse_quote!(#id));
                                }
                            }
                        }
                    }
                    syn::GenericArgument::Const(e) => consts.push(e.clone()),
                    _ => {}
                }
            }
        }
        return Some((seg.ident.to_string(), tys, consts));
    }
    None
}

fn parse_component(
    sources: &[&str],
    cfg: &EncodeConfig,
) -> EncResult<(Component, World)> {
    let mut world = World::default();
    let mut files = Vec::new();
    for src in sources {
        let file: syn::File =
            syn::parse_str(src).map_err(|e| format!("source parse: {e}"))?;
        collect_world(&file.items, &mut world);
        files.push(file);
    }
    // Hierarchy dispatch: a top with CompHandle fields is
    // flattened via its construct() bind graph (C2).
    for file in &files {
        for item in &file.items {
            if let syn::Item::Struct(st) = item {
                if st.ident == cfg.component {
                    let has_handles = match &st.fields {
                        syn::Fields::Named(named) => named
                            .named
                            .iter()
                            .any(|f| ty_text(&f.ty).contains("CompHandle")),
                        _ => false,
                    };
                    if has_handles {
                        let comp = parse_hierarchy(&files, &world, cfg)?;
                        return Ok((comp, world));
                    }
                }
            }
        }
    }
    let subst = Subst::default();
    let mut fields = None;
    let mut methods = Vec::new();
    let mut invariant = None;
    let mut props = Vec::new();
    let mut assumes = Vec::new();
    let mut covers = Vec::new();
    for file in &files {
        for item in &file.items {
            match item {
                syn::Item::Struct(s) if s.ident == cfg.component => {
                    for a in &s.attrs {
                        match attr_name(a).as_str() {
                            "invariant" => {
                                invariant = Some(crate::prop::parse_prop_attr(a)?);
                            }
                            "assert_prop" => {
                                props.push(crate::prop::parse_named_prop_attr(a)?)
                            }
                            "assume_prop" => {
                                assumes.push(crate::prop::parse_named_prop_attr(a)?)
                            }
                            "cover_prop" => {
                                covers.push(crate::prop::parse_named_prop_attr(a)?)
                            }
                            _ => {}
                        }
                    }
                    let mut fs = Vec::new();
                    if let syn::Fields::Named(named) = &s.fields {
                        for f in &named.named {
                            fs.push(parse_field(f, cfg, &subst, &world)?);
                        }
                    } else {
                        return err("component must have named fields");
                    }
                    fields = Some(fs);
                }
                syn::Item::Impl(imp) => {
                    let self_name = match &*imp.self_ty {
                        syn::Type::Path(p) => p
                            .path
                            .segments
                            .last()
                            .map(|s| s.ident.to_string())
                            .unwrap_or_default(),
                        _ => String::new(),
                    };
                    if self_name != cfg.component {
                        continue;
                    }
                    for it in &imp.items {
                        if let syn::ImplItem::Fn(m) = it {
                            methods.push(parse_method(m, cfg, &subst, &world)?);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let fields = fields.ok_or_else(|| format!("component {} not found", cfg.component))?;
    Ok((
        Component {
            fields,
            methods,
            invariant,
            props,
            assumes,
            covers,
            binds: BTreeMap::new(),
            forwarded: BTreeMap::new(),
            instances: Vec::new(),
            instance_substs: BTreeMap::new(),
        },
        world,
    ))
}


// ---------- hierarchy flattening (C2) ----------
//
// A wiring top (CompHandle subcomponent fields, caller
// fields bound in construct()) encodes by flattening: the
// merged component carries every subcomponent's fields and
// methods under an `instance__` prefix (renamed to
// `instance.` in the emitted transition system), internal
// caller sites inline the bound callee body at the call
// point under its derived readiness, and forwarded caller
// fields become the external interface. The schedule is
// derived over the union exactly as for one component:
// summary touches expand through bound caller calls, so
// vis edges order caller actions against callee readers.
// This is exact composition (no contract abstraction in
// the encoding); contracts compose at the proof level.

fn find_struct<'a>(
    files: &'a [syn::File],
    name: &str,
) -> Option<&'a syn::ItemStruct> {
    files.iter().flat_map(|f| &f.items).find_map(|item| match item {
        syn::Item::Struct(st) if st.ident == name => Some(st),
        _ => None,
    })
}

fn impl_methods<'a>(
    files: &'a [syn::File],
    name: &str,
) -> Vec<&'a syn::ImplItemFn> {
    let mut out = Vec::new();
    for file in files {
        for item in &file.items {
            if let syn::Item::Impl(imp) = item {
                let self_name = match &*imp.self_ty {
                    syn::Type::Path(p) => p
                        .path
                        .segments
                        .last()
                        .map(|s| s.ident.to_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                if self_name == name {
                    for it in &imp.items {
                        if let syn::ImplItem::Fn(m) = it {
                            out.push(m);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Token-level rename of `self.<name>` for names in `rename`
/// (fields + plain methods of one subcomponent). Token
/// rewriting handles macro bodies (assert!(self.x...))
/// uniformly; string literals are untouched.
fn rename_self_tokens(
    toks: proc_macro2::TokenStream,
    rename: &BTreeMap<String, String>,
) -> proc_macro2::TokenStream {
    let flat: Vec<proc_macro2::TokenTree> = toks.into_iter().collect();
    let mut out: Vec<proc_macro2::TokenTree> = Vec::new();
    let mut i = 0;
    while i < flat.len() {
        let is_self = matches!(&flat[i], proc_macro2::TokenTree::Ident(id) if id == "self");
        if is_self && i + 2 < flat.len() {
            let is_dot = matches!(&flat[i + 1], proc_macro2::TokenTree::Punct(p) if p.as_char() == '.');
            if is_dot {
                if let proc_macro2::TokenTree::Ident(id) = &flat[i + 2] {
                    if let Some(new) = rename.get(&id.to_string()) {
                        out.push(flat[i].clone());
                        out.push(flat[i + 1].clone());
                        out.push(proc_macro2::TokenTree::Ident(
                            proc_macro2::Ident::new(new, id.span()),
                        ));
                        i += 3;
                        continue;
                    }
                }
            }
        }
        match &flat[i] {
            proc_macro2::TokenTree::Group(g) => {
                out.push(proc_macro2::TokenTree::Group(proc_macro2::Group::new(
                    g.delimiter(),
                    rename_self_tokens(g.stream(), rename),
                )));
            }
            other => out.push(other.clone()),
        }
        i += 1;
    }
    out.into_iter().collect()
}

fn rename_block(
    block: &syn::Block,
    rename: &BTreeMap<String, String>,
) -> EncResult<syn::Block> {
    use quote::ToTokens;
    let toks = rename_self_tokens(block.to_token_stream(), rename);
    syn::parse2::<syn::Block>(toks)
        .map_err(|e| format!("hierarchy body rename reparse: {e}"))
}

fn rename_expr(
    e: &syn::Expr,
    rename: &BTreeMap<String, String>,
) -> EncResult<syn::Expr> {
    use quote::ToTokens;
    let toks = rename_self_tokens(e.to_token_stream(), rename);
    syn::parse2::<syn::Expr>(toks)
        .map_err(|e| format!("hierarchy expr rename reparse: {e}"))
}

/// Generic substitution for one subcomponent instance from
/// its CompHandle<...> inner type.
fn instance_subst(
    inner: &syn::Type,
    files: &[syn::File],
    cfg: &EncodeConfig,
    world: &World,
) -> EncResult<(String, Subst)> {
    let (type_name, _, _) = generic_parts(inner)
        .ok_or_else(|| format!("subcomponent handle type `{}`", ty_text(inner)))?;
    let st = find_struct(files, &type_name).ok_or_else(|| {
        format!(
            "subcomponent type {type_name} not in sources (named refusal)"
        )
    })?;
    let args: Vec<syn::GenericArgument> = match inner {
        syn::Type::Path(p) => match &p.path.segments.last().unwrap().arguments {
            syn::PathArguments::AngleBracketed(ab) => ab.args.iter().cloned().collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    let mut subst = Subst::default();
    for (i, param) in st.generics.params.iter().enumerate() {
        let Some(arg) = args.get(i) else { continue };
        match param {
            syn::GenericParam::Type(tp) => {
                if let syn::GenericArgument::Type(t) = arg {
                    subst.types.insert(
                        tp.ident.to_string(),
                        resolve_ty(t, cfg, &Subst::default(), world)?,
                    );
                }
            }
            syn::GenericParam::Const(cp) => {
                let v = match arg {
                    syn::GenericArgument::Const(e) => {
                        const_eval_int(e, cfg, &Subst::default(), world)?
                    }
                    syn::GenericArgument::Type(t) => {
                        // Named const argument parsed as type path.
                        let id = ty_text(t);
                        cfg.const_params.get(&id).copied().ok_or_else(|| {
                            format!("const generic argument {id} not in encode config (named refusal)")
                        })?
                    }
                    _ => {
                        return err(
                            "const generic argument form in subcomponent handle (named refusal)",
                        )
                    }
                };
                subst.consts.insert(cp.ident.to_string(), v);
            }
            syn::GenericParam::Lifetime(_) => {}
        }
    }
    Ok((type_name, subst))
}

/// One bind() call extracted from construct().
struct BindCall {
    caller_var: String,
    caller_field: String,
    target_var: String,
    method: String,
}

fn collect_binds(block: &syn::Block, out: &mut Vec<BindCall>) {
    fn walk_expr(e: &syn::Expr, out: &mut Vec<BindCall>) {
        match e {
            syn::Expr::Call(c) => {
                let fname = match &*c.func {
                    syn::Expr::Path(p) => p
                        .path
                        .segments
                        .last()
                        .map(|s| s.ident.to_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                if fname == "bind" && c.args.len() == 3 {
                    if let Some(b) = parse_bind(&c.args) {
                        out.push(b);
                    }
                }
                for a in &c.args {
                    walk_expr(a, out);
                }
            }
            syn::Expr::MethodCall(mc) => {
                walk_expr(&mc.receiver, out);
                for a in &mc.args {
                    walk_expr(a, out);
                }
            }
            syn::Expr::Block(b) => walk_block(&b.block, out),
            syn::Expr::If(i) => {
                walk_expr(&i.cond, out);
                walk_block(&i.then_branch, out);
                if let Some((_, els)) = &i.else_branch {
                    walk_expr(els, out);
                }
            }
            syn::Expr::Reference(r) => walk_expr(&r.expr, out),
            syn::Expr::Paren(p) => walk_expr(&p.expr, out),
            syn::Expr::Group(g) => walk_expr(&g.expr, out),
            _ => {}
        }
    }
    fn walk_block(block: &syn::Block, out: &mut Vec<BindCall>) {
        for stmt in &block.stmts {
            match stmt {
                syn::Stmt::Local(l) => {
                    if let Some(init) = &l.init {
                        walk_expr(&init.expr, out);
                    }
                }
                syn::Stmt::Expr(e, _) => walk_expr(e, out),
                _ => {}
            }
        }
    }
    walk_block(block, out);
}

fn parse_bind(
    args: &syn::punctuated::Punctuated<syn::Expr, syn::token::Comma>,
) -> Option<BindCall> {
    // &mut var.borrow_mut().field  (or &mut var.field)
    fn caller_place(e: &syn::Expr) -> Option<(String, String)> {
        match e {
            syn::Expr::Reference(r) => caller_place(&r.expr),
            syn::Expr::Field(f) => {
                let field = match &f.member {
                    syn::Member::Named(id) => id.to_string(),
                    _ => return None,
                };
                let var = match &*f.base {
                    syn::Expr::MethodCall(mc) => match &*mc.receiver {
                        syn::Expr::Path(p) => {
                            p.path.segments.last()?.ident.to_string()
                        }
                        _ => return None,
                    },
                    syn::Expr::Path(p) => {
                        p.path.segments.last()?.ident.to_string()
                    }
                    _ => return None,
                };
                Some((var, field))
            }
            syn::Expr::Paren(p) => caller_place(&p.expr),
            _ => None,
        }
    }
    let (caller_var, caller_field) = caller_place(&args[0])?;
    let target_var = match &args[1] {
        syn::Expr::Reference(r) => match &*r.expr {
            syn::Expr::Path(p) => p.path.segments.last()?.ident.to_string(),
            _ => return None,
        },
        syn::Expr::Path(p) => p.path.segments.last()?.ident.to_string(),
        _ => return None,
    };
    let method_path = match &args[2] {
        syn::Expr::Call(c) => match &*c.func {
            syn::Expr::Path(p) => p.clone(),
            _ => return None,
        },
        syn::Expr::Path(p) => p.clone(),
        _ => return None,
    };
    let raw = method_path
        .path
        .segments
        .last()?
        .ident
        .to_string();
    let method = raw.strip_suffix("_ref").unwrap_or(&raw).to_string();
    Some(BindCall {
        caller_var,
        caller_field,
        target_var,
        method,
    })
}

fn parse_hierarchy(
    files: &[syn::File],
    world: &World,
    cfg: &EncodeConfig,
) -> EncResult<Component> {
    let top = find_struct(files, &cfg.component)
        .ok_or_else(|| format!("component {} not found", cfg.component))?;
    let mut invariant = None;
    let mut props = Vec::new();
    let mut assumes = Vec::new();
    let mut covers = Vec::new();
    for a in &top.attrs {
        match attr_name(a).as_str() {
            "invariant" => invariant = Some(crate::prop::parse_prop_attr(a)?),
            "assert_prop" => props.push(crate::prop::parse_named_prop_attr(a)?),
            "assume_prop" => assumes.push(crate::prop::parse_named_prop_attr(a)?),
            "cover_prop" => covers.push(crate::prop::parse_named_prop_attr(a)?),
            _ => {}
        }
    }
    let named = match &top.fields {
        syn::Fields::Named(named) => named,
        _ => return err("component must have named fields"),
    };
    let mut fields: Vec<Field> = Vec::new();
    let mut instances: Vec<(String, syn::Type)> = Vec::new();
    for f in &named.named {
        let name = f.ident.as_ref().unwrap().to_string();
        if ty_text(&f.ty).contains("CompHandle") {
            let (outer, tys, _) = generic_parts(&f.ty)
                .ok_or_else(|| format!("field {name}: subcomponent handle type"))?;
            if outer != "CompHandle" {
                return err(format!(
                    "field {name}: expected CompHandle<T>, got {outer} (named refusal)"
                ));
            }
            let inner = tys
                .first()
                .ok_or_else(|| format!("field {name}: CompHandle without type"))?
                .clone();
            instances.push((name, inner));
        } else {
            fields.push(parse_field(f, cfg, &Subst::default(), world)?);
        }
    }
    // Top methods (once blocks, plain construct).
    let mut methods: Vec<Method> = Vec::new();
    for m in impl_methods(files, &cfg.component) {
        methods.push(parse_method(m, cfg, &Subst::default(), world)?);
    }
    // Subcomponents.
    let mut instance_substs: BTreeMap<String, Subst> = BTreeMap::new();
    for (inst, inner) in &instances {
        let (type_name, subst) = instance_subst(inner, files, cfg, world)?;
        instance_substs.insert(inst.clone(), subst.clone());
        let st = find_struct(files, &type_name).unwrap();
        for a in &st.attrs {
            if matches!(
                attr_name(a).as_str(),
                "invariant" | "assert_prop" | "assume_prop" | "cover_prop"
            ) {
                return err(format!(
                    "subcomponent {inst} ({type_name}): formal attribute on subcomponent in hierarchy (named refusal; state it on the top)"
                ));
            }
        }
        let sub_named = match &st.fields {
            syn::Fields::Named(named) => named,
            _ => return err("component must have named fields"),
        };
        let mut rename: BTreeMap<String, String> = BTreeMap::new();
        let mut sub_fields = Vec::new();
        for f in &sub_named.named {
            let fname = f.ident.as_ref().unwrap().to_string();
            if ty_text(&f.ty).contains("CompHandle") {
                return err(format!(
                    "subcomponent {inst} field {fname}: nested hierarchy (named refusal; one flattening level in C2)"
                ));
            }
            let mut field = parse_field(f, cfg, &subst, world)?;
            rename.insert(fname.clone(), format!("{inst}__{fname}"));
            field.name = format!("{inst}__{fname}");
            sub_fields.push(field);
        }
        let raw_methods = impl_methods(files, &type_name);
        for m in &raw_methods {
            let mname = m.sig.ident.to_string();
            rename.insert(mname.clone(), format!("{inst}__{mname}"));
        }
        for m in raw_methods {
            let mut method = parse_method(m, cfg, &subst, world)?;
            method.name = format!("{inst}__{}", method.name);
            method.block = rename_block(&method.block, &rename)?;
            if let Some(g) = &method.guard {
                method.guard = Some(rename_expr(g, &rename)?);
            }
            if let Some(e) = &method.requires {
                method.requires = Some(rename_expr(e, &rename)?);
            }
            if let Some(e) = &method.ensures {
                method.ensures = Some(rename_expr(e, &rename)?);
            }
            methods.push(method);
        }
        fields.extend(sub_fields);
    }
    // Bind graph from construct().
    let construct = impl_methods(files, &cfg.component)
        .into_iter()
        .find(|m| m.sig.ident == "construct")
        .ok_or_else(|| {
            format!(
                "hierarchy top {}: no construct() to parse the bind graph from (named refusal)",
                cfg.component
            )
        })?;
    // Variable -> instance mapping: cl_new positional args
    // map to handle fields in declaration order; a variable
    // named as the instance field maps to itself.
    let mut var_instance: BTreeMap<String, String> = BTreeMap::new();
    for (inst, _) in &instances {
        var_instance.insert(inst.clone(), inst.clone());
    }
    fn collect_cl_new(
        block: &syn::Block,
        instances: &[(String, syn::Type)],
        var_instance: &mut BTreeMap<String, String>,
        top_var: &mut Option<String>,
    ) {
        fn expr_var(e: &syn::Expr) -> Option<String> {
            match e {
                syn::Expr::Path(p) => {
                    p.path.segments.last().map(|s| s.ident.to_string())
                }
                syn::Expr::MethodCall(mc) => expr_var(&mc.receiver),
                syn::Expr::Reference(r) => expr_var(&r.expr),
                _ => None,
            }
        }
        fn walk(
            e: &syn::Expr,
            instances: &[(String, syn::Type)],
            var_instance: &mut BTreeMap<String, String>,
        ) {
            if let syn::Expr::Call(c) = e {
                let fname = match &*c.func {
                    syn::Expr::Path(p) => p
                        .path
                        .segments
                        .last()
                        .map(|s| s.ident.to_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                if fname == "cl_new" {
                    for (i, a) in c.args.iter().enumerate() {
                        if let (Some((inst, _)), Some(var)) =
                            (instances.get(i), expr_var(a))
                        {
                            var_instance.insert(var, inst.clone());
                        }
                    }
                }
                for a in &c.args {
                    walk(a, instances, var_instance);
                }
            } else if let syn::Expr::MethodCall(mc) = e {
                walk(&mc.receiver, instances, var_instance);
                for a in &mc.args {
                    walk(a, instances, var_instance);
                }
            }
        }
        for stmt in &block.stmts {
            if let syn::Stmt::Local(l) = stmt {
                if let Some(init) = &l.init {
                    walk(&init.expr, instances, var_instance);
                    // let top = sim.add...(cl_new(...))
                    let text = quote::ToTokens::to_token_stream(&init.expr)
                        .to_string();
                    if text.contains("cl_new") {
                        if let syn::Pat::Ident(p) = &l.pat {
                            *top_var = Some(p.ident.to_string());
                        }
                    }
                }
            } else if let syn::Stmt::Expr(e, _) = stmt {
                walk(e, instances, var_instance);
            }
        }
    }
    let mut top_var: Option<String> = None;
    collect_cl_new(&construct.block, &instances, &mut var_instance, &mut top_var);
    let mut bind_calls = Vec::new();
    collect_binds(&construct.block, &mut bind_calls);
    let mut binds: BTreeMap<String, String> = BTreeMap::new();
    let mut forwarded: BTreeMap<String, String> = BTreeMap::new();
    // A top caller field used by a top method is an internal
    // bound site (e.g. BufferValidReadyCL pv_deq/pr_enq in
    // ); a top caller field no top method touches is
    // the forwarded external interface.
    let top_method_text: String = methods
        .iter()
        .filter(|m| !m.name.contains("__"))
        .map(|m| {
            let guard = m
                .guard
                .as_ref()
                .map(|g| quote::ToTokens::to_token_stream(g).to_string())
                .unwrap_or_default();
            format!(
                "{} {}",
                guard,
                quote::ToTokens::to_token_stream(&m.block)
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    for b in bind_calls {
        let target_inst = var_instance.get(&b.target_var).ok_or_else(|| {
            format!(
                "bind target `{}` is not a subcomponent instance in {}::construct (named refusal)",
                b.target_var, cfg.component
            )
        })?;
        let callee_name = format!("{target_inst}__{}", b.method);
        let callee = methods
            .iter()
            .find(|m| m.name == callee_name && m.kind == MethodKind::Callee)
            .ok_or_else(|| {
                format!(
                    "bind to {}.{}: no such callee method (broken bind; named refusal)",
                    target_inst, b.method
                )
            })?;
        let is_top = top_var.as_deref() == Some(b.caller_var.as_str())
            || !var_instance.contains_key(&b.caller_var);
        let caller_field = if is_top {
            b.caller_field.clone()
        } else {
            format!("{}__{}", var_instance[&b.caller_var], b.caller_field)
        };
        let field = fields
            .iter()
            .find(|f| f.name == caller_field)
            .ok_or_else(|| {
                format!(
                    "bind caller field {caller_field} not found (broken bind; named refusal)"
                )
            })?;
        let (arg_ty, ret_ty, family) = match &field.kind {
            FieldKind::Caller { arg, ret, family } => (arg, ret, family),
            _ => {
                return err(format!(
                    "bind caller field {caller_field} is not a #[caller] field (broken bind; named refusal)"
                ))
            }
        };
        // Shape agreement: caller arg/ret vs callee arg/ret.
        let callee_arg = callee.args.first().map(|(_, t)| t);
        let arg_ok = match (callee_arg, arg_ty) {
            (None, Ty::Unit) => true,
            (Some(t), a) => t.describe() == a.describe(),
            _ => false,
        };
        if !arg_ok || callee.ret.describe() != ret_ty.describe() {
            return err(format!(
                "bind {caller_field} -> {callee_name}: argument/return shape mismatch (caller {} -> {}, callee {} -> {}; broken bind, named refusal)",
                arg_ty.describe(),
                ret_ty.describe(),
                callee_arg.map(|t| t.describe()).unwrap_or_else(|| "()".into()),
                callee.ret.describe()
            ));
        }
        if family.is_some() != callee.family {
            return err(format!(
                "bind {caller_field} -> {callee_name}: family mismatch (broken bind; named refusal)"
            ));
        }
        let internal_top = is_top
            && top_method_text.contains(&format!("self . {caller_field}"));
        let map = if is_top && !internal_top {
            &mut forwarded
        } else {
            &mut binds
        };
        if map.insert(caller_field.clone(), callee_name).is_some() {
            return err(format!(
                "caller field {caller_field} bound twice (named refusal)"
            ));
        }
    }
    Ok(Component {
        fields,
        methods,
        invariant,
        props,
        assumes,
        covers,
        binds,
        forwarded,
        instances: instances.iter().map(|(n, _)| n.clone()).collect(),
        instance_substs,
    })
}

fn parse_field(
    f: &syn::Field,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> EncResult<Field> {
    let name = f.ident.as_ref().unwrap().to_string();
    let mut class = "plain";
    let mut vis = None;
    let mut default = None;
    let mut uninit = false;
    let mut probe_rw = false;
    for a in &f.attrs {
        match attr_name(a).as_str() {
            "state" => {
                class = "state";
                if let syn::Meta::List(l) = &a.meta {
                    let toks: Vec<_> = l.tokens.clone().into_iter().collect();
                    let text: String = toks.iter().map(|t| t.to_string()).collect();
                    if text.contains("uninit") {
                        uninit = true;
                    }
                    if let Some(pos) = toks.iter().position(|t| {
                        matches!(t, proc_macro2::TokenTree::Punct(p) if p.as_char() == '=')
                    }) {
                        let rhs: proc_macro2::TokenStream =
                            toks[pos + 1..].iter().cloned().collect();
                        default = Some(
                            syn::parse2::<syn::Expr>(rhs)
                                .map_err(|e| format!("field {name} default: {e}"))?,
                        );
                    }
                }
            }
            "pending" => {
                class = "pending";
                if let syn::Meta::List(l) = &a.meta {
                    vis = parse_vis_tokens(&l.tokens.to_string());
                }
            }
            "next" => class = "next",
            "caller" => class = "caller",
            "probe" => {
                class = "probe";
                if let syn::Meta::List(l) = &a.meta {
                    // Bare `rw` flag token (force/release Q7);
                    // `rw` as a substring of layer/expr text must
                    // not count, so match whole ident tokens.
                    probe_rw = l.tokens.clone().into_iter().any(|t| {
                        matches!(&t, proc_macro2::TokenTree::Ident(i) if i == "rw")
                    });
                }
            }
            _ => {}
        }
    }
    let kind = match class {
        "state" => {
            // Poison detection: Poison<T> or [Poison<T>; N].
            let (poison, ty) = match &f.ty {
                syn::Type::Array(arr) => {
                    let (outer, _, _) = generic_parts(&arr.elem)
                        .unwrap_or_else(|| (String::new(), Vec::new(), Vec::new()));
                    if outer == "Poison" {
                        (true, resolve_ty(&f.ty, cfg, subst, world)?)
                    } else {
                        (false, resolve_ty(&f.ty, cfg, subst, world)?)
                    }
                }
                _ => {
                    let (outer, _, _) = generic_parts(&f.ty)
                        .unwrap_or_else(|| (String::new(), Vec::new(), Vec::new()));
                    (outer == "Poison", resolve_ty(&f.ty, cfg, subst, world)?)
                }
            };
            FieldKind::State { ty, poison }
        }
        "pending" => parse_pending_field(&name, &f.ty, vis, cfg, subst, world)?,
        "next" => {
            let (outer, tys, _) = generic_parts(&f.ty)
                .ok_or_else(|| format!("field {name}: next type"))?;
            if outer != "Next" {
                return err(format!("field {name}: expected Next<T>, got {outer}"));
            }
            let inner = tys.first().ok_or("Next without type argument")?;
            FieldKind::Next { ty: resolve_ty(inner, cfg, subst, world)? }
        }
        "caller" => parse_caller_field(&name, &f.ty, cfg, subst, world)?,
        "probe" => {
            let (outer, tys, _) = generic_parts(&f.ty)
                .ok_or_else(|| format!("field {name}: probe type"))?;
            if outer != "Probe" {
                return err(format!("field {name}: expected Probe<T>, got {outer}"));
            }
            let inner = tys.first().ok_or("Probe without type argument")?;
            FieldKind::Probe {
                ty: resolve_ty(inner, cfg, subst, world)?,
                rw: probe_rw,
            }
        }
        _ => {
            // Plain field: hierarchy handles refuse by name;
            // config-specialized values are supported.
            let text = ty_text(&f.ty);
            if text.contains("CompHandle") {
                return err(format!(
                    "field {name}: subcomponent handle (hierarchy/composition is C2; named refusal)"
                ));
            }
            if cfg.config_values.contains_key(&name) {
                FieldKind::Plain {
                    ty: Some(resolve_ty(&f.ty, cfg, subst, world)?),
                }
            } else {
                return err(format!(
                    "field {name}: plain field `{text}` without a config value (config-specialized shape; named refusal)"
                ));
            }
        }
    };
    Ok(Field { name, kind, default, uninit })
}

fn family_len(
    name: &str,
    cfg: &EncodeConfig,
    array_len: Option<usize>,
) -> EncResult<usize> {
    if let Some(n) = array_len {
        return Ok(n);
    }
    cfg.field_lens.get(name).copied().ok_or_else(|| {
        format!(
            "field {name}: Vec family length not in encode config (frozen length required; named refusal)"
        )
    })
}

fn parse_pending_field(
    name: &str,
    ty: &syn::Type,
    vis: Option<Vis>,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> EncResult<FieldKind> {
    // Vec<Pending<T>> / Vec<PendingBatch<T,N>> / [Pending<T>; N]
    let (inner_ty, family) = match ty {
        syn::Type::Array(arr) => {
            let len = const_eval_int(&arr.len, cfg, subst, world)? as usize;
            ((*arr.elem).clone(), Some(len))
        }
        _ => {
            let (outer, tys, _) = generic_parts(ty)
                .ok_or_else(|| format!("field {name}: pending type"))?;
            if outer == "Vec" {
                let inner = tys
                    .first()
                    .ok_or_else(|| format!("field {name}: Vec without element"))?
                    .clone();
                (inner, Some(family_len(name, cfg, None)?))
            } else {
                (ty.clone(), None)
            }
        }
    };
    let (outer, tys, consts) = generic_parts(&inner_ty)
        .ok_or_else(|| format!("field {name}: pending type"))?;
    match outer.as_str() {
        "Pending" => {
            let payload = match tys.first() {
                Some(t) => resolve_ty(t, cfg, subst, world)?,
                None => Ty::Unit,
            };
            Ok(FieldKind::Pending { payload, vis, family })
        }
        "PendingBatch" => {
            let payload = match tys.first() {
                Some(t) => resolve_ty(t, cfg, subst, world)?,
                None => Ty::Unit,
            };
            let cap_expr = consts
                .first()
                .ok_or_else(|| format!("field {name}: PendingBatch capacity"))?;
            let cap = const_eval_int(cap_expr, cfg, subst, world)?;
            if cap < 0 {
                return err(format!("field {name}: PendingBatch capacity negative"));
            }
            Ok(FieldKind::Batch { payload, cap: cap as usize, vis, family })
        }
        other => err(format!(
            "field {name}: expected Pending<T>/PendingBatch<T,N>, got {other} (named refusal)"
        )),
    }
}

fn contract_arg_ret(
    marker: &syn::Type,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> EncResult<(Ty, Ty)> {
    let segs: Vec<String> = match marker {
        syn::Type::Path(p) => p.path.segments.iter().map(|s| s.ident.to_string()).collect(),
        _ => return err("ContractCaller marker must be a type path (§3 API/impl)"),
    };
    let (_, marker_args, _) = generic_parts(marker).unwrap_or_default();
    let camel = |m: &str| -> String {
        m.split('_')
            .filter(|x| !x.is_empty())
            .map(|x| {
                let mut c = x.chars();
                match c.next() {
                    Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                    None => String::new(),
                }
            })
            .collect()
    };
    for (iname, (tparams, methods)) in &world.interfaces {
        for (mname, margs, mret) in methods {
            let flat = format!("{iname}{}", camel(mname));
            let last = segs.last().cloned().unwrap_or_default();
            if last != flat && !(segs.len() >= 2 && last == camel(mname)) {
                continue;
            }
            let mut sub = subst.clone();
            for (i, tp) in tparams.iter().enumerate() {
                if let Some(a) = marker_args.get(i) {
                    sub.types.insert(tp.clone(), resolve_ty(a, cfg, subst, world)?);
                }
            }
            let arg = match margs.len() {
                0 => Ty::Unit,
                1 => resolve_ty(&margs[0], cfg, &sub, world)?,
                _ => Ty::Tuple(
                    margs
                        .iter()
                        .map(|a| resolve_ty(a, cfg, &sub, world))
                        .collect::<EncResult<Vec<_>>>()?,
                ),
            };
            let ret = resolve_ty(mret, cfg, &sub, world)?;
            return Ok((arg, ret));
        }
    }
    err(format!(
        "ContractCaller marker `{}` does not resolve to a #[cl_interface] method in the source set (§3 API/impl)",
        segs.join("::")
    ))
}

fn parse_caller_field(
    name: &str,
    ty: &syn::Type,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> EncResult<FieldKind> {
    let (inner_ty, family) = match ty {
        syn::Type::Array(arr) => {
            let len = const_eval_int(&arr.len, cfg, subst, world)? as usize;
            ((*arr.elem).clone(), Some(len))
        }
        _ => {
            let (outer, tys, _) = generic_parts(ty)
                .ok_or_else(|| format!("field {name}: caller type"))?;
            if outer == "Vec" {
                let inner = tys
                    .first()
                    .ok_or_else(|| format!("field {name}: Vec without element"))?
                    .clone();
                (inner, Some(family_len(name, cfg, None)?))
            } else {
                (ty.clone(), None)
            }
        }
    };
    let (outer, tys, _) = generic_parts(&inner_ty)
        .ok_or_else(|| format!("field {name}: caller type"))?;
    if outer == "ContractCaller" {
        // Contract-typed caller (§3 API/impl): arg/ret from the
        // interface declaration; encodes as Caller<Arg, Ret>.
        let marker = tys
            .first()
            .ok_or_else(|| format!("field {name}: ContractCaller<Marker> needs a marker"))?;
        let (arg, ret) = contract_arg_ret(marker, cfg, subst, world)
            .map_err(|e| format!("field {name}: {e}"))?;
        return Ok(FieldKind::Caller { arg, ret, family });
    }
    if outer != "Caller" {
        return err(format!(
            "field {name}: expected Caller<A,R> or ContractCaller<Marker>, got {outer} (named refusal)"
        ));
    }
    let arg = match tys.first() {
        Some(t) => resolve_ty(t, cfg, subst, world)?,
        None => Ty::Unit,
    };
    let ret = match tys.get(1) {
        Some(t) => resolve_ty(t, cfg, subst, world)?,
        None => Ty::Unit,
    };
    Ok(FieldKind::Caller { arg, ret, family })
}

fn parse_method(
    m: &syn::ImplItemFn,
    cfg: &EncodeConfig,
    subst: &Subst,
    world: &World,
) -> EncResult<Method> {
    let mut kind = MethodKind::Plain;
    let mut requires = None;
    let mut ensures = None;
    let mut guard = None;
    let mut vis = None;
    let mut family = false;
    for a in &m.attrs {
        match attr_name(a).as_str() {
            "callee" => {
                kind = MethodKind::Callee;
                if let syn::Meta::List(l) = &a.meta {
                    let text = l.tokens.to_string();
                    if text.contains("family") {
                        family = true;
                    }
                    // vis = bypass|pipe (not inside guard expr)
                    if let Some(pos) = text.find("vis") {
                        vis = parse_vis_tokens(&text[pos..]);
                    }
                    let toks: Vec<_> = l.tokens.clone().into_iter().collect();
                    let mut i = 0;
                    while i + 1 < toks.len() {
                        if toks[i].to_string() == "rdy"
                            && matches!(&toks[i + 1], proc_macro2::TokenTree::Punct(p) if p.as_char() == '=')
                        {
                            let mut depth = 0i32;
                            let mut j = i + 2;
                            let mut expr_toks = Vec::new();
                            while j < toks.len() {
                                match &toks[j] {
                                    proc_macro2::TokenTree::Group(_) => {}
                                    proc_macro2::TokenTree::Punct(p) => {
                                        match p.as_char() {
                                            '(' | '[' => depth += 1,
                                            ')' | ']' => depth -= 1,
                                            ',' if depth == 0 => break,
                                            _ => {}
                                        }
                                    }
                                    _ => {}
                                }
                                expr_toks.push(toks[j].clone());
                                j += 1;
                            }
                            let ts: proc_macro2::TokenStream =
                                expr_toks.into_iter().collect();
                            guard = Some(syn::parse2::<syn::Expr>(ts).map_err(|e| {
                                format!("method {} guard: {e}", m.sig.ident)
                            })?);
                            break;
                        }
                        i += 1;
                    }
                }
            }
            "once" => kind = MethodKind::Once,
            "commit" => kind = MethodKind::Commit,
            "requires" | "ensures" => {
                let slot = if attr_name(a) == "requires" {
                    &mut requires
                } else {
                    &mut ensures
                };
                if slot.is_some() {
                    return err(format!(
                        "method {}: duplicate #[{}] contract attribute (named refusal)",
                        m.sig.ident,
                        attr_name(a)
                    ));
                }
                match &a.meta {
                    syn::Meta::List(l) => {
                        *slot = Some(syn::parse2::<syn::Expr>(l.tokens.clone()).map_err(
                            |e| {
                                format!(
                                    "method {} {} contract: {e}",
                                    m.sig.ident,
                                    attr_name(a)
                                )
                            },
                        )?);
                    }
                    _ => {
                        return err(format!(
                            "method {}: #[{}] needs a predicate (named refusal)",
                            m.sig.ident,
                            attr_name(a)
                        ))
                    }
                }
            }
            _ => {}
        }
    }
    let mut args = Vec::new();
    let mut family_param = None;
    let mut usable = true;
    for input in &m.sig.inputs {
        if let syn::FnArg::Typed(t) = input {
            let name = match &*t.pat {
                syn::Pat::Ident(p) => p.ident.to_string(),
                _ => return err(format!("method {}: arg pattern", m.sig.ident)),
            };
            if family && family_param.is_none() {
                family_param = Some(name);
                continue;
            }
            match resolve_ty(&t.ty, cfg, subst, world) {
                Ok(ty) => args.push((name, ty)),
                Err(e) => {
                    if kind == MethodKind::Plain {
                        usable = false;
                        args.push((name, Ty::Unit));
                    } else {
                        return Err(e);
                    }
                }
            }
        }
    }
    let ret = match &m.sig.output {
        syn::ReturnType::Default => Ty::Unit,
        syn::ReturnType::Type(_, ty) => match resolve_ty(ty, cfg, subst, world) {
            Ok(t) => t,
            Err(e) => {
                if kind == MethodKind::Plain {
                    usable = false;
                    Ty::Unit
                } else {
                    return Err(e);
                }
            }
        },
    };
    if (requires.is_some() || ensures.is_some()) && kind != MethodKind::Callee {
        return err(format!(
            "method {}: #[requires]/#[ensures] contracts apply to #[callee] methods only (named refusal)",
            m.sig.ident
        ));
    }
    Ok(Method {
        name: m.sig.ident.to_string(),
        kind,
        guard,
        vis,
        family,
        family_param,
        args,
        ret,
        block: m.block.clone(),
        requires,
        ensures,
        usable,
    })
}

// ---------- derived summaries, schedule, readiness ----------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Elem {
    Whole,
    Index(usize),
    Family,
    Dynamic,
}

impl Elem {
    fn overlaps(&self, other: &Elem) -> bool {
        match (self, other) {
            (Elem::Index(a), Elem::Index(b)) => a == b,
            _ => true,
        }
    }
    fn resolve(&self, family_idx: Option<usize>) -> Elem {
        match self {
            Elem::Family => family_idx.map(Elem::Index).unwrap_or(Elem::Whole),
            e => *e,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Set,
    Consume,
    PayloadWrite,
    ValidTest,
    Peek,
    ConsumedTest,
    ControlTest,
    NextWrite,
    NextRead,
    NextTake,
}

impl Op {
    fn name(&self) -> &'static str {
        match self {
            Op::Set => "set",
            Op::Consume => "consume",
            Op::PayloadWrite => "payload-write",
            Op::ValidTest => "valid-test",
            Op::Peek => "peek",
            Op::ConsumedTest => "consumed-test",
            Op::ControlTest => "len-test",
            Op::NextWrite => "next-write",
            Op::NextRead => "next-read",
            Op::NextTake => "next-take",
        }
    }
    fn observable(&self, other: Op, is_batch: bool) -> bool {
        use Op::*;
        match (*self, other) {
            (Set, _) | (_, Set) => true,
            (PayloadWrite, Peek) | (Peek, PayloadWrite) => true,
            (PayloadWrite, PayloadWrite) => true,
            (PayloadWrite, Consume) | (Consume, PayloadWrite) => true,
            (Consume, ConsumedTest) | (ConsumedTest, Consume) => true,
            (Consume, ControlTest) | (ControlTest, Consume) => true,
            (Consume, Peek) | (Peek, Consume) if is_batch => true,
            _ => false,
        }
    }
}

#[derive(Clone, Default)]
struct Summary {
    /// (field, elem, op) touches on pending/batch/next fields.
    touches: Vec<(String, Elem, Op)>,
    state_reads: BTreeSet<String>,
    state_writes: BTreeSet<String>,
}

impl Summary {
    fn add(&mut self, field: &str, elem: Elem, op: Op) {
        let t = (field.to_string(), elem, op);
        if !self.touches.contains(&t) {
            self.touches.push(t);
        }
    }
    fn extend(&mut self, other: &Summary) {
        for t in &other.touches {
            self.add(&t.0, t.1, t.2);
        }
        self.state_reads.extend(other.state_reads.iter().cloned());
        self.state_writes.extend(other.state_writes.iter().cloned());
    }
    fn resolved(&self, family_idx: Option<usize>) -> Summary {
        Summary {
            touches: self
                .touches
                .iter()
                .map(|(f, e, op)| (f.clone(), e.resolve(family_idx), *op))
                .collect(),
            state_reads: self.state_reads.clone(),
            state_writes: self.state_writes.clone(),
        }
    }
}

/// Syntactic summary scan. `param_field` maps a helper's
/// `&mut` parameter name to the component field it aliases.
struct Scanner<'a> {
    comp: &'a Component,
    world: &'a World,
    family_param: Option<String>,
    param_field: BTreeMap<String, String>,
    depth: usize,
}

impl<'a> Scanner<'a> {
    fn field_kind(&self, name: &str) -> Option<&'a FieldKind> {
        self.comp
            .fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| &f.kind)
    }

    /// Receiver place: (field, elem) for `self.f`, `self.f[i]`,
    /// or a helper parameter aliasing a field.
    fn place(&self, e: &syn::Expr) -> Option<(String, Elem)> {
        match e {
            syn::Expr::Field(f) => {
                if let syn::Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") {
                        if let syn::Member::Named(id) = &f.member {
                            return Some((id.to_string(), Elem::Whole));
                        }
                    }
                }
                None
            }
            syn::Expr::Index(ix) => {
                let (field, _) = self.place(&ix.expr)?;
                let elem = match &*ix.index {
                    syn::Expr::Lit(l) => match &l.lit {
                        syn::Lit::Int(i) => i
                            .base10_parse::<usize>()
                            .map(Elem::Index)
                            .unwrap_or(Elem::Dynamic),
                        _ => Elem::Dynamic,
                    },
                    syn::Expr::Path(p) => {
                        let id =
                            p.path.segments.last().unwrap().ident.to_string();
                        if Some(&id) == self.family_param.as_ref() {
                            Elem::Family
                        } else {
                            Elem::Dynamic
                        }
                    }
                    _ => Elem::Dynamic,
                };
                Some((field, elem))
            }
            syn::Expr::Path(p) => {
                let id = p.path.segments.last().unwrap().ident.to_string();
                self.param_field.get(&id).map(|f| (f.clone(), Elem::Whole))
            }
            syn::Expr::Paren(p) => self.place(&p.expr),
            syn::Expr::Group(g) => self.place(&g.expr),
            syn::Expr::Reference(r) => self.place(&r.expr),
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => {
                self.place(&u.expr)
            }
            _ => None,
        }
    }

    fn scan_block(&mut self, block: &syn::Block, sum: &mut Summary) {
        for stmt in &block.stmts {
            self.scan_stmt(stmt, sum);
        }
    }

    fn scan_stmt(&mut self, stmt: &syn::Stmt, sum: &mut Summary) {
        match stmt {
            syn::Stmt::Local(l) => {
                if let Some(init) = &l.init {
                    self.scan_expr(&init.expr, sum);
                    if let Some((_, div)) = &init.diverge {
                        self.scan_expr(div, sum);
                    }
                }
            }
            syn::Stmt::Expr(e, _) => self.scan_expr(e, sum),
            syn::Stmt::Macro(m) => {
                // assert!(...) as a statement: scan its
                // expression list (caller calls inside
                // assert! carry schedule touches).
                let e = syn::Expr::Macro(syn::ExprMacro {
                    attrs: Vec::new(),
                    mac: m.mac.clone(),
                });
                self.scan_expr(&e, sum);
            }
            _ => {}
        }
    }

    fn scan_expr(&mut self, e: &syn::Expr, sum: &mut Summary) {
        match e {
            syn::Expr::MethodCall(mc) => {
                let mname = mc.method.to_string();
                if let Some((field, elem)) = self.place(&mc.receiver) {
                    if let Some(kind) = self.field_kind(&field) {
                        let op = match kind {
                            FieldKind::Pending { .. } => match mname.as_str() {
                                "set" => Some(Op::Set),
                                "consume" | "try_consume" => Some(Op::Consume),
                                "peek" => Some(Op::Peek),
                                "peek_mut" => Some(Op::PayloadWrite),
                                "valid" => Some(Op::ValidTest),
                                "consumed" => Some(Op::ConsumedTest),
                                _ => None,
                            },
                            FieldKind::Batch { .. } => match mname.as_str() {
                                "push" => Some(Op::Set),
                                "drain" | "clear" => Some(Op::Consume),
                                "len" | "is_empty" | "is_full" | "capacity" => {
                                    Some(Op::ControlTest)
                                }
                                "as_slice" | "iter" => Some(Op::Peek),
                                _ => None,
                            },
                            FieldKind::Next { .. } => match mname.as_str() {
                                "set" => Some(Op::NextWrite),
                                "valid" | "peek" => Some(Op::NextRead),
                                "take" => Some(Op::NextTake),
                                _ => None,
                            },
                            FieldKind::State { .. } => {
                                if mname == "set" {
                                    sum.state_writes.insert(field.clone());
                                } else {
                                    sum.state_reads.insert(field.clone());
                                }
                                None
                            }
                            FieldKind::Caller { .. } => {
                                // Bound caller call (hierarchy):
                                // the action touches whatever the
                                // callee body touches, so vis
                                // edges order it correctly.
                                if self.depth < 8 {
                                    if let Some(callee_name) =
                                        self.comp.binds.get(&field).cloned()
                                    {
                                        if let Some(m) = self
                                            .comp
                                            .methods
                                            .iter()
                                            .find(|m| m.name == callee_name)
                                            .cloned()
                                        {
                                            self.depth += 1;
                                            if let Some(g) = &m.guard {
                                                let g = g.clone();
                                                self.scan_expr(&g, sum);
                                            }
                                            let block = m.block.clone();
                                            self.scan_block(&block, sum);
                                            self.depth -= 1;
                                        }
                                    }
                                }
                                None
                            }
                            _ => None,
                        };
                        if let Some(op) = op {
                            sum.add(&field, elem, op);
                        }
                    }
                } else if let syn::Expr::Field(f) = &*mc.receiver {
                    // self.plain_method(...) inlining for summary.
                    if let syn::Expr::Path(p) = &*f.base {
                        if p.path.is_ident("self") {
                            // receiver is a field; not a method
                        }
                    }
                }
                // self.method(...) plain-method summary expansion.
                if let syn::Expr::Path(p) = &*mc.receiver {
                    if p.path.is_ident("self") && self.depth < 8 {
                        if let Some(m) = self
                            .comp
                            .methods
                            .iter()
                            .find(|m| m.name == mname && m.kind == MethodKind::Plain && m.usable)
                        {
                            let block = m.block.clone();
                            self.depth += 1;
                            self.scan_block(&block, sum);
                            self.depth -= 1;
                        }
                    }
                }
                self.scan_expr(&mc.receiver, sum);
                for a in &mc.args {
                    self.scan_expr(a, sum);
                }
            }
            syn::Expr::Call(c) => {
                // Helper call: pure::f(&mut self.field, ...) charges
                // the helper's ops on its parameter to the field.
                let fname = match &*c.func {
                    syn::Expr::Path(p) => p
                        .path
                        .segments
                        .last()
                        .map(|s| s.ident.to_string()),
                    _ => None,
                };
                if let Some(fname) = fname {
                    if self.depth < 8 {
                        if let Some(fdef) = self.world.find_fn(&fname).cloned() {
                            let mut sub = Scanner {
                                comp: self.comp,
                                world: self.world,
                                family_param: self.family_param.clone(),
                                param_field: BTreeMap::new(),
                                depth: self.depth + 1,
                            };
                            for (i, a) in c.args.iter().enumerate() {
                                if let Some((field, _)) = self.place(a) {
                                    if let Some((pname, _)) = fdef.args.get(i) {
                                        sub.param_field
                                            .insert(pname.clone(), field);
                                    }
                                }
                            }
                            let mut hsum = Summary::default();
                            sub.scan_block(&fdef.block, &mut hsum);
                            sum.extend(&hsum);
                        }
                    }
                }
                for a in &c.args {
                    self.scan_expr(a, sum);
                }
            }
            syn::Expr::Field(f) => {
                if let Some((field, elem)) = self.place(e) {
                    match self.field_kind(&field) {
                        Some(FieldKind::State { .. }) => {
                            sum.state_reads.insert(field);
                        }
                        Some(FieldKind::Pending { .. })
                        | Some(FieldKind::Batch { .. }) => {
                            // Bare field reference (e.g. passed to
                            // helper): charged by the call scan.
                            let _ = elem;
                        }
                        _ => {}
                    }
                } else {
                    self.scan_expr(&f.base, sum);
                }
            }
            syn::Expr::Index(ix) => {
                if let Some((field, elem)) = self.place(e) {
                    match self.field_kind(&field) {
                        Some(FieldKind::Batch { .. }) => {
                            sum.add(&field, elem, Op::Peek);
                        }
                        Some(FieldKind::State { .. }) => {
                            sum.state_reads.insert(field);
                        }
                        _ => {}
                    }
                    self.scan_expr(&ix.index, sum);
                } else {
                    self.scan_expr(&ix.expr, sum);
                    self.scan_expr(&ix.index, sum);
                }
            }
            syn::Expr::Assign(a) => {
                if let Some((field, elem)) = self.place(&a.left) {
                    match self.field_kind(&field) {
                        Some(FieldKind::Pending { .. }) => {
                            sum.add(&field, elem, Op::Set)
                        }
                        Some(FieldKind::Next { .. }) => {
                            sum.add(&field, elem, Op::NextWrite)
                        }
                        Some(FieldKind::State { .. }) => {
                            sum.state_writes.insert(field);
                        }
                        _ => {}
                    }
                } else {
                    self.scan_expr(&a.left, sum);
                }
                self.scan_expr(&a.right, sum);
            }
            syn::Expr::Binary(b) => {
                // Compound assign to a state field is a write.
                let is_assign = matches!(
                    b.op,
                    syn::BinOp::AddAssign(_)
                        | syn::BinOp::SubAssign(_)
                        | syn::BinOp::MulAssign(_)
                        | syn::BinOp::BitAndAssign(_)
                        | syn::BinOp::BitOrAssign(_)
                        | syn::BinOp::BitXorAssign(_)
                        | syn::BinOp::ShlAssign(_)
                        | syn::BinOp::ShrAssign(_)
                );
                if is_assign {
                    if let Some((field, _)) = self.place(&b.left) {
                        if matches!(
                            self.field_kind(&field),
                            Some(FieldKind::State { .. })
                        ) {
                            sum.state_writes.insert(field);
                        }
                    }
                }
                self.scan_expr(&b.left, sum);
                self.scan_expr(&b.right, sum);
            }
            syn::Expr::If(i) => {
                self.scan_expr(&i.cond, sum);
                self.scan_block(&i.then_branch, sum);
                if let Some((_, els)) = &i.else_branch {
                    self.scan_expr(els, sum);
                }
            }
            syn::Expr::Match(m) => {
                self.scan_expr(&m.expr, sum);
                for arm in &m.arms {
                    if let Some((_, g)) = &arm.guard {
                        self.scan_expr(g, sum);
                    }
                    self.scan_expr(&arm.body, sum);
                }
            }
            syn::Expr::While(w) => {
                self.scan_expr(&w.cond, sum);
                self.scan_block(&w.body, sum);
            }
            syn::Expr::ForLoop(fl) => {
                self.scan_expr(&fl.expr, sum);
                self.scan_block(&fl.body, sum);
            }
            syn::Expr::Loop(l) => self.scan_block(&l.body, sum),
            syn::Expr::Block(b) => self.scan_block(&b.block, sum),
            syn::Expr::Paren(p) => self.scan_expr(&p.expr, sum),
            syn::Expr::Group(g) => self.scan_expr(&g.expr, sum),
            syn::Expr::Unary(u) => self.scan_expr(&u.expr, sum),
            syn::Expr::Cast(c) => self.scan_expr(&c.expr, sum),
            syn::Expr::Reference(r) => self.scan_expr(&r.expr, sum),
            syn::Expr::Return(r) => {
                if let Some(v) = &r.expr {
                    self.scan_expr(v, sum);
                }
            }
            syn::Expr::Tuple(t) => {
                for e in &t.elems {
                    self.scan_expr(e, sum);
                }
            }
            syn::Expr::Array(a) => {
                for e in &a.elems {
                    self.scan_expr(e, sum);
                }
            }
            syn::Expr::Repeat(r) => {
                self.scan_expr(&r.expr, sum);
                self.scan_expr(&r.len, sum);
            }
            syn::Expr::Struct(s) => {
                for f in &s.fields {
                    self.scan_expr(&f.expr, sum);
                }
                if let Some(rest) = &s.rest {
                    self.scan_expr(rest, sum);
                }
            }
            syn::Expr::Range(r) => {
                if let Some(a) = &r.start {
                    self.scan_expr(a, sum);
                }
                if let Some(b) = &r.end {
                    self.scan_expr(b, sum);
                }
            }
            syn::Expr::Let(l) => self.scan_expr(&l.expr, sum),
            syn::Expr::Macro(m) => {
                // assert!(expr, "msg") and friends: the token
                // stream is a comma-separated expression list,
                // not a single expression. Missing these
                // touches drops caller-call effects (e.g. a
                // redirect set inside assert!) from schedule
                // derivation.
                if let Ok(e) = syn::parse2::<syn::Expr>(m.mac.tokens.clone()) {
                    self.scan_expr(&e, sum);
                } else if let Ok(list) =
                    syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
                        .parse2(m.mac.tokens.clone())
                {
                    for e in &list {
                        self.scan_expr(e, sum);
                    }
                }
            }
            _ => {}
        }
    }
}

fn method_summary(
    comp: &Component,
    world: &World,
    m: &Method,
) -> Summary {
    let mut scanner = Scanner {
        comp,
        world,
        family_param: m.family_param.clone(),
        param_field: BTreeMap::new(),
        depth: 0,
    };
    let mut sum = Summary::default();
    if let Some(g) = &m.guard {
        scanner.scan_expr(g, &mut sum);
    }
    scanner.scan_block(&m.block, &mut sum);
    sum
}

/// Derived-`rdy` analysis for one callee (spec §3): which
/// set-writes need the slot-free conjunct, and per batch the
/// (initial pushes, segment-max pushes) capacity conjuncts.
#[derive(Default, Clone)]
struct RdyAnalysis {
    /// (field, elem) slot-free checks.
    slot_checks: Vec<(String, Elem)>,
    /// (field, elem, initial, segment_max) batch checks.
    batch_checks: Vec<(String, Elem, usize, usize)>,
}

fn guard_implies_valid(guard: &Option<syn::Expr>, field: &str) -> bool {
    // Syntactic: guard is a conjunction containing
    // `self.<field>.valid()` as a positive conjunct.
    fn conjuncts<'a>(e: &'a syn::Expr, out: &mut Vec<&'a syn::Expr>) {
        match e {
            syn::Expr::Binary(b) if matches!(b.op, syn::BinOp::And(_)) => {
                conjuncts(&b.left, out);
                conjuncts(&b.right, out);
            }
            syn::Expr::Paren(p) => conjuncts(&p.expr, out),
            other => out.push(other),
        }
    }
    let Some(g) = guard else { return false };
    let mut cs = Vec::new();
    conjuncts(g, &mut cs);
    cs.iter().any(|e| {
        let text = quote::ToTokens::to_token_stream(e).to_string();
        text.contains(&format!("self . {field} . valid"))
            || text.contains(&format!("self.{field}.valid"))
    })
}

/// Walk a callee body in program order tracking dominating
/// frees (try_consume / guard-backed consume / batch drain)
/// and set/push sites, mirroring the derive crate's analysis.
struct RdyWalk<'a> {
    comp: &'a Component,
    world: &'a World,
    family_param: Option<String>,
    param_field: BTreeMap<String, String>,
    guard: Option<syn::Expr>,
    depth: usize,
    /// Slots freed on every path so far (dominating).
    freed: BTreeSet<(String, Elem)>,
    /// Set sites not preceded by a dominating free.
    unguarded_sets: Vec<(String, Elem)>,
    /// Batch push counts: current segment and history.
    batch_initial: BTreeMap<(String, Elem), usize>,
    batch_segment: BTreeMap<(String, Elem), usize>,
    batch_segment_max: BTreeMap<(String, Elem), usize>,
    batch_drained: BTreeSet<(String, Elem)>,
}

impl<'a> RdyWalk<'a> {
    fn scanner(&self) -> Scanner<'a> {
        Scanner {
            comp: self.comp,
            world: self.world,
            family_param: self.family_param.clone(),
            param_field: self.param_field.clone(),
            depth: self.depth,
        }
    }
    fn is_batch(&self, field: &str) -> bool {
        matches!(
            self.comp.fields.iter().find(|f| f.name == field).map(|f| &f.kind),
            Some(FieldKind::Batch { .. })
        )
    }
    fn on_set(&mut self, field: &str, elem: Elem) {
        if self.is_batch(field) {
            let key = (field.to_string(), elem);
            if self.batch_drained.contains(&key) {
                let seg = self.batch_segment.entry(key.clone()).or_insert(0);
                *seg += 1;
                let cur = *seg;
                let mx = self.batch_segment_max.entry(key).or_insert(0);
                *mx = (*mx).max(cur);
            } else {
                *self.batch_initial.entry(key).or_insert(0) += 1;
            }
        } else if !self.freed.contains(&(field.to_string(), elem))
            && !self.freed.contains(&(field.to_string(), Elem::Whole))
        {
            let t = (field.to_string(), elem);
            if !self.unguarded_sets.contains(&t) {
                self.unguarded_sets.push(t);
            }
        }
    }
    fn on_free(&mut self, field: &str, elem: Elem, dominating: bool) {
        if !dominating {
            return;
        }
        if self.is_batch(field) {
            let key = (field.to_string(), elem);
            self.batch_drained.insert(key.clone());
            self.batch_segment.insert(key, 0);
        } else {
            self.freed.insert((field.to_string(), elem));
        }
    }

    fn walk_block(&mut self, block: &syn::Block, dominating: bool) {
        for stmt in &block.stmts {
            self.walk_stmt(stmt, dominating);
        }
    }
    fn walk_stmt(&mut self, stmt: &syn::Stmt, dominating: bool) {
        match stmt {
            syn::Stmt::Local(l) => {
                if let Some(init) = &l.init {
                    self.walk_expr(&init.expr, dominating);
                }
            }
            syn::Stmt::Expr(e, _) => self.walk_expr(e, dominating),
            _ => {}
        }
    }
    fn walk_expr(&mut self, e: &syn::Expr, dominating: bool) {
        match e {
            syn::Expr::MethodCall(mc) => {
                let mname = mc.method.to_string();
                let place = self.scanner().place(&mc.receiver);
                // Arguments first (program order).
                for a in &mc.args {
                    self.walk_expr(a, dominating);
                }
                if let Some((field, elem)) = place {
                    match mname.as_str() {
                        "set" => self.on_set(&field, elem),
                        "push" => self.on_set(&field, elem),
                        "try_consume" => self.on_free(&field, elem, dominating),
                        "consume" => {
                            if guard_implies_valid(&self.guard, &field) {
                                self.on_free(&field, elem, dominating);
                            }
                        }
                        "drain" | "clear" => {
                            self.on_free(&field, elem, dominating)
                        }
                        _ => {}
                    }
                } else if let syn::Expr::Path(p) = &*mc.receiver {
                    if p.path.is_ident("self") && self.depth < 8 {
                        if let Some(m) = self
                            .comp
                            .methods
                            .iter()
                            .find(|m| m.name == mname && m.kind == MethodKind::Plain && m.usable)
                            .cloned()
                        {
                            self.depth += 1;
                            self.walk_block(&m.block, dominating);
                            self.depth -= 1;
                        }
                    }
                }
            }
            syn::Expr::Call(c) => {
                for a in &c.args {
                    self.walk_expr(a, dominating);
                }
                let fname = match &*c.func {
                    syn::Expr::Path(p) => p
                        .path
                        .segments
                        .last()
                        .map(|s| s.ident.to_string()),
                    _ => None,
                };
                if let Some(fname) = fname {
                    if self.depth < 8 {
                        if let Some(fdef) = self.world.find_fn(&fname).cloned() {
                            let saved = self.param_field.clone();
                            for (i, a) in c.args.iter().enumerate() {
                                if let Some((field, _)) = self.scanner().place(a) {
                                    if let Some((pname, _)) = fdef.args.get(i) {
                                        self.param_field.insert(pname.clone(), field);
                                    }
                                }
                            }
                            self.depth += 1;
                            self.walk_block(&fdef.block, dominating);
                            self.depth -= 1;
                            self.param_field = saved;
                        }
                    }
                }
            }
            syn::Expr::Assign(a) => {
                self.walk_expr(&a.right, dominating);
                if let Some((field, elem)) = self.scanner().place(&a.left) {
                    if matches!(
                        self.comp
                            .fields
                            .iter()
                            .find(|f| f.name == field)
                            .map(|f| &f.kind),
                        Some(FieldKind::Pending { .. })
                    ) {
                        self.on_set(&field, elem);
                    }
                }
            }
            syn::Expr::If(i) => {
                self.walk_expr(&i.cond, dominating);
                self.walk_block(&i.then_branch, false);
                if let Some((_, els)) = &i.else_branch {
                    self.walk_expr(els, false);
                }
            }
            syn::Expr::Match(m) => {
                self.walk_expr(&m.expr, dominating);
                for arm in &m.arms {
                    self.walk_expr(&arm.body, false);
                }
            }
            syn::Expr::While(w) => {
                self.walk_expr(&w.cond, dominating);
                self.walk_block(&w.body, false);
            }
            syn::Expr::ForLoop(fl) => {
                // A drain in the for header executes once,
                // dominating the body and what follows.
                self.walk_expr(&fl.expr, dominating);
                self.walk_block(&fl.body, false);
            }
            syn::Expr::Loop(l) => self.walk_block(&l.body, false),
            syn::Expr::Block(b) => self.walk_block(&b.block, dominating),
            syn::Expr::Binary(b) => {
                self.walk_expr(&b.left, dominating);
                // Short-circuit RHS does not dominate.
                let rhs_dom = dominating
                    && !matches!(b.op, syn::BinOp::And(_) | syn::BinOp::Or(_));
                self.walk_expr(&b.right, rhs_dom);
            }
            syn::Expr::Paren(p) => self.walk_expr(&p.expr, dominating),
            syn::Expr::Group(g) => self.walk_expr(&g.expr, dominating),
            syn::Expr::Unary(u) => self.walk_expr(&u.expr, dominating),
            syn::Expr::Cast(c) => self.walk_expr(&c.expr, dominating),
            syn::Expr::Reference(r) => self.walk_expr(&r.expr, dominating),
            syn::Expr::Index(ix) => {
                self.walk_expr(&ix.expr, dominating);
                self.walk_expr(&ix.index, dominating);
            }
            syn::Expr::Field(f) => self.walk_expr(&f.base, dominating),
            syn::Expr::Return(r) => {
                if let Some(v) = &r.expr {
                    self.walk_expr(v, dominating);
                }
            }
            syn::Expr::Tuple(t) => {
                for e in &t.elems {
                    self.walk_expr(e, dominating);
                }
            }
            syn::Expr::Struct(s) => {
                for f in &s.fields {
                    self.walk_expr(&f.expr, dominating);
                }
            }
            syn::Expr::Array(a) => {
                for e in &a.elems {
                    self.walk_expr(e, dominating);
                }
            }
            syn::Expr::Macro(m) => {
                if let Ok(e) = syn::parse2::<syn::Expr>(m.mac.tokens.clone()) {
                    self.walk_expr(&e, dominating);
                }
            }
            _ => {}
        }
    }
}

fn rdy_analysis(comp: &Component, world: &World, m: &Method) -> RdyAnalysis {
    let mut walk = RdyWalk {
        comp,
        world,
        family_param: m.family_param.clone(),
        param_field: BTreeMap::new(),
        guard: m.guard.clone(),
        depth: 0,
        freed: BTreeSet::new(),
        unguarded_sets: Vec::new(),
        batch_initial: BTreeMap::new(),
        batch_segment: BTreeMap::new(),
        batch_segment_max: BTreeMap::new(),
        batch_drained: BTreeSet::new(),
    };
    walk.walk_block(&m.block, true);
    let mut out = RdyAnalysis {
        slot_checks: walk.unguarded_sets.clone(),
        batch_checks: Vec::new(),
    };
    let mut keys: BTreeSet<(String, Elem)> = BTreeSet::new();
    keys.extend(walk.batch_initial.keys().cloned());
    keys.extend(walk.batch_segment_max.keys().cloned());
    for (field, elem) in keys {
        let initial = walk
            .batch_initial
            .get(&(field.clone(), elem))
            .copied()
            .unwrap_or(0);
        let segment_max = walk
            .batch_segment_max
            .get(&(field.clone(), elem))
            .copied()
            .unwrap_or(0);
        out.batch_checks.push((field, elem, initial, segment_max));
    }
    out
}

// ---------- lowering ----------

struct Lower<'a> {
    comp: &'a Component,
    world: &'a World,
    cfg: &'a EncodeConfig,
    env: Env,
    constraints: Vec<Expr>,
    obligations: BTreeMap<String, Vec<Expr>>,
    shapes: BTreeSet<String>,
    inputs: Vec<Var>,
    input_names: BTreeSet<String>,
    /// Local variable types, keyed by mangled name.
    local_tys: BTreeMap<String, Ty>,
    /// Known-constant locals (mangled name -> value).
    concrete: BTreeMap<String, (i128, Expr)>,
    /// Mangled names of helper/plain-method parameters: their
    /// concrete values hold on every path through the body.
    params: BTreeSet<String>,
    /// Reference aliases: mangled local -> env leaf prefix.
    aliases: BTreeMap<String, String>,
    /// Local-name mangling prefix (helper inlining).
    prefix: String,
    subst: Subst,
    returned: Expr,
    ret_val: Option<Val>,
    ret_ty: Ty,
    loop_flags: Vec<(Expr, Expr)>, // (break, continue) taken conds
    caller_sites: BTreeMap<String, usize>,
    caller_site_records: Vec<CallerSite>,
    current_action: String,
    call_counter: usize,
    helper_depth: usize,
    oblig_prefix: String,
    suppress_obligations: bool,
    in_guard: bool,
}

impl<'a> Lower<'a> {
    fn shape(&mut self, s: &str) {
        self.shapes.insert(s.to_string());
    }

    fn oblig(&mut self, class: &str, cond: &Expr, violation: Expr) {
        if self.suppress_obligations {
            return;
        }
        let bad = Expr::and(vec![cond.clone(), violation]);
        if matches!(bad, Expr::Bool(false)) {
            return;
        }
        let name = format!("{}{}", self.oblig_prefix, class);
        self.obligations.entry(name).or_default().push(bad);
    }

    fn field(&self, name: &str) -> EncResult<&'a Field> {
        self.comp
            .fields
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| format!("unknown field {name}"))
    }

    fn mangle(&self, name: &str) -> String {
        format!("{}{}", self.prefix, name)
    }

    fn add_input(&mut self, name: String, sort: Sort) -> Expr {
        if self.input_names.insert(name.clone()) {
            self.inputs.push(Var { name: name.clone(), sort });
        }
        Expr::var(name, sort)
    }

    /// Read all leaves of a value stored at env prefix `base`
    /// (leaf keys are `base` + suffix; scalar suffix is "").
    fn read_leaves(&self, base: &str, ty: &Ty) -> Val {
        let mut spec = Vec::new();
        ty.leaves(&mut spec);
        let leaves = spec
            .into_iter()
            .map(|(suffix, _)| {
                let key = format!("{base}{suffix}");
                let e = self.env.read(&key);
                (suffix, e)
            })
            .collect();
        Val { ty: ty.clone(), leaves }
    }

    fn write_leaves(&mut self, base: &str, val: &Val, cond: &Expr) {
        for (suffix, e) in &val.leaves {
            let key = format!("{base}{suffix}");
            if self.env.cur.contains_key(&key) {
                let sort = self.env.read(&key).sort();
                self.env.assign_if(&key, cond.clone(), coerce(e.clone(), sort));
            } else {
                self.env.assign(&key, e.clone());
            }
        }
    }

    fn define_local(&mut self, name: &str, val: Val, cond: &Expr) {
        let mangled = self.mangle(name);
        self.local_tys.insert(mangled.clone(), val.ty.clone());
        self.set_concrete(&mangled, &val, cond);
        self.write_leaves(&mangled, &val, cond);
    }

    fn read_local(&self, name: &str) -> Option<Val> {
        let mangled = self.mangle(name);
        let ty = self.local_tys.get(&mangled)?;
        Some(self.read_leaves(&mangled, ty))
    }

    // ----- field value access -----

    fn slot_prefix(&self, field: &str, elem: Option<usize>) -> String {
        match elem {
            Some(i) => format!("{field}[{i}]"),
            None => field.to_string(),
        }
    }

    fn family_len_of(&self, field: &Field) -> Option<usize> {
        match &field.kind {
            FieldKind::Pending { family, .. }
            | FieldKind::Batch { family, .. }
            | FieldKind::Caller { family, .. } => *family,
            _ => None,
        }
    }

    /// Resolve a field index expression to (elem, index expr).
    /// Concrete index -> Some(i); dynamic -> None + expr.
    fn index_elem(
        &mut self,
        idx: &syn::Expr,
        cond: &Expr,
    ) -> EncResult<(Option<usize>, Expr)> {
        if let Ok(v) = const_eval_int(idx, self.cfg, &self.subst, self.world) {
            if v >= 0 {
                return Ok((Some(v as usize), Expr::bv(v as u128, 64)));
            }
        }
        // Local concrete?
        if let syn::Expr::Path(p) = idx {
            let id = p.path.segments.last().unwrap().ident.to_string();
            if let Some(v) = self.concrete_get(&self.mangle(&id), cond) {
                if v >= 0 {
                    return Ok((Some(v as usize), Expr::bv(v as u128, 64)));
                }
            }
        }
        let v = self.expr(idx, cond)?;
        Ok((None, coerce(v.expr(), Sort::Bv(64))))
    }

    /// Mux a per-element boolean/expr over a family by index.
    fn mux_elems(&self, idx: &Expr, elems: Vec<Expr>) -> Expr {
        let mut acc = elems.last().cloned().unwrap_or(Expr::Bool(false));
        for (i, e) in elems.iter().enumerate().rev().skip(1) {
            let c = Expr::eq(idx.clone(), Expr::bv(i as u128, 64));
            acc = Expr::ite(c, e.clone(), acc);
        }
        acc
    }

    fn slot_valid(&self, field: &str, elem: Option<usize>, idx: Option<&Expr>) -> Expr {
        match (elem, idx) {
            (Some(i), _) => self.env.read(&format!("{field}[{i}].valid")),
            (None, Some(ix)) => {
                let len = self.family_len_of(self.field(field).unwrap()).unwrap_or(1);
                let elems: Vec<Expr> = (0..len)
                    .map(|i| self.env.read(&format!("{field}[{i}].valid")))
                    .collect();
                self.mux_elems(ix, elems)
            }
            _ => self.env.read(&format!("{field}.valid")),
        }
    }

    fn slot_consumed(
        &self,
        field: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
    ) -> Expr {
        match (elem, idx) {
            (Some(i), _) => self.env.read(&format!("{field}[{i}].consumed")),
            (None, Some(ix)) => {
                let len = self.family_len_of(self.field(field).unwrap()).unwrap_or(1);
                let elems: Vec<Expr> = (0..len)
                    .map(|i| self.env.read(&format!("{field}[{i}].consumed")))
                    .collect();
                self.mux_elems(ix, elems)
            }
            _ => self.env.read(&format!("{field}.consumed")),
        }
    }

    fn slot_payload(
        &self,
        field: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
        payload_ty: &Ty,
    ) -> Val {
        match (elem, idx) {
            (Some(i), _) => {
                self.read_leaves(&format!("{field}[{i}].payload"), payload_ty)
            }
            (None, Some(ix)) => {
                let len = self.family_len_of(self.field(field).unwrap()).unwrap_or(1);
                let mut spec = Vec::new();
                payload_ty.leaves(&mut spec);
                let leaves = spec
                    .into_iter()
                    .map(|(suffix, _)| {
                        let elems: Vec<Expr> = (0..len)
                            .map(|i| {
                                self.env
                                    .read(&format!("{field}[{i}].payload{suffix}"))
                            })
                            .collect();
                        (suffix, self.mux_elems(ix, elems))
                    })
                    .collect();
                Val { ty: payload_ty.clone(), leaves }
            }
            _ => self.read_leaves(&format!("{field}.payload"), payload_ty),
        }
    }

    /// Apply a slot operation to one concrete element (or the
    /// single slot). `elem_cond` gates dynamic-index writes.
    fn slot_op(
        &mut self,
        field: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
        op: &str,
        arg: Option<Val>,
        cond: &Expr,
    ) -> EncResult<Val> {
        let f = self.field(field)?.clone();
        let payload_ty = match &f.kind {
            FieldKind::Pending { payload, .. } => payload.clone(),
            _ => return err(format!("field {field} is not a pending slot")),
        };
        if self.family_len_of(&f).is_some() {
            self.shape("pending-slot-family");
        } else {
            self.shape("pending-slot");
        }
        match op {
            "valid" => {
                self.shape("slot-valid-test");
                Ok(Val::bool_v(self.slot_valid(field, elem, idx)))
            }
            "consumed" => {
                self.shape("slot-consumed-test");
                Ok(Val::bool_v(self.slot_consumed(field, elem, idx)))
            }
            "peek" | "peek_mut" => {
                self.shape(if op == "peek" { "slot-peek" } else { "slot-peek-mut" });
                let valid = self.slot_valid(field, elem, idx);
                self.oblig("slot-lifecycle", cond, valid.clone().not());
                if op == "peek_mut" {
                    let consumed = self.slot_consumed(field, elem, idx);
                    self.oblig("slot-lifecycle", cond, consumed);
                }
                Ok(self.slot_payload(field, elem, idx, &payload_ty))
            }
            "consume" | "try_consume" => {
                self.shape(if op == "consume" {
                    "slot-consume"
                } else {
                    "slot-try-consume"
                });
                let valid = self.slot_valid(field, elem, idx);
                let consumed = self.slot_consumed(field, elem, idx);
                if op == "consume" {
                    self.oblig(
                        "slot-lifecycle",
                        cond,
                        Expr::or(vec![valid.clone().not(), consumed.clone()]),
                    );
                } else {
                    // try_consume on consumed-but-valid faults.
                    self.oblig(
                        "slot-lifecycle",
                        cond,
                        Expr::and(vec![valid.clone(), consumed.clone()]),
                    );
                }
                let payload = self.slot_payload(field, elem, idx, &payload_ty);
                // consumed := true where executed (and, for
                // try_consume, where valid).
                let elems: Vec<Option<usize>> = match (elem, idx) {
                    (Some(i), _) => vec![Some(i)],
                    (None, Some(_)) => {
                        let len = self.family_len_of(&f).unwrap_or(1);
                        (0..len).map(Some).collect()
                    }
                    _ => vec![None],
                };
                for e in elems {
                    let mut c = cond.clone();
                    if let (None, Some(ix)) = (elem, idx) {
                        c = Expr::and(vec![
                            c,
                            Expr::eq(
                                ix.clone(),
                                Expr::bv(e.unwrap_or(0) as u128, 64),
                            ),
                        ]);
                    }
                    if op == "try_consume" {
                        let v = self.slot_valid(field, e, None);
                        c = Expr::and(vec![c, v]);
                    }
                    let prefix = self.slot_prefix(field, e);
                    self.env.assign_if(
                        &format!("{prefix}.consumed"),
                        c,
                        Expr::Bool(true),
                    );
                }
                if op == "try_consume" {
                    let mut leaves = BTreeMap::new();
                    leaves.insert(".is_some".to_string(), valid);
                    payload.with_prefix(".value", &mut leaves);
                    Ok(Val {
                        ty: Ty::Option(Box::new(payload_ty)),
                        leaves,
                    })
                } else {
                    Ok(payload)
                }
            }
            "set" => {
                self.shape("slot-set");
                let valid = self.slot_valid(field, elem, idx);
                let consumed = self.slot_consumed(field, elem, idx);
                self.oblig(
                    "slot-lifecycle",
                    cond,
                    Expr::and(vec![valid, consumed.not()]),
                );
                let elems: Vec<Option<usize>> = match (elem, idx) {
                    (Some(i), _) => vec![Some(i)],
                    (None, Some(_)) => {
                        let len = self.family_len_of(&f).unwrap_or(1);
                        (0..len).map(Some).collect()
                    }
                    _ => vec![None],
                };
                for e in elems {
                    let mut c = cond.clone();
                    if let (None, Some(ix)) = (elem, idx) {
                        c = Expr::and(vec![
                            c,
                            Expr::eq(
                                ix.clone(),
                                Expr::bv(e.unwrap_or(0) as u128, 64),
                            ),
                        ]);
                    }
                    let prefix = self.slot_prefix(field, e);
                    self.env.assign_if(
                        &format!("{prefix}.valid"),
                        c.clone(),
                        Expr::Bool(true),
                    );
                    self.env.assign_if(
                        &format!("{prefix}.consumed"),
                        c.clone(),
                        Expr::Bool(false),
                    );
                    if let Some(v) = &arg {
                        self.write_leaves(&format!("{prefix}.payload"), v, &c);
                    }
                }
                Ok(Val::unit())
            }
            other => err(format!(
                "pending slot method {other} outside formal subset (named refusal)"
            )),
        }
    }

    fn batch_len(&self, field: &str, elem: Option<usize>, idx: Option<&Expr>) -> Expr {
        match (elem, idx) {
            (Some(i), _) => self.env.read(&format!("{field}[{i}].len")),
            (None, Some(ix)) => {
                let len = self.family_len_of(self.field(field).unwrap()).unwrap_or(1);
                let elems: Vec<Expr> = (0..len)
                    .map(|i| self.env.read(&format!("{field}[{i}].len")))
                    .collect();
                self.mux_elems(ix, elems)
            }
            _ => self.env.read(&format!("{field}.len")),
        }
    }

    fn batch_op(
        &mut self,
        field: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
        op: &str,
        arg: Option<Val>,
        cond: &Expr,
    ) -> EncResult<Val> {
        let f = self.field(field)?.clone();
        let (payload_ty, cap) = match &f.kind {
            FieldKind::Batch { payload, cap, .. } => (payload.clone(), *cap),
            _ => return err(format!("field {field} is not a PendingBatch")),
        };
        self.shape("pending-batch");
        let len = self.batch_len(field, elem, idx);
        match op {
            "len" => {
                self.shape("batch-len");
                // Occupancy is Int; the Rust type is usize.
                Ok(Val::scalar(
                    Ty::Int { width: 64, signed: false, bits: false },
                    int_to_bv_bounded(&len, cap, 64),
                ))
            }
            "is_empty" => {
                self.shape("batch-len");
                Ok(Val::bool_v(Expr::eq(len, Expr::int(0))))
            }
            "is_full" => {
                self.shape("batch-len");
                Ok(Val::bool_v(Expr::uge(len, Expr::int(cap as i128))))
            }
            "capacity" => Ok(Val::scalar(
                Ty::Int { width: 64, signed: false, bits: false },
                Expr::bv(cap as u128, 64),
            )),
            "push" => {
                self.shape("batch-push");
                self.oblig(
                    "batch-full",
                    cond,
                    Expr::uge(len.clone(), Expr::int(cap as i128)),
                );
                let elems: Vec<Option<usize>> = match (elem, idx) {
                    (Some(i), _) => vec![Some(i)],
                    (None, Some(_)) => {
                        let flen = self.family_len_of(&f).unwrap_or(1);
                        (0..flen).map(Some).collect()
                    }
                    _ => vec![None],
                };
                for e in elems {
                    let mut c = cond.clone();
                    if let (None, Some(ix)) = (elem, idx) {
                        c = Expr::and(vec![
                            c,
                            Expr::eq(
                                ix.clone(),
                                Expr::bv(e.unwrap_or(0) as u128, 64),
                            ),
                        ]);
                    }
                    let prefix = self.slot_prefix(field, e);
                    let cur_len = self.env.read(&format!("{prefix}.len"));
                    if let Some(v) = &arg {
                        for j in 0..cap {
                            let cj = Expr::and(vec![
                                c.clone(),
                                Expr::eq(cur_len.clone(), Expr::int(j as i128)),
                            ]);
                            self.write_leaves(
                                &format!("{prefix}.entry[{j}]"),
                                v,
                                &cj,
                            );
                        }
                    }
                    self.env.assign_if(
                        &format!("{prefix}.len"),
                        c,
                        Expr::add(cur_len, Expr::int(1)),
                    );
                }
                Ok(Val::unit())
            }
            "drain" | "clear" | "as_slice" => {
                self.shape(match op {
                    "drain" => "batch-drain",
                    "clear" => "batch-clear",
                    _ => "batch-as-slice",
                });
                // Snapshot entries + length; drain/clear empty.
                let mut leaves = BTreeMap::new();
                leaves.insert(".len".to_string(), len.clone());
                if op != "clear" {
                    for j in 0..cap {
                        let entry = self.batch_entry(field, elem, idx, j, &payload_ty);
                        entry.with_prefix(&format!("[{j}]"), &mut leaves);
                    }
                }
                let elems: Vec<Option<usize>> = match (elem, idx) {
                    (Some(i), _) => vec![Some(i)],
                    (None, Some(_)) => {
                        let flen = self.family_len_of(&f).unwrap_or(1);
                        (0..flen).map(Some).collect()
                    }
                    _ => vec![None],
                };
                if op != "as_slice" {
                    for e in elems {
                        let mut c = cond.clone();
                        if let (None, Some(ix)) = (elem, idx) {
                            c = Expr::and(vec![
                                c,
                                Expr::eq(
                                    ix.clone(),
                                    Expr::bv(e.unwrap_or(0) as u128, 64),
                                ),
                            ]);
                        }
                        let prefix = self.slot_prefix(field, e);
                        self.env
                            .assign_if(&format!("{prefix}.len"), c, Expr::int(0));
                    }
                }
                Ok(Val {
                    ty: Ty::Array(Box::new(payload_ty), cap),
                    leaves,
                })
            }
            other => err(format!(
                "PendingBatch method {other} outside formal subset (named refusal)"
            )),
        }
    }

    fn batch_entry(
        &self,
        field: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
        j: usize,
        payload_ty: &Ty,
    ) -> Val {
        match (elem, idx) {
            (Some(i), _) => {
                self.read_leaves(&format!("{field}[{i}].entry[{j}]"), payload_ty)
            }
            (None, Some(ix)) => {
                let len = self.family_len_of(self.field(field).unwrap()).unwrap_or(1);
                let mut spec = Vec::new();
                payload_ty.leaves(&mut spec);
                let leaves = spec
                    .into_iter()
                    .map(|(suffix, _)| {
                        let elems: Vec<Expr> = (0..len)
                            .map(|i| {
                                self.env.read(&format!(
                                    "{field}[{i}].entry[{j}]{suffix}"
                                ))
                            })
                            .collect();
                        (suffix, self.mux_elems(ix, elems))
                    })
                    .collect();
                Val { ty: payload_ty.clone(), leaves }
            }
            _ => self.read_leaves(&format!("{field}.entry[{j}]"), payload_ty),
        }
    }

    fn next_op(
        &mut self,
        field: &str,
        op: &str,
        arg: Option<Val>,
        cond: &Expr,
    ) -> EncResult<Val> {
        let f = self.field(field)?.clone();
        let ty = match &f.kind {
            FieldKind::Next { ty } => ty.clone(),
            _ => return err(format!("field {field} is not a #[next] field")),
        };
        match op {
            "valid" => {
                self.shape("next-valid-test");
                Ok(Val::bool_v(self.env.read(&format!("{field}.valid"))))
            }
            "peek" | "take" => {
                self.shape(if op == "peek" { "next-peek" } else { "next-take" });
                let valid = self.env.read(&format!("{field}.valid"));
                self.oblig("next-invalid", cond, valid.not());
                let v = self.read_leaves(&format!("{field}.value"), &ty);
                if op == "take" {
                    self.env.assign_if(
                        &format!("{field}.valid"),
                        cond.clone(),
                        Expr::Bool(false),
                    );
                }
                Ok(v)
            }
            "set" => {
                self.shape("next-set");
                if let Some(v) = &arg {
                    self.write_leaves(&format!("{field}.value"), v, cond);
                }
                self.env.assign_if(
                    &format!("{field}.valid"),
                    cond.clone(),
                    Expr::Bool(true),
                );
                Ok(Val::unit())
            }
            other => err(format!(
                "next method {other} outside formal subset (named refusal)"
            )),
        }
    }


    /// Derived readiness legality of one callee at the
    /// current schedule point: guard + slot-free checks +
    /// batch capacity checks. Shared by external callee
    /// actions and bound caller inlining.
    fn callee_legality(
        &mut self,
        m: &Method,
        family_idx: Option<usize>,
    ) -> EncResult<Vec<Expr>> {
        let mut legality: Vec<Expr> = Vec::new();
        if let Some(g) = &m.guard {
            self.shape("callee-guard");
            let saved_prefix = std::mem::take(&mut self.oblig_prefix);
            self.oblig_prefix = "guard-".to_string();
            self.in_guard = true;
            let gv = self.expr(g, &Expr::Bool(true))?;
            self.in_guard = false;
            self.oblig_prefix = saved_prefix;
            legality.push(gv.expr());
        }
        let analysis = rdy_analysis(self.comp, self.world, m);
        for (field, elem) in &analysis.slot_checks {
            let elem = elem.resolve(family_idx);
            let fam = self
                .comp
                .fields
                .iter()
                .find(|f| &f.name == field)
                .and_then(|f| self.family_len_of(f));
            let elems: Vec<Option<usize>> = match (elem, fam) {
                (Elem::Index(i), _) => vec![Some(i)],
                (Elem::Family, _) => vec![family_idx],
                (_, Some(n)) => (0..n).map(Some).collect(),
                _ => vec![None],
            };
            for e in elems {
                let valid = self.slot_valid(field, e, None);
                let consumed = self.slot_consumed(field, e, None);
                legality.push(Expr::or(vec![valid.not(), consumed]));
            }
        }
        for (field, elem, initial, segment_max) in &analysis.batch_checks {
            let elem = elem.resolve(family_idx);
            let fam = self
                .comp
                .fields
                .iter()
                .find(|f| &f.name == field)
                .and_then(|f| self.family_len_of(f));
            let elems: Vec<Option<usize>> = match (elem, fam) {
                (Elem::Index(i), _) => vec![Some(i)],
                (Elem::Family, _) => vec![family_idx],
                (_, Some(n)) => (0..n).map(Some).collect(),
                _ => vec![None],
            };
            for e in elems {
                let cap = match self
                    .comp
                    .fields
                    .iter()
                    .find(|f| &f.name == field)
                    .map(|f| &f.kind)
                {
                    Some(FieldKind::Batch { cap, .. }) => *cap,
                    _ => 0,
                };
                if *initial > 0 {
                    let len = self.batch_len(field, e, None);
                    legality.push(Expr::ule(
                        Expr::add(len, Expr::int(*initial as i128)),
                        Expr::int(cap as i128),
                    ));
                }
                if *segment_max > cap {
                    legality.push(Expr::Bool(false));
                }
            }
        }
        Ok(legality)
    }

    /// Bound caller site (hierarchy): inline the callee
    /// body at the call point under its derived readiness.
    /// `rdy` reads the readiness formula; `try_call`
    /// executes under attempt ∧ ok and returns Option(ret);
    /// `call` constrains attempt ⇒ ok (must-call legality,
    /// as with the environment abstraction) and executes
    /// under the attempt.
    fn caller_op_bound(
        &mut self,
        field: &str,
        callee_name: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
        op: &str,
        cond: &Expr,
        arg: Option<Val>,
    ) -> EncResult<Val> {
        self.shape("caller-bound-inline");
        if idx.is_some() && elem.is_none() {
            return err(format!(
                "bound caller field {field} called with dynamic family index (named refusal)"
            ));
        }
        let m = self
            .comp
            .methods
            .iter()
            .find(|m| m.name == callee_name)
            .cloned()
            .ok_or_else(|| format!("bound callee {callee_name} not found"))?;
        if self.helper_depth >= 16 {
            return err("bound caller inlining depth exceeded (recursive bind outside formal subset)");
        }
        // Save caller lowering state; switch to the callee
        // instance's substitution and a fresh local prefix.
        self.call_counter += 1;
        let saved_prefix = self.prefix.clone();
        let saved_returned = self.returned.clone();
        let saved_ret = self.ret_val.take();
        let saved_ret_ty = self.ret_ty.clone();
        let saved_subst = self.subst.clone();
        if let Some((owner, _)) = callee_name.split_once("__") {
            if let Some(subst) = self.comp.instance_substs.get(owner) {
                self.subst = subst.clone();
            }
        }
        self.prefix = format!("__bind{}_", self.call_counter);
        if let Some(fp) = &m.family_param {
            let v = Val::scalar(
                Ty::Int { width: 64, signed: false, bits: false },
                Expr::bv(elem.unwrap_or(0) as u128, 64),
            );
            self.params.insert(self.mangle(fp));
            self.define_local(fp, v, cond);
        }
        let result = (|| -> EncResult<Val> {
            let legality = self.callee_legality(&m, elem)?;
            let ok = if legality.is_empty() {
                Expr::Bool(true)
            } else {
                Expr::and(legality)
            };
            match op {
                "rdy" => {
                    self.shape("caller-bound-rdy");
                    Ok(Val::bool_v(ok))
                }
                "try_call" | "call" => {
                    self.shape(if op == "call" {
                        "caller-bound-call"
                    } else {
                        "caller-bound-try-call"
                    });
                    if op == "call" {
                        self.constraints
                            .push(Expr::implies(cond.clone(), ok.clone()));
                    }
                    let exec_cond = if op == "call" {
                        cond.clone()
                    } else {
                        Expr::and(vec![cond.clone(), ok.clone()])
                    };
                    if let (Some((name, _)), Some(v)) = (m.args.first(), arg) {
                        self.params.insert(self.mangle(name));
                        self.define_local(name, v, &exec_cond);
                    }
                    self.returned = Expr::Bool(false);
                    self.ret_ty = m.ret.clone();
                    self.helper_depth += 1;
                    let tail = self.block_value(&m.block, &exec_cond);
                    self.helper_depth -= 1;
                    let ret = self.finish_value(tail?);
                    if op == "call" {
                        Ok(ret)
                    } else {
                        let mut leaves = BTreeMap::new();
                        leaves.insert(".is_some".to_string(), ok);
                        ret.with_prefix(".value", &mut leaves);
                        Ok(Val {
                            ty: Ty::Option(Box::new(m.ret.clone())),
                            leaves,
                        })
                    }
                }
                other => err(format!(
                    "caller method {other} outside formal subset (named refusal)"
                )),
            }
        })();
        self.prefix = saved_prefix;
        self.returned = saved_returned;
        self.ret_val = saved_ret;
        self.ret_ty = saved_ret_ty;
        self.subst = saved_subst;
        result
    }

    /// Caller-field environment abstraction: each textual site
    /// gets a nondeterministic success input and return-value
    /// inputs. `call` constrains success (downstream readiness
    /// is the C2 contract seam, named in assumptions);
    /// `try_call` success is free; `rdy` reads a site input
    /// correlated with the next call site on the same field
    /// only through the named assumption.
    fn caller_op(
        &mut self,
        field: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
        op: &str,
        cond: &Expr,
        arg: Option<Val>,
    ) -> EncResult<Val> {
        let f = self.field(field)?.clone();
        let (arg_ty, ret_ty) = match &f.kind {
            FieldKind::Caller { arg, ret, .. } => (arg.clone(), ret.clone()),
            _ => return err(format!("field {field} is not a #[caller] field")),
        };
        let _ = arg_ty;
        if let Some(callee_name) = self.comp.binds.get(field).cloned() {
            return self.caller_op_bound(
                field,
                &callee_name,
                elem,
                idx,
                op,
                cond,
                arg,
            );
        }
        self.shape("caller-env");
        let site = {
            let n = self.caller_sites.entry(field.to_string()).or_insert(0);
            let s = *n;
            *n += 1;
            s
        };
        let family = self.family_len_of(&f);
        let elems: Vec<Option<usize>> = match (elem, family) {
            (Some(i), _) => vec![Some(i)],
            (None, Some(flen)) => (0..flen).map(Some).collect(),
            _ => vec![None],
        };
        let mut ok_elems = Vec::new();
        let mut ret_elems: Vec<Val> = Vec::new();
        for e in &elems {
            let base = match e {
                Some(i) => format!("{field}[{i}]_site{site}"),
                None => format!("{field}_site{site}"),
            };
            let ok = self.add_input(format!("{base}_ok"), Sort::Bool);
            ok_elems.push(ok);
            let mut spec = Vec::new();
            ret_ty.leaves(&mut spec);
            let leaves = spec
                .into_iter()
                .map(|(suffix, sort)| {
                    let v = self.add_input(format!("{base}_ret{suffix}"), sort);
                    (suffix, v)
                })
                .collect();
            ret_elems.push(Val { ty: ret_ty.clone(), leaves });
            // Record the site for contract composition: the
            // attempt condition (per element under a dynamic
            // family index), argument leaves, ok/ret inputs.
            let attempt = match (idx, e) {
                (Some(ix), Some(i)) if elem.is_none() => Expr::and(vec![
                    cond.clone(),
                    Expr::eq(ix.clone(), Expr::bv(*i as u128, 64)),
                ]),
                _ => cond.clone(),
            };
            let arg_leaves: Vec<(String, Expr)> = match &arg {
                Some(v) => v
                    .leaves
                    .iter()
                    .map(|(suffix, e)| (suffix.clone(), e.clone()))
                    .collect(),
                None => Vec::new(),
            };
            self.caller_site_records.push(CallerSite {
                action: self.current_action.clone(),
                field: field.to_string(),
                site,
                op: op.to_string(),
                elem: *e,
                attempt,
                arg_name: "arg".to_string(),
                arg_leaves,
                ok_input: format!("{base}_ok"),
                ret_inputs: ret_elems
                    .last()
                    .map(|v| {
                        v.leaves
                            .iter()
                            .map(|(suffix, e)| {
                                (
                                    suffix.clone(),
                                    format!("{base}_ret{suffix}"),
                                    e.sort(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
        let (ok, ret) = match (elem, idx) {
            (None, Some(ix)) if family.is_some() => {
                let ok = self.mux_elems(ix, ok_elems);
                let mut spec = Vec::new();
                ret_ty.leaves(&mut spec);
                let leaves = spec
                    .into_iter()
                    .map(|(suffix, _)| {
                        let es: Vec<Expr> = ret_elems
                            .iter()
                            .map(|v| v.leaves.get(&suffix).cloned().unwrap_or(Expr::Bool(true)))
                            .collect();
                        (suffix, self.mux_elems(ix, es))
                    })
                    .collect();
                (ok, Val { ty: ret_ty.clone(), leaves })
            }
            _ => (ok_elems.into_iter().next().unwrap(), ret_elems.into_iter().next().unwrap()),
        };
        match op {
            "rdy" => {
                self.shape("caller-rdy-site");
                Ok(Val::bool_v(ok))
            }
            "try_call" => {
                self.shape("caller-try-call-site");
                let mut leaves = BTreeMap::new();
                leaves.insert(".is_some".to_string(), ok);
                ret.with_prefix(".value", &mut leaves);
                Ok(Val { ty: Ty::Option(Box::new(ret_ty)), leaves })
            }
            "call" => {
                self.shape("caller-call-site");
                // Environment assumption: a must-call site is
                // only executed when downstream is ready.
                self.constraints
                    .push(Expr::implies(cond.clone(), ok));
                Ok(ret)
            }
            other => err(format!(
                "caller method {other} outside formal subset (named refusal)"
            )),
        }
    }
}

/// Int (bounded 0..=cap) to BV width, by case split — avoids
/// bv2int/int2bv solver extensions.
fn int_to_bv_bounded(e: &Expr, cap: usize, width: u32) -> Expr {
    let mut acc = Expr::bv(cap as u128, width);
    for i in (0..cap).rev() {
        acc = Expr::ite(
            Expr::eq(e.clone(), Expr::int(i as i128)),
            Expr::bv(i as u128, width),
            acc,
        );
    }
    acc
}

/// BV to Int by bounded case split (value assumed <= cap on
/// the paths that matter; above cap saturates at cap+1 so
/// comparisons against occupancy stay sound in direction).
fn bv_to_int_bounded(e: &Expr, cap: usize) -> Expr {
    let w = match e.sort() {
        Sort::Bv(w) => w,
        _ => return e.clone(),
    };
    let mut acc = Expr::int(cap as i128 + 1);
    for i in (0..=cap).rev() {
        acc = Expr::ite(
            Expr::eq(e.clone(), Expr::bv(i as u128, w)),
            Expr::int(i as i128),
            acc,
        );
    }
    acc
}

fn const_of_expr(e: &Expr) -> Option<i128> {
    match e {
        Expr::Bool(b) => Some(*b as i128),
        Expr::Bv(v, 0) => Some(*v as i128),
        Expr::Bv(v, _) => Some(*v as i128),
        _ => None,
    }
}

/// Fold a fully-concrete expression to a value, if it is one.
fn fold_const(e: &Expr) -> Option<i128> {
    if let Some(v) = const_of_expr(e) {
        return Some(v);
    }
    let mut fv = BTreeMap::new();
    e.free_vars(&mut fv);
    if fv.is_empty() {
        Some(e.eval(&BTreeMap::new()) as i128)
    } else {
        None
    }
}

/// Coerce BV width (zero-extend / extract low bits); bool <-> BV.
pub fn coerce(e: Expr, target: Sort) -> Expr {
    match (e.sort(), target) {
        (s, t) if s == t => e,
        (Sort::Bv(w), Sort::Bv(t)) if w < t => e.zext(t),
        (Sort::Bv(_), Sort::Bv(t)) => Expr::Extract(Box::new(e), t - 1, 0),
        (Sort::Bool, Sort::Bv(t)) => Expr::ite(e, Expr::bv(1, t), Expr::bv(0, t)),
        (Sort::Bv(_), Sort::Bool) => {
            let w = match e.sort() {
                Sort::Bv(w) => w,
                _ => unreachable!(),
            };
            Expr::eq(e, Expr::bv(1, w))
        }
        (Sort::Int, Sort::Bv(t)) => int_to_bv_bounded(&e, 64, t),
        (Sort::Bv(_), Sort::Int) => bv_to_int_bounded(&e, 64),
        _ => panic!("coerce {:?} to {:?}", e.sort(), target),
    }
}

fn coerce_signed(e: Expr, signed: bool, target: Sort) -> Expr {
    match (e.sort(), target) {
        (Sort::Bv(w), Sort::Bv(t)) if w < t && signed => e.sext(t),
        _ => coerce(e, target),
    }
}

impl<'a> Lower<'a> {
    fn concrete_get(&self, mangled: &str, cond: &Expr) -> Option<i128> {
        let (v, assign_cond) = self.concrete.get(mangled)?;
        if matches!(assign_cond, Expr::Bool(true)) || assign_cond == cond {
            return Some(*v);
        }
        // Current cond is a conjunction containing assign_cond.
        if let Expr::And(parts) = cond {
            if parts.iter().any(|p| p == assign_cond) {
                return Some(*v);
            }
        }
        None
    }

    /// Concrete value where the assignment condition and the
    /// query condition are conjunction-related either way.
    /// Used only for loop trip-count bounds: the assignment
    /// dominates the loop in the corpus shapes (straight-line
    /// `let` before the loop, possibly under the helper-call
    /// condition), so the value holds on every path that
    /// reaches the loop.
    fn concrete_get_loose(&self, mangled: &str, cond: &Expr) -> Option<i128> {
        if let Some(v) = self.concrete_get(mangled, cond) {
            return Some(v);
        }
        let (v, assign_cond) = self.concrete.get(mangled)?;
        if self.params.contains(mangled) {
            return Some(*v);
        }
        if let Expr::And(parts) = assign_cond {
            if parts.iter().any(|p| p == cond) {
                return Some(*v);
            }
        }
        // The local's current version is still the defining
        // assignment and that assignment is a literal: no
        // merge or rewrite intervened, so the value holds on
        // every path reaching this point.
        if let Some(Expr::Var(n, _)) = self.env.cur.get(mangled) {
            if let Some(a) = self.env.assigns.iter().rev().find(|a| &a.target == n) {
                if fold_const(&a.expr) == Some(*v) {
                    return Some(*v);
                }
            }
        }
        None
    }

    fn set_concrete(&mut self, mangled: &str, val: &Val, cond: &Expr) {
        // Fold through currently-concrete locals so loop
        // counters (`i += 1`, `i = D - 1`) stay concrete and
        // bounded loops unroll to their exact trip count.
        let subst = self.concrete_subst(cond);
        let e = val.expr().subst(&subst);
        if let Some(v) = fold_const(&e) {
            self.concrete.insert(mangled.to_string(), (v, cond.clone()));
        } else {
            self.concrete.remove(mangled);
        }
    }

    fn concrete_subst(&self, cond: &Expr) -> BTreeMap<String, Expr> {
        self.concrete
            .iter()
            .filter(|(k, (_, ac))| {
                matches!(ac, Expr::Bool(true))
                    || ac == cond
                    || self.params.contains(*k)
                    || matches!(cond, Expr::And(parts) if parts.iter().any(|p| p == ac))
            })
            .filter_map(|(k, (v, _))| match self.env.cur.get(k) {
                Some(Expr::Var(n, sort)) => {
                    let lit = match sort {
                        Sort::Bool => Expr::Bool(*v != 0),
                        Sort::Bv(w) => Expr::bv(*v as u128, *w),
                        Sort::Int => Expr::int(*v),
                    };
                    Some((n.clone(), lit))
                }
                _ => None,
            })
            .collect()
    }

    fn arith_oblig(
        &mut self,
        op: &str,
        a: &Expr,
        b: &Expr,
        result: &Expr,
        width: u32,
        signed: bool,
        cond: &Expr,
    ) {
        if const_of_expr(a).is_some() && const_of_expr(b).is_some() {
            return;
        }
        let violation = match op {
            "add" => {
                if signed {
                    let ext = Expr::add(a.clone().sext(width + 1), b.clone().sext(width + 1));
                    let lo = Expr::bv(1u128 << width, width + 1); // -2^(w-1) in w+1 bits
                    let hi = Expr::bv((1u128 << (width - 1)) - 1, width + 1);
                    Expr::or(vec![
                        Expr::slt(ext.clone(), lo),
                        Expr::sgt(ext, hi),
                    ])
                } else {
                    Expr::ult(result.clone(), a.clone())
                }
            }
            "sub" => {
                if signed {
                    let ext = Expr::sub(a.clone().sext(width + 1), b.clone().sext(width + 1));
                    let lo = Expr::bv(1u128 << width, width + 1);
                    let hi = Expr::bv((1u128 << (width - 1)) - 1, width + 1);
                    Expr::or(vec![
                        Expr::slt(ext.clone(), lo),
                        Expr::sgt(ext, hi),
                    ])
                } else {
                    Expr::ult(a.clone(), b.clone())
                }
            }
            "mul" => {
                if signed {
                    let w2 = width * 2;
                    let ext = Expr::mul(a.clone().sext(w2), b.clone().sext(w2));
                    let lo = Expr::bv((1u128 << (w2 - 1)) + (1u128 << (width - 1)), w2);
                    let hi = Expr::bv((1u128 << (width - 1)) - 1, w2);
                    // lo encodes -2^(w-1); careful when width=128 (w2=256 unsupported)
                    if width >= 64 {
                        Expr::Bool(false)
                    } else {
                        Expr::or(vec![
                            Expr::slt(ext.clone(), lo),
                            Expr::sgt(ext, hi),
                        ])
                    }
                } else if width >= 64 {
                    // Division check avoids 128+ bit products.
                    Expr::and(vec![
                        Expr::eq(b.clone(), Expr::bv(0, width)).not(),
                        Expr::eq(Expr::udiv(result.clone(), b.clone()), a.clone())
                            .not(),
                    ])
                } else {
                    let ext = Expr::mul(a.clone().zext(width * 2), b.clone().zext(width * 2));
                    Expr::uge(ext, Expr::bv(1u128 << width, width * 2))
                }
            }
            _ => Expr::Bool(false),
        };
        self.oblig("overflow", cond, violation);
    }

    fn scalar_binary(
        &mut self,
        op: &syn::BinOp,
        a: Val,
        b: Val,
        cond: &Expr,
    ) -> EncResult<Val> {
        use syn::BinOp::*;
        // Composite equality: any non-scalar leaf key (enum
        // .tag, struct fields, option payload). A unit-variant
        // enum has exactly one leaf (.tag); comparing Val::expr
        // placeholders there would equate every variant.
        let composite = a.leaves.keys().any(|k| !k.is_empty())
            || b.leaves.keys().any(|k| !k.is_empty());
        if matches!(op, Eq(_) | Ne(_)) && composite {
            let mut parts = Vec::new();
            let keys: std::collections::BTreeSet<&String> =
                a.leaves.keys().chain(b.leaves.keys()).collect();
            for k in keys {
                let av = a.leaves.get(k);
                let bv = b.leaves.get(k);
                let (x, y) = match (av, bv) {
                    (Some(x), Some(y)) => unify(x.clone(), y.clone()),
                    (Some(x), None) => (x.clone(), zero_expr(x.sort())),
                    (None, Some(y)) => (zero_expr(y.sort()), y.clone()),
                    (None, None) => unreachable!(),
                };
                parts.push(Expr::eq(x, y));
            }
            let eq = Expr::and(parts);
            return Ok(Val::bool_v(if matches!(op, Ne(_)) {
                eq.not()
            } else {
                eq
            }));
        }
        let a_expr = a.expr();
        let b_expr = b.expr();
        // Bool bitwise.
        if a.ty == Ty::Bool && b.ty == Ty::Bool {
            return Ok(Val::bool_v(match op {
                BitAnd(_) => Expr::and(vec![a_expr, b_expr]),
                BitOr(_) => Expr::or(vec![a_expr, b_expr]),
                BitXor(_) => Expr::eq(a_expr, b_expr).not(),
                Eq(_) => Expr::eq(a_expr, b_expr),
                Ne(_) => Expr::eq(a_expr, b_expr).not(),
                _ => return err("bool binary op outside formal subset"),
            }));
        }
        let bits = a.ty.is_bits() || b.ty.is_bits();
        let signed = !bits && (a.ty.is_signed() || b.ty.is_signed());
        // Literal width adaptation: a 64-bit literal against a
        // narrower operand takes the operand width (overflow
        // obligations are then at the declared width).
        let adapt = |e: Expr, other: &Expr| -> Expr {
            if let (Expr::Bv(v, 64), Sort::Bv(w)) = (&e, other.sort()) {
                if w < 64 {
                    return Expr::bv(*v, w);
                }
            }
            e
        };
        let a_expr = adapt(a_expr, &b_expr);
        let b_expr = adapt(b_expr, &a_expr);
        let (x, y) = unify_signed(a_expr, b_expr, signed);
        let width = match x.sort() {
            Sort::Bv(w) => w,
            Sort::Bool => {
                return Ok(Val::bool_v(match op {
                    Eq(_) => Expr::eq(x, y),
                    Ne(_) => Expr::eq(x, y).not(),
                    _ => return err("bool binary op outside formal subset"),
                }))
            }
            Sort::Int => {
                return Ok(Val::bool_v(match op {
                    Eq(_) => Expr::eq(x, y),
                    Ne(_) => Expr::eq(x, y).not(),
                    Lt(_) => Expr::ult(x, y),
                    Le(_) => Expr::ule(x, y),
                    Gt(_) => Expr::ugt(x, y),
                    Ge(_) => Expr::uge(x, y),
                    _ => return err("Int binary op outside formal subset"),
                }))
            }
        };
        let result_ty = Ty::Int { width, signed, bits };
        let cmp = |e: Expr| Ok(Val::bool_v(e));
        Ok(match op {
            Add(_) => {
                let r = Expr::add(x.clone(), y.clone());
                if !bits {
                    self.arith_oblig("add", &x, &y, &r, width, signed, cond);
                }
                self.shape(if bits { "bits-arithmetic" } else { "arithmetic" });
                Val::scalar(result_ty, r)
            }
            Sub(_) => {
                let r = Expr::sub(x.clone(), y.clone());
                if !bits {
                    self.arith_oblig("sub", &x, &y, &r, width, signed, cond);
                }
                self.shape(if bits { "bits-arithmetic" } else { "arithmetic" });
                Val::scalar(result_ty, r)
            }
            Mul(_) => {
                let r = Expr::mul(x.clone(), y.clone());
                if !bits {
                    self.arith_oblig("mul", &x, &y, &r, width, signed, cond);
                }
                self.shape(if bits { "bits-arithmetic" } else { "arithmetic" });
                Val::scalar(result_ty, r)
            }
            Div(_) | Rem(_) => {
                self.shape("divmod");
                self.oblig(
                    "div-zero",
                    cond,
                    Expr::eq(y.clone(), Expr::bv(0, width)),
                );
                if signed {
                    // MIN / -1 overflow.
                    let min = Expr::bv(1u128 << (width - 1), width);
                    self.oblig(
                        "overflow",
                        cond,
                        Expr::and(vec![
                            Expr::eq(x.clone(), min),
                            Expr::eq(y.clone(), Expr::bv(u128::MAX, width)),
                        ]),
                    );
                    Val::scalar(
                        result_ty,
                        if matches!(op, Div(_)) {
                            Expr::sdiv(x, y)
                        } else {
                            Expr::srem(x, y)
                        },
                    )
                } else {
                    Val::scalar(
                        result_ty,
                        if matches!(op, Div(_)) {
                            Expr::udiv(x, y)
                        } else {
                            Expr::urem(x, y)
                        },
                    )
                }
            }
            BitAnd(_) => Val::scalar(result_ty, Expr::bvand(x, y)),
            BitOr(_) => Val::scalar(result_ty, Expr::bvor(x, y)),
            BitXor(_) => Val::scalar(result_ty, Expr::bvxor(x, y)),
            Shl(_) | Shr(_) => {
                self.shape("shift");
                if !bits {
                    // Shift amount is the RHS at its own width;
                    // obligation: amount >= width (or negative).
                    let amt = b.expr();
                    let amt64 = coerce_signed(amt.clone(), b.ty.is_signed(), Sort::Bv(64));
                    let mut viol = Expr::uge(amt64, Expr::bv(width as u128, 64));
                    if b.ty.is_signed() {
                        let aw = b.ty.width().unwrap_or(64);
                        viol = Expr::or(vec![
                            viol,
                            Expr::slt(amt, Expr::bv(0, aw)),
                        ]);
                    }
                    self.oblig("shift", cond, viol);
                }
                let amt = coerce(y, Sort::Bv(width));
                Val::scalar(
                    Ty::Int { width, signed: a.ty.is_signed(), bits },
                    if matches!(op, Shl(_)) {
                        Expr::shl(x, amt)
                    } else if signed {
                        Expr::ashr(x, amt)
                    } else {
                        Expr::lshr(x, amt)
                    },
                )
            }
            Eq(_) => return cmp(Expr::eq(x, y)),
            Ne(_) => return cmp(Expr::eq(x, y).not()),
            Lt(_) => {
                return cmp(if signed {
                    Expr::slt(x, y)
                } else {
                    Expr::ult(x, y)
                })
            }
            Le(_) => {
                return cmp(if signed {
                    Expr::sle(x, y)
                } else {
                    Expr::ule(x, y)
                })
            }
            Gt(_) => {
                return cmp(if signed {
                    Expr::sgt(x, y)
                } else {
                    Expr::ugt(x, y)
                })
            }
            Ge(_) => {
                return cmp(if signed {
                    Expr::sge(x, y)
                } else {
                    Expr::uge(x, y)
                })
            }
            other => {
                return err(format!(
                    "binary op outside formal subset: {}",
                    quote::ToTokens::to_token_stream(other)
                ))
            }
        })
    }

    fn expr(&mut self, e: &syn::Expr, cond: &Expr) -> EncResult<Val> {
        match e {
            syn::Expr::Lit(l) => match &l.lit {
                syn::Lit::Int(i) => {
                    let v: u128 = i.base10_parse().map_err(|e| e.to_string())?;
                    let suffix = i.suffix();
                    let (w, signed) = match suffix {
                        "u8" => (8, false),
                        "i8" => (8, true),
                        "u16" => (16, false),
                        "i16" => (16, true),
                        "u32" => (32, false),
                        "i32" => (32, true),
                        "i64" | "isize" => (64, true),
                        "u128" => (128, false),
                        "i128" => (128, true),
                        _ => (64, false),
                    };
                    Ok(Val::scalar(
                        Ty::Int { width: w, signed, bits: false },
                        Expr::bv(v, w),
                    ))
                }
                syn::Lit::Bool(b) => Ok(Val::bool_v(Expr::Bool(b.value))),
                other => err(format!(
                    "literal form outside formal subset: {}",
                    quote::ToTokens::to_token_stream(other)
                )),
            },
            syn::Expr::Tuple(t) => {
                if t.elems.is_empty() {
                    return Ok(Val::unit());
                }
                self.shape("tuple-value");
                let mut leaves = BTreeMap::new();
                let mut tys = Vec::new();
                for (i, el) in t.elems.iter().enumerate() {
                    let v = self.expr(el, cond)?;
                    tys.push(v.ty.clone());
                    v.with_prefix(&format!(".{i}"), &mut leaves);
                }
                Ok(Val { ty: Ty::Tuple(tys), leaves })
            }
            syn::Expr::Array(a) => {
                self.shape("array-literal");
                let mut leaves = BTreeMap::new();
                let mut elem_ty = Ty::Unit;
                for (i, el) in a.elems.iter().enumerate() {
                    let v = self.expr(el, cond)?;
                    elem_ty = v.ty.clone();
                    v.with_prefix(&format!("[{i}]"), &mut leaves);
                }
                Ok(Val {
                    ty: Ty::Array(Box::new(elem_ty), a.elems.len()),
                    leaves,
                })
            }
            syn::Expr::Repeat(r) => {
                let n = const_eval_int(&r.len, self.cfg, &self.subst, self.world)?;
                if n < 0 {
                    return err("array repeat length negative");
                }
                let v = self.expr(&r.expr, cond)?;
                let mut leaves = BTreeMap::new();
                for i in 0..n as usize {
                    v.with_prefix(&format!("[{i}]"), &mut leaves);
                }
                Ok(Val {
                    ty: Ty::Array(Box::new(v.ty.clone()), n as usize),
                    leaves,
                })
            }
            syn::Expr::Paren(p) => self.expr(&p.expr, cond),
            syn::Expr::Group(g) => self.expr(&g.expr, cond),
            syn::Expr::Path(p) => self.path_expr(p, cond),
            syn::Expr::Field(f) => self.field_expr(f, cond),
            syn::Expr::Index(ix) => self.index_expr(ix, cond),
            syn::Expr::MethodCall(mc) => self.method_call(mc, cond),
            syn::Expr::Call(c) => self.call_expr(c, cond),
            syn::Expr::Binary(b) => {
                use syn::BinOp::*;
                match b.op {
                    And(_) => {
                        self.shape("short-circuit");
                        let a = self.expr(&b.left, cond)?;
                        let rhs_cond =
                            Expr::and(vec![cond.clone(), a.expr()]);
                        let c = self.expr(&b.right, &rhs_cond)?;
                        Ok(Val::bool_v(Expr::and(vec![a.expr(), c.expr()])))
                    }
                    Or(_) => {
                        self.shape("short-circuit");
                        let a = self.expr(&b.left, cond)?;
                        let rhs_cond =
                            Expr::and(vec![cond.clone(), a.expr().not()]);
                        let c = self.expr(&b.right, &rhs_cond)?;
                        Ok(Val::bool_v(Expr::or(vec![a.expr(), c.expr()])))
                    }
                    _ if is_assign_op(&b.op) => {
                        self.assign(&b.left, &b.right, Some(&b.op), cond)?;
                        Ok(Val::unit())
                    }
                    _ => {
                        let a = self.expr(&b.left, cond)?;
                        let c = self.expr(&b.right, cond)?;
                        self.scalar_binary(&b.op, a, c, cond)
                    }
                }
            }
            syn::Expr::Unary(u) => {
                match u.op {
                    syn::UnOp::Deref(_) => {
                        // *place: read through alias / value.
                        if let Some(prefix) = self.alias_of(&u.expr) {
                            let ty = self
                                .local_tys
                                .get(&prefix)
                                .cloned()
                                .unwrap_or(Ty::Unit);
                            return Ok(self.read_leaves(&prefix, &ty));
                        }
                        self.expr(&u.expr, cond)
                    }
                    syn::UnOp::Not(_) => {
                        let v = self.expr(&u.expr, cond)?;
                        match v.ty {
                            Ty::Bool => Ok(Val::bool_v(v.expr().not())),
                            Ty::Int { .. } => Ok(Val::scalar(
                                v.ty.clone(),
                                Expr::BvNot(Box::new(v.expr())),
                            )),
                            _ => err("`!` on non-scalar outside formal subset"),
                        }
                    }
                    syn::UnOp::Neg(_) => {
                        let v = self.expr(&u.expr, cond)?;
                        let width = v.ty.width().unwrap_or(64);
                        if !v.ty.is_bits() {
                            let viol = if v.ty.is_signed() {
                                Expr::eq(
                                    v.expr(),
                                    Expr::bv(1u128 << (width - 1), width),
                                )
                            } else {
                                Expr::eq(v.expr(), Expr::bv(0, width)).not()
                            };
                            self.oblig("overflow", cond, viol);
                        }
                        Ok(Val::scalar(
                            v.ty.clone(),
                            Expr::BvNeg(Box::new(v.expr())),
                        ))
                    }
                    _ => err("unary op outside formal subset"),
                }
            }
            syn::Expr::Cast(c) => {
                self.shape("cast");
                // Enum discriminant cast.
                let v = self.expr(&c.expr, cond)?;
                let target = resolve_ty(&c.ty, self.cfg, &self.subst, self.world)?;
                match (&v.ty, &target) {
                    (Ty::Enum(_, _), Ty::Int { width, .. }) => Ok(Val::scalar(
                        target.clone(),
                        coerce(
                            v.leaves.get(".tag").cloned().unwrap_or(Expr::bv(0, 8)),
                            Sort::Bv(*width),
                        ),
                    )),
                    (Ty::Bool, Ty::Int { width, .. }) => Ok(Val::scalar(
                        target.clone(),
                        coerce(v.expr(), Sort::Bv(*width)),
                    )),
                    (Ty::Int { .. }, Ty::Int { width, .. }) => Ok(Val::scalar(
                        target.clone(),
                        coerce_signed(v.expr(), v.ty.is_signed(), Sort::Bv(*width)),
                    )),
                    (Ty::Int { .. }, Ty::Bool) => {
                        let w = v.ty.width().unwrap_or(64);
                        Ok(Val::bool_v(Expr::eq(v.expr(), Expr::bv(0, w)).not()))
                    }
                    _ => err(format!(
                        "cast {} as {} outside formal subset (named refusal)",
                        v.ty.describe(),
                        target.describe()
                    )),
                }
            }
            syn::Expr::If(i) => {
                self.shape("if-expr");
                if let syn::Expr::Let(l) = &*i.cond {
                    return self.if_let_expr(l, i, cond);
                }
                let c = self.expr(&i.cond, cond)?;
                let then_cond = Expr::and(vec![cond.clone(), c.expr()]);
                let then_v = self.block_value(&i.then_branch, &then_cond)?;
                let else_v = match &i.else_branch {
                    Some((_, e)) => {
                        let else_cond =
                            Expr::and(vec![cond.clone(), c.expr().not()]);
                        self.expr(e, &else_cond)?
                    }
                    None => Val::unit(),
                };
                Ok(self.merge_val(&c.expr(), then_v, else_v))
            }
            syn::Expr::Match(m) => self.match_expr(m, cond),
            syn::Expr::Block(b) => self.block_value(&b.block, cond),
            syn::Expr::Struct(s) => self.struct_expr(s, cond),
            syn::Expr::Reference(r) => {
                // Reference to a place: value read (aliasing for
                // helper &mut args is handled at the call site).
                self.expr(&r.expr, cond)
            }
            syn::Expr::Return(r) => {
                self.do_return(r.expr.as_deref(), cond)?;
                Ok(Val::unit())
            }
            syn::Expr::Break(b) => {
                if let Some((brk, _)) = self.loop_flags.last().cloned() {
                    let v = self.flag_or(brk, cond);
                    self.loop_flags.last_mut().unwrap().0 = v;
                }
                let _ = &b.expr;
                Ok(Val::unit())
            }
            syn::Expr::Continue(_) => {
                if let Some((_, cont)) = self.loop_flags.last().cloned() {
                    let v = self.flag_or(cont, cond);
                    self.loop_flags.last_mut().unwrap().1 = v;
                }
                Ok(Val::unit())
            }
            syn::Expr::While(w) => {
                self.while_stmt(w, cond)?;
                Ok(Val::unit())
            }
            syn::Expr::ForLoop(fl) => {
                self.for_stmt(fl, cond)?;
                Ok(Val::unit())
            }
            syn::Expr::Loop(l) => {
                self.loop_stmt(l, cond)?;
                Ok(Val::unit())
            }
            syn::Expr::Assign(a) => {
                self.assign(&a.left, &a.right, None, cond)?;
                Ok(Val::unit())
            }
            syn::Expr::Macro(m) => self.macro_expr(m, cond),
            syn::Expr::Range(_) => {
                err("range value outside for-loop outside formal subset (named refusal)")
            }
            syn::Expr::Closure(_) => {
                err("closure outside formal subset (named refusal)")
            }
            syn::Expr::Try(t) => {
                // Option `?`: None returns None from the
                // enclosing function; Some unwraps.
                self.shape("option-try");
                let v = self.expr(&t.expr, cond)?;
                let inner_ty = match &v.ty {
                    Ty::Option(inner) => (**inner).clone(),
                    _ => {
                        return err(
                            "`?` on non-Option outside formal subset (named refusal)",
                        )
                    }
                };
                let is_some = v
                    .leaves
                    .get(".is_some")
                    .cloned()
                    .unwrap_or(Expr::Bool(false));
                let none_cond =
                    Expr::and(vec![cond.clone(), is_some.not()]);
                if !matches!(none_cond, Expr::Bool(false)) {
                    let none_val = Val::zero(self.ret_ty.clone());
                    let merged = match self.ret_val.take() {
                        None => self.merge_val(&none_cond, none_val, Val::zero(self.ret_ty.clone())),
                        Some(prev) => self.merge_val(&none_cond, none_val, prev),
                    };
                    self.ret_val = Some(merged);
                    let r = self.returned.clone();
                    self.returned = self.flag_or(r, &none_cond);
                }
                Ok(v.sub(".value", inner_ty))
            }
            syn::Expr::Await(_) => {
                err("await outside formal subset (named refusal)")
            }
            syn::Expr::Unsafe(_) => {
                err("unsafe block outside formal subset (named refusal)")
            }
            other => err(format!(
                "expression form outside formal subset: {}",
                quote::ToTokens::to_token_stream(other)
            )),
        }
    }

    fn merge_val(&self, c: &Expr, a: Val, b: Val) -> Val {
        if a.ty == Ty::Unit && b.ty == Ty::Unit {
            return Val::unit();
        }
        // The wider type wins: a `None` placeholder
        // (Option<()>, is_some leaf only) merged with
        // Option<T> must not shrink the result to
        // Option<()> and drop the value leaf (find_free's
        // `return Some(idx)` merged with tail `None` made
        // the bound idx a unit, silently zero-filled at
        // the AllocReq literal).
        let ty = match (&a.ty, &b.ty) {
            (Ty::Unit, _) => b.ty.clone(),
            (_, Ty::Unit) => a.ty.clone(),
            (Ty::Option(x), Ty::Option(_)) if **x == Ty::Unit => {
                b.ty.clone()
            }
            _ => a.ty.clone(),
        };
        let mut spec = Vec::new();
        ty.leaves(&mut spec);
        let leaves = spec
            .into_iter()
            .map(|(suffix, sort)| {
                let av = a
                    .leaves
                    .get(&suffix)
                    .cloned()
                    .unwrap_or_else(|| zero_expr(sort));
                let bv = b
                    .leaves
                    .get(&suffix)
                    .cloned()
                    .unwrap_or_else(|| zero_expr(sort));
                let (av, bv) = unify(av, bv);
                (suffix, Expr::ite(c.clone(), av, bv))
            })
            .collect();
        Val { ty, leaves }
    }

    fn do_return(&mut self, e: Option<&syn::Expr>, cond: &Expr) -> EncResult<()> {
        self.shape("early-return");
        if let Some(e) = e {
            let v = self.expr(e, cond)?;
            let merged = match self.ret_val.take() {
                None => {
                    let zero = Val::zero(self.ret_ty.clone());
                    self.merge_val(cond, v, zero)
                }
                Some(prev) => self.merge_val(cond, v, prev),
            };
            self.ret_val = Some(merged);
        }
        let r = self.returned.clone();
        self.returned = self.flag_or(r, cond);
        Ok(())
    }

    fn alias_of(&self, e: &syn::Expr) -> Option<String> {
        match e {
            syn::Expr::Path(p) => {
                let id = p.path.segments.last().unwrap().ident.to_string();
                self.aliases.get(&self.mangle(&id)).cloned()
            }
            syn::Expr::Paren(p) => self.alias_of(&p.expr),
            _ => None,
        }
    }
}

fn unify(a: Expr, b: Expr) -> (Expr, Expr) {
    unify_signed(a, b, false)
}

fn unify_signed(a: Expr, b: Expr, signed: bool) -> (Expr, Expr) {
    match (a.sort(), b.sort()) {
        (Sort::Bv(x), Sort::Bv(y)) if x < y => {
            (coerce_signed(a, signed, Sort::Bv(y)), b)
        }
        (Sort::Bv(x), Sort::Bv(y)) if y < x => {
            (a, coerce_signed(b, signed, Sort::Bv(x)))
        }
        (Sort::Bool, Sort::Bv(_)) => {
            let s = b.sort();
            (coerce(a, s), b)
        }
        (Sort::Bv(_), Sort::Bool) => {
            let s = a.sort();
            (a, coerce(b, s))
        }
        _ => (a, b),
    }
}

fn is_assign_op(op: &syn::BinOp) -> bool {
    matches!(
        op,
        syn::BinOp::AddAssign(_)
            | syn::BinOp::SubAssign(_)
            | syn::BinOp::MulAssign(_)
            | syn::BinOp::BitAndAssign(_)
            | syn::BinOp::BitOrAssign(_)
            | syn::BinOp::BitXorAssign(_)
            | syn::BinOp::ShlAssign(_)
            | syn::BinOp::ShrAssign(_)
            | syn::BinOp::DivAssign(_)
            | syn::BinOp::RemAssign(_)
    )
}

impl<'a> Lower<'a> {
    fn path_expr(&mut self, p: &syn::ExprPath, cond: &Expr) -> EncResult<Val> {
        let segs: Vec<String> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        let last = segs.last().cloned().unwrap_or_default();
        // Bits::<W>::ZERO / ONES
        if segs.len() >= 2 && segs[segs.len() - 2] == "Bits" {
            let seg = &p.path.segments[segs.len() - 2];
            let w = match &seg.arguments {
                syn::PathArguments::AngleBracketed(ab) => ab
                    .args
                    .iter()
                    .find_map(|a| generic_arg_const(a, self.cfg, &self.subst, self.world))
                    .unwrap_or(64),
                _ => self.subst.consts.get("W").copied().unwrap_or(64),
            };
            self.shape("bits-construct");
            let v = if last == "ONES" {
                if w >= 128 { u128::MAX } else { (1u128 << w) - 1 }
            } else {
                0
            };
            return Ok(Val::scalar(
                Ty::Int { width: w as u32, signed: false, bits: true },
                Expr::bv(v, w as u32),
            ));
        }
        if segs.len() == 1 {
            // Local variable.
            if let Some(v) = self.read_local(&last) {
                return Ok(v);
            }
            if let Some(prefix) = self.aliases.get(&self.mangle(&last)).cloned() {
                let ty = self
                    .local_tys
                    .get(&prefix)
                    .cloned()
                    .unwrap_or(Ty::Unit);
                return Ok(self.read_leaves(&prefix, &ty));
            }
            if last == "None" {
                return Ok(Val {
                    ty: Ty::Option(Box::new(Ty::Unit)),
                    leaves: [(".is_some".to_string(), Expr::Bool(false))]
                        .into_iter()
                        .collect(),
                });
            }
            // Const / bool parameters and world consts.
            if let Some(v) = self.subst.consts.get(&last) {
                return Ok(Val::scalar(
                    Ty::Int { width: 64, signed: false, bits: false },
                    Expr::bv(*v as u128, 64),
                ));
            }
            if let Some(v) = self.cfg.bool_params.get(&last) {
                return Ok(Val::bool_v(Expr::Bool(*v)));
            }
            if let Some(v) = self.cfg.const_params.get(&last) {
                return Ok(Val::scalar(
                    Ty::Int { width: 64, signed: false, bits: false },
                    Expr::bv(*v as u128, 64),
                ));
            }
            if let Some(ce) = self.world.consts.get(&last).cloned() {
                return self.expr(&ce, cond);
            }
            // Unit enum variant, unqualified.
            for (ename, def) in &self.world.enums {
                if let Some((vi, _)) = def
                    .variants
                    .iter()
                    .enumerate()
                    .find(|(_, (n, ts))| n == &last && ts.is_empty())
                {
                    let ty = resolve_ty(
                        &syn::parse_str::<syn::Type>(ename).unwrap(),
                        self.cfg,
                        &self.subst,
                        self.world,
                    )?;
                    return Ok(self.enum_val(ty, vi, Vec::new()));
                }
            }
            return err(format!(
                "unknown identifier `{last}` in formal subset (named refusal)"
            ));
        }
        // Qualified associated const: Type::NAME.
        if segs.len() >= 2 {
            let key = format!("{}::{}", segs[segs.len() - 2], last);
            if let Some(ce) = self.world.consts.get(&key).cloned() {
                self.shape("associated-const");
                return self.expr(&ce, cond);
            }
            // Type-parameter associated const (`T::FRESH`):
            // the fresh/zero value of the resolved payload
            // type. Named assumption: payload fresh = zero.
            let tp_name = segs[segs.len() - 2].clone();
            let tp_ty = self
                .subst
                .types
                .get(&tp_name)
                .cloned()
                .or_else(|| {
                    self.cfg.type_params.get(&tp_name).and_then(|text| {
                        syn::parse_str::<syn::Type>(text).ok().and_then(|t| {
                            resolve_ty(&t, self.cfg, &self.subst, self.world).ok()
                        })
                    })
                });
            if let Some(ty) = tp_ty {
                self.shape("associated-const");
                return Ok(Val::zero(ty));
            }
        }
        // Qualified: Enum::Variant unit form.
        if segs.len() >= 2 {
            let ename = &segs[segs.len() - 2];
            if let Some(def) = self.world.enums.get(ename).cloned() {
                if let Some((vi, _)) = def
                    .variants
                    .iter()
                    .enumerate()
                    .find(|(_, (n, _))| n == &last)
                {
                    let ty = resolve_ty(
                        &syn::parse_str::<syn::Type>(ename).unwrap(),
                        self.cfg,
                        &self.subst,
                        self.world,
                    )?;
                    return Ok(self.enum_val(ty, vi, Vec::new()));
                }
            }
            // Self::CONST or Type::CONST from world consts.
            if let Some(ce) = self.world.consts.get(&last).cloned() {
                return self.expr(&ce, cond);
            }
        }
        err(format!(
            "path `{}` outside formal subset (named refusal)",
            segs.join("::")
        ))
    }

    fn enum_val(&self, ty: Ty, variant: usize, payload: Vec<Val>) -> Val {
        self.shape_enum();
        let mut v = Val::zero(ty);
        v.leaves
            .insert(".tag".to_string(), Expr::bv(variant as u128, 8));
        for (j, p) in payload.iter().enumerate() {
            p.with_prefix(&format!(".v{variant}.{j}"), &mut v.leaves);
        }
        v
    }
    fn shape_enum(&self) {
        // shapes is behind &mut elsewhere; enum shape recorded
        // by callers that hold &mut. No-op here.
    }

    fn field_expr(&mut self, f: &syn::ExprField, cond: &Expr) -> EncResult<Val> {
        let member = match &f.member {
            syn::Member::Named(id) => id.to_string(),
            syn::Member::Unnamed(i) => i.index.to_string(),
        };
        // self.<field>
        if let syn::Expr::Path(p) = &*f.base {
            if p.path.is_ident("self") && self.read_local("self").is_none() {
                let field = self.field(&member)?.clone();
                return match &field.kind {
                    FieldKind::State { ty, poison } => {
                        self.shape("state-read");
                        let _ = poison;
                        Ok(self.read_leaves(&member, ty))
                    }
                    FieldKind::Plain { ty } => {
                        self.shape("config-specialized");
                        let text = self
                            .cfg
                            .config_values
                            .get(&member)
                            .or_else(|| {
                                member
                                    .split_once("__")
                                    .and_then(|(_, rest)| {
                                        self.cfg.config_values.get(rest)
                                    })
                            })
                            .cloned()
                            .ok_or_else(|| {
                                format!("plain field {member} without config value")
                            })?;
                        let e: syn::Expr = syn::parse_str(&text).map_err(|e| {
                            format!("config value {member}={text}: {e}")
                        })?;
                        let saved = self.suppress_obligations;
                        self.suppress_obligations = true;
                        let v = self.expr(&e, &Expr::Bool(true));
                        self.suppress_obligations = saved;
                        let mut v = v?;
                        if let Some(t) = ty {
                            if v.ty != *t {
                                // Coerce scalar config values.
                                if let Some(sort) = t.scalar_sort() {
                                    v = Val::scalar(
                                        t.clone(),
                                        coerce(v.expr(), sort),
                                    );
                                } else {
                                    v.ty = t.clone();
                                }
                            }
                        }
                        Ok(v)
                    }
                    FieldKind::Next { .. } => err(format!(
                        "bare #[next] field {member} read outside formal subset (use valid/peek/take; named refusal)"
                    )),
                    FieldKind::Pending { .. } | FieldKind::Batch { .. } => err(
                        format!(
                            "bare pending field {member} read outside formal subset (use slot/batch operations; named refusal)"
                        ),
                    ),
                    FieldKind::Caller { .. } => err(format!(
                        "bare #[caller] field {member} read outside formal subset (named refusal)"
                    )),
                    FieldKind::Probe { .. } => err(format!(
                        "probe field {member} read in checked code (probe layers, spec §1): probes are excluded from the formal encoding and never feed design logic (named refusal)"
                    )),
                };
            }
        }
        // Value field access: struct/tuple/option payload.
        let base = self.expr(&f.base, cond)?;
        self.shape("struct-field");
        match &base.ty {
            Ty::Struct(_, fields) => {
                let ty = fields
                    .iter()
                    .find(|(n, _)| n == &member)
                    .map(|(_, t)| t.clone())
                    .ok_or_else(|| format!("struct field {member} not found"))?;
                Ok(base.sub(&format!(".{member}"), ty))
            }
            Ty::Tuple(ts) => {
                let i: usize = member
                    .parse()
                    .map_err(|_| format!("tuple index {member}"))?;
                let ty = ts
                    .get(i)
                    .cloned()
                    .ok_or_else(|| format!("tuple index {i} out of range"))?;
                self.shape("tuple-field");
                Ok(base.sub(&format!(".{i}"), ty))
            }
            _ => err(format!(
                "field access .{member} on {} at `{}` outside formal subset (named refusal)",
                base.ty.describe(),
                quote::ToTokens::to_token_stream(&*f.base)
            )),
        }
    }

    /// State-array / local-array / batch entry read.
    fn index_expr(&mut self, ix: &syn::ExprIndex, cond: &Expr) -> EncResult<Val> {
        // self.<field>[idx]
        if let syn::Expr::Field(f) = &*ix.expr {
            if let syn::Expr::Path(p) = &*f.base {
                if p.path.is_ident("self") && self.read_local("self").is_none() {
                    if let syn::Member::Named(id) = &f.member {
                        let name = id.to_string();
                        let field = self.field(&name)?.clone();
                        match &field.kind {
                            FieldKind::State { ty, poison } => {
                                let (elem_ty, len) = match ty {
                                    Ty::Array(t, n) => ((**t).clone(), *n),
                                    _ => {
                                        return err(format!(
                                            "field {name} is not a state array"
                                        ))
                                    }
                                };
                                let (elem, idx_expr) =
                                    self.index_elem(&ix.index, cond)?;
                                self.array_oob(cond, &idx_expr, len);
                                self.shape("array-index");
                                if *poison {
                                    self.shape("poison-get");
                                    let init = match elem {
                                        Some(i) => self
                                            .env
                                            .read(&format!("{name}.init[{i}]")),
                                        None => {
                                            let elems: Vec<Expr> = (0..len)
                                                .map(|i| {
                                                    self.env.read(&format!(
                                                        "{name}.init[{i}]"
                                                    ))
                                                })
                                                .collect();
                                            self.mux_elems(&idx_expr, elems)
                                        }
                                    };
                                    self.oblig(
                                        "poison",
                                        cond,
                                        init.not(),
                                    );
                                }
                                return Ok(self.array_read(
                                    &name, elem, &idx_expr, &elem_ty, len,
                                ));
                            }
                            FieldKind::Batch { payload, .. } => {
                                // self.batch[i] entry read; family
                                // form self.batch[fam][i] handled
                                // by nested index below.
                                let (elem, idx_expr) =
                                    self.index_elem(&ix.index, cond)?;
                                let len = self.batch_len(&name, None, None);
                                let idx_int =
                                    bv_to_int_bounded(&idx_expr, 64);
                                self.oblig(
                                    "oob",
                                    cond,
                                    Expr::uge(idx_int, len),
                                );
                                self.shape("batch-entry-read");
                                let j = elem.unwrap_or(0);
                                if elem.is_some() {
                                    return Ok(self.batch_entry(
                                        &name, None, None, j, payload,
                                    ));
                                }
                                // Dynamic entry index: mux entries.
                                let cap = match &field.kind {
                                    FieldKind::Batch { cap, .. } => *cap,
                                    _ => unreachable!(),
                                };
                                let mut spec = Vec::new();
                                payload.leaves(&mut spec);
                                let leaves = spec
                                    .into_iter()
                                    .map(|(suffix, _)| {
                                        let elems: Vec<Expr> = (0..cap)
                                            .map(|j| {
                                                self.env.read(&format!(
                                                    "{name}.entry[{j}]{suffix}"
                                                ))
                                            })
                                            .collect();
                                        (suffix, self.mux_elems(&idx_expr, elems))
                                    })
                                    .collect();
                                return Ok(Val { ty: payload.clone(), leaves });
                            }
                            FieldKind::Pending { .. }
                            | FieldKind::Caller { .. } => {
                                return err(format!(
                                    "bare family element {name}[..] read outside formal subset (use slot/caller operations; named refusal)"
                                ));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        // Nested: self.batch[fam][i], self.slots[i].payload forms
        // fall through to value indexing.
        let base = self.expr(&ix.expr, cond)?;
        let (elem, idx_expr) = self.index_elem(&ix.index, cond)?;
        match &base.ty {
            Ty::Array(elem_ty, len) => {
                let (elem_ty, len) = ((**elem_ty).clone(), *len);
                // Drain values carry .len (Int): bound by it.
                if let Some(dlen) = base.leaves.get(".len") {
                    let idx_int = bv_to_int_bounded(&idx_expr, 64);
                    self.oblig("oob", cond, Expr::uge(idx_int, dlen.clone()));
                } else {
                    self.array_oob(cond, &idx_expr, len);
                }
                self.shape("array-index");
                let mut spec = Vec::new();
                elem_ty.leaves(&mut spec);
                let leaves = spec
                    .into_iter()
                    .map(|(suffix, sort)| {
                        let v = match elem {
                            Some(i) => base
                                .leaves
                                .get(&format!("[{i}]{suffix}"))
                                .cloned()
                                .unwrap_or_else(|| zero_expr(sort)),
                            None => {
                                let elems: Vec<Expr> = (0..len)
                                    .map(|i| {
                                        base.leaves
                                            .get(&format!("[{i}]{suffix}"))
                                            .cloned()
                                            .unwrap_or_else(|| zero_expr(sort))
                                    })
                                    .collect();
                                self.mux_elems(&idx_expr, elems)
                            }
                        };
                        (suffix, v)
                    })
                    .collect();
                Ok(Val { ty: elem_ty, leaves })
            }
            Ty::Int { bits: true, width, .. } => {
                // Bits indexing is not Rust; refuse.
                let _ = width;
                err("indexing Bits outside formal subset (use get; named refusal)")
            }
            _ => err(format!(
                "indexing {} outside formal subset (named refusal)",
                base.ty.describe()
            )),
        }
    }

    fn array_oob(&mut self, cond: &Expr, idx: &Expr, len: usize) {
        self.oblig(
            "oob",
            cond,
            Expr::uge(idx.clone(), Expr::bv(len as u128, 64)),
        );
    }

    fn array_read(
        &self,
        name: &str,
        elem: Option<usize>,
        idx: &Expr,
        elem_ty: &Ty,
        len: usize,
    ) -> Val {
        let mut spec = Vec::new();
        elem_ty.leaves(&mut spec);
        let leaves = spec
            .into_iter()
            .map(|(suffix, _)| {
                let v = match elem {
                    Some(i) => self.env.read(&format!("{name}[{i}]{suffix}")),
                    None => {
                        let elems: Vec<Expr> = (0..len)
                            .map(|i| self.env.read(&format!("{name}[{i}]{suffix}")))
                            .collect();
                        self.mux_elems(idx, elems)
                    }
                };
                (suffix, v)
            })
            .collect();
        Val { ty: elem_ty.clone(), leaves }
    }

    fn struct_expr(&mut self, s: &syn::ExprStruct, cond: &Expr) -> EncResult<Val> {
        let name = s
            .path
            .segments
            .last()
            .map(|seg| seg.ident.to_string())
            .unwrap_or_default();
        self.shape("struct-value");
        // Evaluate field values first: a bare struct literal
        // (`PacketBeat { payload: self.chunks, .. }`) carries
        // no generic arguments, so the struct's type
        // parameters must be inferred from the field values
        // exactly as Rust infers them. Resolving the bare
        // path alone substitutes same-named component/config
        // parameters (payload: T -> u64), producing a value
        // whose type drops the array leaves on any local
        // round-trip (PackCL deq returning None chunks in the
        // reference encoding while peek, inline, was right).
        let mut field_vals: Vec<(String, Val)> = Vec::new();
        for f in &s.fields {
            let fname = match &f.member {
                syn::Member::Named(id) => id.to_string(),
                syn::Member::Unnamed(i) => i.index.to_string(),
            };
            let v = self.expr(&f.expr, cond)?;
            field_vals.push((fname, v));
        }
        let rest_base = match &s.rest {
            Some(rest) => Some(self.expr(rest, cond)?),
            None => None,
        };
        let mut subst = self.subst.clone();
        if let Some(def) = self.world.structs.get(&name).cloned() {
            let mut inferred = Subst::default();
            for (fname, v) in &field_vals {
                if let Some((_, fty)) =
                    def.fields.iter().find(|(n, _)| n == fname)
                {
                    infer_subst(fty, &v.ty, self.cfg, &mut inferred, self.world);
                }
            }
            if let Some(base) = &rest_base {
                if let Ty::Struct(_, bfields) = &base.ty {
                    for (fname, fty) in &def.fields {
                        if let Some((_, aty)) =
                            bfields.iter().find(|(n, _)| n == fname)
                        {
                            infer_subst(
                                fty,
                                aty,
                                self.cfg,
                                &mut inferred,
                                self.world,
                            );
                        }
                    }
                }
            }
            // Inferred bindings for the struct's own parameters
            // override same-named ambient substitutions;
            // explicit generic arguments in the path still win
            // inside resolve_ty.
            for tp in &def.type_params {
                if let Some(t) = inferred.types.get(tp) {
                    subst.types.insert(tp.clone(), t.clone());
                }
            }
            for cp in &def.const_params {
                if let Some(v) = inferred.consts.get(cp) {
                    subst.consts.insert(cp.clone(), *v);
                }
            }
        }
        // Resolve struct type (generic args from path, else
        // inferred from field values above).
        let ty = resolve_ty(
            &syn::Type::Path(syn::TypePath {
                qself: None,
                path: s.path.clone(),
            }),
            self.cfg,
            &subst,
            self.world,
        )?;
        let fields = match &ty {
            Ty::Struct(_, fs) => fs.clone(),
            _ => return err(format!("struct literal {name} is not a struct type")),
        };
        let mut leaves = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for (fname, v) in &field_vals {
            seen.insert(fname.clone());
            let v = match fields.iter().find(|(n, _)| n == fname) {
                Some((_, fty)) => expand_none(v, fty),
                None => v.clone(),
            };
            v.with_prefix(&format!(".{fname}"), &mut leaves);
        }
        if let Some(base) = &rest_base {
            for (fname, _) in &fields {
                if !seen.contains(fname) {
                    let sub = base.sub(
                        &format!(".{fname}"),
                        fields
                            .iter()
                            .find(|(n, _)| n == fname)
                            .unwrap()
                            .1
                            .clone(),
                    );
                    sub.with_prefix(&format!(".{fname}"), &mut leaves);
                }
            }
        }
        // Every leaf of the resolved type must be present.
        // A missing leaf means the resolved type is not the
        // value's type (generic inference gap); zero-filling
        // here silently encoded a wrong value, so refuse by
        // name instead. Extra leaves are retained: operand
        // merging carries auxiliary leaves (e.g. drain
        // `.len`) that spec-keyed consumers ignore.
        let mut spec = Vec::new();
        ty.leaves(&mut spec);
        let missing: Vec<&str> = spec
            .iter()
            .map(|(suffix, _)| suffix.as_str())
            .filter(|suffix| !leaves.contains_key(*suffix))
            .collect();
        if !missing.is_empty() {
            let field_desc: Vec<String> = field_vals
                .iter()
                .map(|(fname, v)| {
                    format!(
                        "{fname}: {} leaves {:?}",
                        v.ty.describe(),
                        v.leaves.keys().collect::<Vec<_>>()
                    )
                })
                .collect();
            return err(format!(
                "struct literal {name}: leaves {missing:?} of resolved type {} missing from field values [{field_desc:?}] (named refusal)",
                ty.describe()
            ));
        }
        Ok(Val { ty, leaves })
    }

    fn macro_expr(&mut self, m: &syn::ExprMacro, cond: &Expr) -> EncResult<Val> {
        let name = m
            .mac
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default();
        match name.as_str() {
            // const_lit!(expr) (§1 Const<T>): transparent.
            "const_lit" => {
                let inner: syn::Expr = syn::parse2(m.mac.tokens.clone())
                    .map_err(|e| format!("const_lit! parse: {e}"))?;
                self.expr(&inner, cond)
            }
            "assert" | "debug_assert" => {
                self.shape("assert-macro");
                // assert!(cond, "msg", args...): first
                // top-level-comma argument is the condition.
                let cond_expr = first_macro_arg(&m.mac.tokens)
                    .ok_or_else(|| "assert! parse: empty".to_string())?;
                let v = self.expr(&cond_expr, cond)?;
                self.oblig("assert", cond, v.expr().not());
                Ok(Val::unit())
            }
            "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne" => {
                self.shape("assert-macro");
                let args = macro_args(&m.mac.tokens);
                if args.len() < 2 {
                    return err("assert_eq! with fewer than two arguments");
                }
                let a = self.expr(&args[0], cond)?;
                let b = self.expr(&args[1], cond)?;
                let eq = self.scalar_binary(
                    &syn::BinOp::Eq(Default::default()),
                    a,
                    b,
                    cond,
                )?;
                let viol = if name.contains("_ne") {
                    eq.expr()
                } else {
                    eq.expr().not()
                };
                self.oblig("assert", cond, viol);
                Ok(Val::unit())
            }
            "panic" | "unreachable" | "todo" | "unimplemented" => {
                self.shape("assert-macro");
                self.oblig("assert", cond, Expr::Bool(true));
                Ok(Val::unit())
            }
            "matches" => {
                let args = macro_args(&m.mac.tokens);
                if args.len() < 2 {
                    return err("matches! with fewer than two arguments");
                }
                let v = self.expr(&args[0], cond)?;
                // Second arg is a pattern; parse via match arm.
                let pat_text = quote::ToTokens::to_token_stream(&args[1]).to_string();
                let pat: syn::Pat = syn::parse::Parser::parse_str(
                    syn::Pat::parse_single,
                    &pat_text,
                )
                .map_err(|e| format!("matches! pattern: {e}"))?;
                let (c, _) = self.pattern_match(&pat, &v)?;
                Ok(Val::bool_v(c))
            }
            other => err(format!(
                "macro {other}! outside formal subset (named refusal)"
            )),
        }
    }

    /// Pattern match: (condition, bindings).
    fn pattern_match(
        &mut self,
        pat: &syn::Pat,
        val: &Val,
    ) -> EncResult<(Expr, Vec<(String, Val)>)> {
        match pat {
            syn::Pat::Wild(_) => Ok((Expr::Bool(true), Vec::new())),
            syn::Pat::Ident(p) => {
                if p.subpat.is_some() {
                    return err("binding @ pattern outside formal subset");
                }
                Ok((
                    Expr::Bool(true),
                    vec![(p.ident.to_string(), val.clone())],
                ))
            }
            syn::Pat::Tuple(t) => {
                let tys = match &val.ty {
                    Ty::Tuple(ts) => ts.clone(),
                    _ => return err("tuple pattern on non-tuple"),
                };
                let mut conds = Vec::new();
                let mut binds = Vec::new();
                for (i, p) in t.elems.iter().enumerate() {
                    let sub = val.sub(&format!(".{i}"), tys[i].clone());
                    let (c, b) = self.pattern_match(p, &sub)?;
                    conds.push(c);
                    binds.extend(b);
                }
                Ok((Expr::and(conds), binds))
            }
            syn::Pat::TupleStruct(t) => {
                let name = t
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                if name == "Some" {
                    let inner_ty = match &val.ty {
                        Ty::Option(inner) => (**inner).clone(),
                        _ => return err("Some pattern on non-Option"),
                    };
                    let is_some = val
                        .leaves
                        .get(".is_some")
                        .cloned()
                        .unwrap_or(Expr::Bool(false));
                    let inner = val.sub(".value", inner_ty);
                    if let Some(p) = t.elems.first() {
                        let (c, b) = self.pattern_match(p, &inner)?;
                        return Ok((Expr::and(vec![is_some, c]), b));
                    }
                    return Ok((is_some, Vec::new()));
                }
                // Enum variant pattern.
                if let Ty::Enum(_, variants) = &val.ty {
                    if let Some((vi, (_, tys))) = variants
                        .iter()
                        .enumerate()
                        .find(|(_, (n, _))| n == &name)
                    {
                        let tag = val
                            .leaves
                            .get(".tag")
                            .cloned()
                            .unwrap_or(Expr::bv(0, 8));
                        let mut conds =
                            vec![Expr::eq(tag, Expr::bv(vi as u128, 8))];
                        let mut binds = Vec::new();
                        for (j, p) in t.elems.iter().enumerate() {
                            let sub = val.sub(
                                &format!(".v{vi}.{j}"),
                                tys.get(j).cloned().unwrap_or(Ty::Unit),
                            );
                            let (c, b) = self.pattern_match(p, &sub)?;
                            conds.push(c);
                            binds.extend(b);
                        }
                        self.shape("enum-value");
                        return Ok((Expr::and(conds), binds));
                    }
                }
                // Tuple-struct pattern on a tuple value.
                if let Ty::Tuple(tys) = &val.ty {
                    let mut conds = Vec::new();
                    let mut binds = Vec::new();
                    for (i, p) in t.elems.iter().enumerate() {
                        let sub = val.sub(&format!(".{i}"), tys[i].clone());
                        let (c, b) = self.pattern_match(p, &sub)?;
                        conds.push(c);
                        binds.extend(b);
                    }
                    return Ok((Expr::and(conds), binds));
                }
                err(format!(
                    "tuple-struct pattern {name} outside formal subset (named refusal)"
                ))
            }
            syn::Pat::Struct(s) => {
                if let Ty::Enum(ename, variants) = &val.ty {
                    // Enum struct-variant pattern:
                    // `PeekCursor::At { idx }`.
                    let vname = s
                        .path
                        .segments
                        .last()
                        .map(|seg| seg.ident.to_string())
                        .unwrap_or_default();
                    let (vi, tys) = variants
                        .iter()
                        .enumerate()
                        .find(|(_, (n, _))| n == &vname)
                        .map(|(i, (_, ts))| (i, ts.clone()))
                        .ok_or_else(|| {
                            format!("enum variant {vname} not found")
                        })?;
                    let fnames = self
                        .world
                        .enums
                        .get(ename)
                        .and_then(|d| d.variant_fields.get(vi).cloned())
                        .unwrap_or_default();
                    let tag = val
                        .leaves
                        .get(".tag")
                        .cloned()
                        .unwrap_or(Expr::bv(0, 8));
                    let mut conds =
                        vec![Expr::eq(tag, Expr::bv(vi as u128, 8))];
                    let mut binds = Vec::new();
                    for f in &s.fields {
                        let fname = match &f.member {
                            syn::Member::Named(id) => id.to_string(),
                            syn::Member::Unnamed(i) => i.index.to_string(),
                        };
                        let j = fnames
                            .iter()
                            .position(|n| n.as_deref() == Some(&fname))
                            .ok_or_else(|| {
                                format!(
                                    "enum variant field {fname} not found"
                                )
                            })?;
                        let ty =
                            tys.get(j).cloned().unwrap_or(Ty::Unit);
                        let sub =
                            val.sub(&format!(".v{vi}.{j}"), ty);
                        let (c, b) = self.pattern_match(&f.pat, &sub)?;
                        conds.push(c);
                        binds.extend(b);
                    }
                    self.shape("enum-value");
                    return Ok((Expr::and(conds), binds));
                }
                let fields = match &val.ty {
                    Ty::Struct(_, fs) => fs.clone(),
                    _ => return err("struct pattern on non-struct"),
                };
                let mut conds = Vec::new();
                let mut binds = Vec::new();
                for f in &s.fields {
                    let fname = match &f.member {
                        syn::Member::Named(id) => id.to_string(),
                        syn::Member::Unnamed(i) => i.index.to_string(),
                    };
                    let ty = fields
                        .iter()
                        .find(|(n, _)| n == &fname)
                        .map(|(_, t)| t.clone())
                        .unwrap_or(Ty::Unit);
                    let sub = val.sub(&format!(".{fname}"), ty);
                    let (c, b) = self.pattern_match(&f.pat, &sub)?;
                    conds.push(c);
                    binds.extend(b);
                }
                Ok((Expr::and(conds), binds))
            }
            syn::Pat::Lit(l) => {
                let v = self.expr(
                    &syn::Expr::Lit(syn::ExprLit {
                        attrs: Vec::new(),
                        lit: l.lit.clone(),
                    }),
                    &Expr::Bool(true),
                )?;
                let (x, y) = unify(val.expr(), v.expr());
                Ok((Expr::eq(x, y), Vec::new()))
            }
            syn::Pat::Path(p) => {
                let name = p
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                if name == "None" {
                    let is_some = val
                        .leaves
                        .get(".is_some")
                        .cloned()
                        .unwrap_or(Expr::Bool(false));
                    return Ok((is_some.not(), Vec::new()));
                }
                if let Ty::Enum(_, variants) = &val.ty {
                    if let Some((vi, _)) =
                        variants.iter().enumerate().find(|(_, (n, _))| n == &name)
                    {
                        let tag = val
                            .leaves
                            .get(".tag")
                            .cloned()
                            .unwrap_or(Expr::bv(0, 8));
                        return Ok((
                            Expr::eq(tag, Expr::bv(vi as u128, 8)),
                            Vec::new(),
                        ));
                    }
                }
                if name == "true" || name == "false" {
                    return Ok((
                        Expr::eq(val.expr(), Expr::Bool(name == "true")),
                        Vec::new(),
                    ));
                }
                err(format!(
                    "path pattern {name} outside formal subset (named refusal)"
                ))
            }
            syn::Pat::Or(o) => {
                let mut conds = Vec::new();
                let mut binds = Vec::new();
                for p in &o.cases {
                    let (c, b) = self.pattern_match(p, val)?;
                    conds.push(c);
                    if binds.is_empty() {
                        binds = b;
                    }
                }
                Ok((Expr::or(conds), binds))
            }
            syn::Pat::Paren(p) => self.pattern_match(&p.pat, val),
            syn::Pat::Reference(r) => self.pattern_match(&r.pat, val),
            syn::Pat::Type(t) => self.pattern_match(&t.pat, val),
            syn::Pat::Rest(_) => Ok((Expr::Bool(true), Vec::new())),
            syn::Pat::Slice(_) => {
                err("slice pattern outside formal subset (named refusal)")
            }
            syn::Pat::Range(_) => {
                err("range pattern outside formal subset (named refusal)")
            }
            other => err(format!(
                "pattern form outside formal subset: {}",
                quote::ToTokens::to_token_stream(other)
            )),
        }
    }

    fn match_expr(&mut self, m: &syn::ExprMatch, cond: &Expr) -> EncResult<Val> {
        self.shape("match");
        let scrut = self.expr(&m.expr, cond)?;
        let mut result: Option<Val> = None;
        let mut remaining = Expr::Bool(true);
        for arm in &m.arms {
            let (pc, binds) = self.pattern_match(&arm.pat, &scrut)?;
            let mut arm_cond = Expr::and(vec![
                cond.clone(),
                remaining.clone(),
                pc.clone(),
            ]);
            for (name, v) in binds {
                self.define_local(&name, v, &arm_cond);
            }
            if let Some((_, guard)) = &arm.guard {
                let g = self.expr(guard, &arm_cond)?;
                arm_cond = Expr::and(vec![arm_cond, g.expr()]);
            }
            let v = self.expr(&arm.body, &arm_cond)?;
            result = Some(match result {
                None => {
                    let zero = Val::zero(v.ty.clone());
                    self.merge_val(&arm_cond, v, zero)
                }
                Some(prev) => self.merge_val(&arm_cond, v, prev),
            });
            remaining = Expr::and(vec![remaining, pc.not()]);
        }
        Ok(result.unwrap_or_else(Val::unit))
    }

    fn if_let_expr(
        &mut self,
        l: &syn::ExprLet,
        i: &syn::ExprIf,
        cond: &Expr,
    ) -> EncResult<Val> {
        self.shape("if-let");
        let v = self.expr(&l.expr, cond)?;
        let (pc, binds) = self.pattern_match(&l.pat, &v)?;
        let then_cond = Expr::and(vec![cond.clone(), pc.clone()]);
        for (name, bv) in binds {
            self.define_local(&name, bv, &then_cond);
        }
        let then_v = self.block_value(&i.then_branch, &then_cond)?;
        let else_v = match &i.else_branch {
            Some((_, e)) => {
                let else_cond = Expr::and(vec![cond.clone(), pc.clone().not()]);
                self.expr(e, &else_cond)?
            }
            None => Val::unit(),
        };
        Ok(self.merge_val(&pc, then_v, else_v))
    }
}

fn macro_args(tokens: &proc_macro2::TokenStream) -> Vec<syn::Expr> {
    // Split at top-level commas.
    let toks: Vec<proc_macro2::TokenTree> = tokens.clone().into_iter().collect();
    let mut groups: Vec<Vec<proc_macro2::TokenTree>> = vec![Vec::new()];
    for t in toks {
        match &t {
            proc_macro2::TokenTree::Punct(p) if p.as_char() == ',' => {
                groups.push(Vec::new());
            }
            _ => groups.last_mut().unwrap().push(t),
        }
    }
    groups
        .into_iter()
        .filter(|g| !g.is_empty())
        .filter_map(|g| {
            let ts: proc_macro2::TokenStream = g.into_iter().collect();
            syn::parse2::<syn::Expr>(ts).ok()
        })
        .collect()
}

fn first_macro_arg(tokens: &proc_macro2::TokenStream) -> Option<syn::Expr> {
    macro_args(tokens).into_iter().next()
}

impl<'a> Lower<'a> {
    /// Place receiver: (field, elem, index expr) for
    /// self.field / self.field[idx]; None otherwise.
    fn field_place(
        &mut self,
        e: &syn::Expr,
        cond: &Expr,
    ) -> EncResult<Option<(String, Option<usize>, Option<Expr>)>> {
        match e {
            syn::Expr::Field(f) => {
                if let syn::Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") && self.read_local("self").is_none() {
                        if let syn::Member::Named(id) = &f.member {
                            return Ok(Some((id.to_string(), None, None)));
                        }
                    }
                }
                Ok(None)
            }
            syn::Expr::Index(ix) => {
                if let Some((field, _, _)) = self.field_place(&ix.expr, cond)? {
                    let (elem, idx_expr) = self.index_elem(&ix.index, cond)?;
                    // OOB obligation for family indexing.
                    if let Ok(f) = self.field(&field) {
                        if let Some(flen) = self.family_len_of(f) {
                            self.array_oob(cond, &idx_expr, flen);
                        }
                    }
                    return Ok(Some((
                        field,
                        elem,
                        if elem.is_none() { Some(idx_expr) } else { None },
                    )));
                }
                Ok(None)
            }
            syn::Expr::Paren(p) => self.field_place(&p.expr, cond),
            syn::Expr::Group(g) => self.field_place(&g.expr, cond),
            syn::Expr::Path(p) => {
                // Helper &mut parameter aliasing a field.
                let id = p.path.segments.last().unwrap().ident.to_string();
                if let Some(prefix) = self.aliases.get(&self.mangle(&id)).cloned() {
                    // Prefix is a field leaf prefix; recover field
                    // name (strip [i] suffix).
                    let field = prefix
                        .split('[')
                        .next()
                        .unwrap_or(&prefix)
                        .to_string();
                    let elem = if prefix.contains('[') {
                        prefix
                            .split('[')
                            .nth(1)
                            .and_then(|s| s.trim_end_matches(']').parse().ok())
                    } else {
                        None
                    };
                    if self.field(&field).is_ok() {
                        return Ok(Some((field, elem, None)));
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn method_call(
        &mut self,
        mc: &syn::ExprMethodCall,
        cond: &Expr,
    ) -> EncResult<Val> {
        let mname = mc.method.to_string();
        // self.plain_method(args)
        if let syn::Expr::Path(p) = &*mc.receiver {
            if p.path.is_ident("self") && self.read_local("self").is_none() {
                if let Some(m) = self
                    .comp
                    .methods
                    .iter()
                    .find(|m| m.name == mname && m.kind == MethodKind::Plain && m.usable)
                    .cloned()
                {
                    let arg_exprs: Vec<syn::Expr> =
                        mc.args.iter().cloned().collect();
                    return self.call_plain_method(&m, &arg_exprs, cond);
                }
                // self.cfg_<field>() (§1 Const<T>): const read of
                // a plain (config) field; encodes as the config
                // value, non-touching in the summary scan.
                if let Some(field) = mname.strip_prefix("cfg_") {
                    if mc.args.is_empty() {
                        if let Ok(f) = self.field(field) {
                            if matches!(f.kind, FieldKind::Plain { .. }) {
                                let e: syn::Expr =
                                    syn::parse_str(&format!("self.{field}")).unwrap();
                                return self.expr(&e, cond);
                            }
                            return err(format!(
                                "self.cfg_{field}() mints a Const<T> from a non-plain field; Const<T> is minted only from plain (config) fields, const generics, and literals (spec §1)"
                            ));
                        }
                    }
                }
                return err(format!(
                    "method self.{mname} outside formal subset (named refusal)"
                ));
            }
        }
        // Field place receiver.
        if let Some((field, elem, idx)) = self.field_place(&mc.receiver, cond)? {
            let f = self.field(&field)?.clone();
            match &f.kind {
                FieldKind::Pending { .. } => {
                    let arg = if mname == "set" {
                        Some(self.expr(&mc.args[0], cond)?)
                    } else {
                        None
                    };
                    return self.slot_op(
                        &field,
                        elem,
                        idx.as_ref(),
                        &mname,
                        arg,
                        cond,
                    );
                }
                FieldKind::Batch { .. } => {
                    let arg = if mname == "push" {
                        Some(self.expr(&mc.args[0], cond)?)
                    } else {
                        None
                    };
                    return self.batch_op(
                        &field,
                        elem,
                        idx.as_ref(),
                        &mname,
                        arg,
                        cond,
                    );
                }
                FieldKind::Next { .. } => {
                    let arg = if mname == "set" {
                        Some(self.expr(&mc.args[0], cond)?)
                    } else {
                        None
                    };
                    return self.next_op(&field, &mname, arg, cond);
                }
                FieldKind::Caller { .. } => {
                    // Evaluate argument for obligations/effects
                    // and contract composition / hierarchy
                    // inlining (the value is the callee's arg).
                    let arg = if !mc.args.is_empty() {
                        Some(self.expr(&mc.args[0], cond)?)
                    } else {
                        None
                    };
                    return self.caller_op(
                        &field,
                        elem,
                        idx.as_ref(),
                        &mname,
                        cond,
                        arg,
                    );
                }
                FieldKind::State { ty, poison } => {
                    // Poison get/set/is_init on scalar or element.
                    if *poison && matches!(mname.as_str(), "get" | "set" | "is_init") {
                        return self.poison_op(
                            &field, elem, idx.as_ref(), ty, &mname, mc, cond,
                        );
                    }
                    // Value method on state field.
                    let base = match elem {
                        Some(i) => {
                            let elem_ty = match ty {
                                Ty::Array(t, _) => (**t).clone(),
                                _ => ty.clone(),
                            };
                            self.read_leaves(&format!("{field}[{i}]"), &elem_ty)
                        }
                        None => {
                            if let Some(ix) = &idx {
                                let (elem_ty, len) = match ty {
                                    Ty::Array(t, n) => ((**t).clone(), *n),
                                    _ => (ty.clone(), 1),
                                };
                                self.array_read(&field, None, ix, &elem_ty, len)
                            } else {
                                self.read_leaves(&field, ty)
                            }
                        }
                    };
                    let place_prefix = match elem {
                        Some(i) => format!("{field}[{i}]"),
                        None => field.clone(),
                    };
                    return self.value_method(
                        base,
                        Some(place_prefix),
                        &mname,
                        mc,
                        cond,
                    );
                }
                FieldKind::Plain { .. } => {
                    let base = self.field_expr(
                        &syn::ExprField {
                            attrs: Vec::new(),
                            base: Box::new(syn::parse_str::<syn::Expr>("self").unwrap()),
                            dot_token: Default::default(),
                            member: syn::Member::Named(
                                syn::Ident::new(&field, proc_macro2::Span::call_site()),
                            ),
                        },
                        cond,
                    )?;
                    return self.value_method(base, None, &mname, mc, cond);
                }
                FieldKind::Probe { .. } => {
                    return err(format!(
                        "probe field {field} method {mname} in checked code (probe layers, spec §1): probes are excluded from the formal encoding and never feed design logic (named refusal)"
                    ));
                }
            }
        }
        // Local place receiver (for mutating Bits/Option methods).
        let local_place = match &*mc.receiver {
            syn::Expr::Path(p) => {
                let id = p.path.segments.last().unwrap().ident.to_string();
                if self.read_local(&id).is_some() {
                    Some(self.mangle(&id))
                } else {
                    self.aliases.get(&self.mangle(&id)).cloned()
                }
            }
            syn::Expr::Field(f) => {
                // local.field place
                if let syn::Expr::Path(p) = &*f.base {
                    let id = p.path.segments.last().unwrap().ident.to_string();
                    if let syn::Member::Named(m) = &f.member {
                        if self.read_local(&id).is_some() {
                            Some(format!("{}.{}", self.mangle(&id), m))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        let base = self.expr(&mc.receiver, cond)?;
        self.value_method(base, local_place, &mname, mc, cond)
    }

    fn poison_op(
        &mut self,
        field: &str,
        elem: Option<usize>,
        idx: Option<&Expr>,
        ty: &Ty,
        op: &str,
        mc: &syn::ExprMethodCall,
        cond: &Expr,
    ) -> EncResult<Val> {
        let (elem_ty, len) = match ty {
            Ty::Array(t, n) => ((**t).clone(), *n),
            _ => (ty.clone(), 1),
        };
        let init_expr = match (elem, idx) {
            (Some(i), _) => self.env.read(&format!("{field}.init[{i}]")),
            (None, Some(ix)) => {
                let elems: Vec<Expr> = (0..len)
                    .map(|i| self.env.read(&format!("{field}.init[{i}]")))
                    .collect();
                self.mux_elems(ix, elems)
            }
            _ => self.env.read(&format!("{field}.init")),
        };
        match op {
            "is_init" => Ok(Val::bool_v(init_expr)),
            "get" => {
                self.shape("poison-get");
                self.oblig("poison", cond, init_expr.not());
                Ok(match (elem, idx) {
                    (Some(i), _) => {
                        self.read_leaves(&format!("{field}[{i}]"), &elem_ty)
                    }
                    (None, Some(ix)) => {
                        self.array_read(field, None, ix, &elem_ty, len)
                    }
                    _ => self.read_leaves(field, &elem_ty),
                })
            }
            "set" => {
                self.shape("poison-set");
                let v = self.expr(&mc.args[0], cond)?;
                self.shape("state-write");
                match (elem, idx) {
                    (Some(i), _) => {
                        self.write_leaves(&format!("{field}[{i}]"), &v, cond);
                        self.env.assign_if(
                            &format!("{field}.init[{i}]"),
                            cond.clone(),
                            Expr::Bool(true),
                        );
                    }
                    (None, Some(ix)) => {
                        for i in 0..len {
                            let c = Expr::and(vec![
                                cond.clone(),
                                Expr::eq(ix.clone(), Expr::bv(i as u128, 64)),
                            ]);
                            self.write_leaves(&format!("{field}[{i}]"), &v, &c);
                            self.env.assign_if(
                                &format!("{field}.init[{i}]"),
                                c,
                                Expr::Bool(true),
                            );
                        }
                    }
                    _ => {
                        self.write_leaves(field, &v, cond);
                        self.env.assign_if(
                            &format!("{field}.init"),
                            cond.clone(),
                            Expr::Bool(true),
                        );
                    }
                }
                Ok(Val::unit())
            }
            _ => unreachable!(),
        }
    }

    fn value_method(
        &mut self,
        base: Val,
        place: Option<String>,
        mname: &str,
        mc: &syn::ExprMethodCall,
        cond: &Expr,
    ) -> EncResult<Val> {
        let arg = |this: &mut Self, i: usize| -> EncResult<Val> {
            this.expr(&mc.args[i], cond)
        };
        match mname {
            "clone" => Ok(base),
            "into" => Ok(base),
            // Const<T> extraction/casts (§1) are transparent
            // (get with an argument is Bits/slice indexing and
            // keeps its own arms below).
            "get" if mc.args.is_empty() => Ok(base),
            "as_usize" | "as_u64" | "as_i64" if mc.args.is_empty() => {
                let ty = Ty::Int {
                    width: 64,
                    signed: mname == "as_i64",
                    bits: false,
                };
                Ok(Val::scalar(ty, base.expr()))
            }
            "is_some" | "is_none" => {
                self.shape("option-test");
                let is_some = base
                    .leaves
                    .get(".is_some")
                    .cloned()
                    .unwrap_or(Expr::Bool(false));
                Ok(Val::bool_v(if mname == "is_some" {
                    is_some
                } else {
                    is_some.not()
                }))
            }
            "unwrap" | "expect" => {
                self.shape("option-unwrap");
                let is_some = base
                    .leaves
                    .get(".is_some")
                    .cloned()
                    .unwrap_or(Expr::Bool(false));
                self.oblig("option-unwrap", cond, is_some.not());
                let inner = match &base.ty {
                    Ty::Option(t) => (**t).clone(),
                    _ => return err("unwrap on non-Option outside formal subset"),
                };
                Ok(base.sub(".value", inner))
            }
            "unwrap_or" | "unwrap_or_default" => {
                let inner = match &base.ty {
                    Ty::Option(t) => (**t).clone(),
                    _ => return err("unwrap_or on non-Option"),
                };
                let is_some = base
                    .leaves
                    .get(".is_some")
                    .cloned()
                    .unwrap_or(Expr::Bool(false));
                let some_v = base.sub(".value", inner.clone());
                let none_v = if mname == "unwrap_or" {
                    arg(self, 0)?
                } else {
                    Val::zero(inner)
                };
                Ok(self.merge_val(&is_some, some_v, none_v))
            }
            "take" => {
                // Option::take on a place.
                let inner = match &base.ty {
                    Ty::Option(t) => (**t).clone(),
                    _ => return err("take on non-Option outside formal subset"),
                };
                if let Some(prefix) = &place {
                    self.env.assign_if(
                        &format!("{prefix}.is_some"),
                        cond.clone(),
                        Expr::Bool(false),
                    );
                }
                let _ = inner;
                Ok(base)
            }
            "is_zero" => {
                let w = base.ty.width().unwrap_or(64);
                Ok(Val::bool_v(Expr::eq(base.expr(), Expr::bv(0, w))))
            }
            "to_u64" | "to_u128" => {
                self.shape("bits-convert");
                let w = if mname == "to_u64" { 64 } else { 128 };
                Ok(Val::scalar(
                    Ty::Int { width: w, signed: false, bits: false },
                    coerce(base.expr(), Sort::Bv(w)),
                ))
            }
            "to_i128" => {
                self.shape("bits-convert");
                let w = base.ty.width().unwrap_or(64);
                let e = if w < 128 {
                    base.expr().sext(128)
                } else {
                    coerce(base.expr(), Sort::Bv(128))
                };
                Ok(Val::scalar(
                    Ty::Int { width: 128, signed: true, bits: false },
                    e,
                ))
            }
            "to_bool" => {
                let w = base.ty.width().unwrap_or(1);
                Ok(Val::bool_v(Expr::eq(
                    base.expr(),
                    Expr::bv(0, w),
                )
                .not()))
            }
            "width" => Ok(Val::scalar(
                Ty::Int { width: 64, signed: false, bits: false },
                Expr::bv(base.ty.width().unwrap_or(0) as u128, 64),
            )),
            "get" => {
                // Bits::get(i) or array get(i) (Option in Rust
                // for slices; corpus uses Bits form).
                if base.ty.is_bits() {
                    self.shape("bits-get");
                    let i = arg(self, 0)?;
                    let w = base.ty.width().unwrap();
                    self.oblig(
                        "oob",
                        cond,
                        Expr::uge(
                            coerce(i.expr(), Sort::Bv(64)),
                            Expr::bv(w as u128, 64),
                        ),
                    );
                    let amt = coerce(i.expr(), Sort::Bv(w));
                    let bit = Expr::bvand(
                        Expr::lshr(base.expr(), amt),
                        Expr::bv(1, w),
                    );
                    return Ok(Val::bool_v(Expr::eq(bit, Expr::bv(1, w))));
                }
                err("get method on non-Bits outside formal subset (named refusal)")
            }
            "set" => {
                // Bits::set(i, v) on a place.
                if base.ty.is_bits() {
                    self.shape("bits-set");
                    let i = arg(self, 0)?;
                    let v = arg(self, 1)?;
                    let w = base.ty.width().unwrap();
                    self.oblig(
                        "oob",
                        cond,
                        Expr::uge(
                            coerce(i.expr(), Sort::Bv(64)),
                            Expr::bv(w as u128, 64),
                        ),
                    );
                    let amt = coerce(i.expr(), Sort::Bv(w));
                    let mask = Expr::shl(Expr::bv(1, w), amt);
                    let cleared = Expr::bvand(
                        base.expr(),
                        Expr::BvNot(Box::new(mask.clone())),
                    );
                    let new = Expr::ite(
                        v.expr(),
                        Expr::bvor(cleared.clone(), mask),
                        cleared,
                    );
                    if let Some(prefix) = &place {
                        self.env.assign_if(prefix, cond.clone(), new);
                    } else {
                        return err("Bits::set on a temporary outside formal subset");
                    }
                    return Ok(Val::unit());
                }
                err("set method on non-Bits value outside formal subset")
            }
            "slice" | "zext" | "sext" | "sign_extend" | "concat" => {
                self.shape(match mname {
                    "slice" => "bits-slice",
                    "concat" => "bits-concat",
                    _ => "bits-extend",
                });
                let turbo = mc
                    .turbofish
                    .as_ref()
                    .map(|t| {
                        t.args
                            .iter()
                            .filter_map(|a| generic_arg_const(a, self.cfg, &self.subst, self.world))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let w = base.ty.width().unwrap_or(64);
                match mname {
                    "slice" => {
                        let m = turbo.first().copied().unwrap_or(1) as u32;
                        if m == 0 || m > w {
                            return err(format!(
                                "Bits slice::<{m}> of Bits<{w}> outside formal subset (named refusal)"
                            ));
                        }
                        let lo_v = arg(self, 0)?;
                        let lo = const_of_expr(&lo_v.expr()).unwrap_or(0) as u32;
                        self.oblig(
                            "oob",
                            cond,
                            Expr::ugt(
                                coerce(lo_v.expr(), Sort::Bv(64)),
                                Expr::bv((w - m) as u128, 64),
                            ),
                        );
                        Ok(Val::scalar(
                            Ty::Int { width: m, signed: false, bits: true },
                            Expr::Extract(
                                Box::new(base.expr()),
                                lo + m - 1,
                                lo,
                            ),
                        ))
                    }
                    "concat" => {
                        let other = arg(self, 0)?;
                        let ow = other.ty.width().unwrap_or(64);
                        let r = turbo.first().copied().unwrap_or((w + ow) as i64) as u32;
                        let cat = Expr::Concat(
                            Box::new(base.expr()),
                            Box::new(other.expr()),
                        );
                        Ok(Val::scalar(
                            Ty::Int { width: r, signed: false, bits: true },
                            coerce(cat, Sort::Bv(r)),
                        ))
                    }
                    _ => {
                        let m = turbo.first().copied().unwrap_or(w as i64) as u32;
                        let e = if mname == "zext" {
                            coerce(base.expr(), Sort::Bv(m))
                        } else {
                            coerce_signed(base.expr(), true, Sort::Bv(m))
                        };
                        Ok(Val::scalar(
                            Ty::Int { width: m, signed: false, bits: true },
                            e,
                        ))
                    }
                }
            }
            "wrapping_add" | "wrapping_sub" | "wrapping_mul" | "wrapping_neg"
            | "saturating_add" | "saturating_sub" | "saturating_mul"
            | "checked_add" | "checked_sub" | "checked_mul"
            | "wrapping_shl" | "wrapping_shr" | "saturating_shl"
            | "saturating_shr" => {
                self.shape(if mname.starts_with("wrapping") {
                    "wrapping-arithmetic"
                } else if mname.starts_with("saturating") {
                    "saturating-arithmetic"
                } else {
                    "checked-arithmetic"
                });
                let width = base.ty.width().unwrap_or(64);
                let signed = base.ty.is_signed();
                let ty = base.ty.clone();
                if mname == "wrapping_neg" {
                    return Ok(Val::scalar(
                        ty,
                        Expr::BvNeg(Box::new(base.expr())),
                    ));
                }
                let other = arg(self, 0)?;
                if mname.ends_with("_shl") || mname.ends_with("_shr") {
                    // wrapping shift masks amount modulo width.
                    let amt64 = coerce(other.expr(), Sort::Bv(64));
                    let masked = Expr::urem(amt64, Expr::bv(width as u128, 64));
                    let amt = coerce(masked, Sort::Bv(width));
                    let e = if mname.ends_with("_shl") {
                        Expr::shl(base.expr(), amt)
                    } else if signed {
                        Expr::ashr(base.expr(), amt)
                    } else {
                        Expr::lshr(base.expr(), amt)
                    };
                    return Ok(Val::scalar(ty, e));
                }
                let (x, y) = unify_signed(
                    base.expr(),
                    adapt_literal(other.expr(), &base.expr()),
                    signed,
                );
                let plain = match &mname[mname.find('_').unwrap() + 1..] {
                    "add" => Expr::add(x.clone(), y.clone()),
                    "sub" => Expr::sub(x.clone(), y.clone()),
                    _ => Expr::mul(x.clone(), y.clone()),
                };
                if mname.starts_with("wrapping") {
                    return Ok(Val::scalar(ty, plain));
                }
                // Overflow condition for saturating/checked.
                let mut probe = Lower {
                    comp: self.comp,
                    world: self.world,
                    cfg: self.cfg,
                    env: Env::new(),
                    constraints: Vec::new(),
                    obligations: BTreeMap::new(),
                    shapes: BTreeSet::new(),
                    inputs: Vec::new(),
                    input_names: BTreeSet::new(),
                    local_tys: BTreeMap::new(),
                    concrete: BTreeMap::new(),
                    params: BTreeSet::new(),
                    aliases: BTreeMap::new(),
                    prefix: String::new(),
                    subst: Subst::default(),
                    returned: Expr::Bool(false),
                    ret_val: None,
                    ret_ty: Ty::Unit,
                    loop_flags: Vec::new(),
                    caller_sites: BTreeMap::new(),
                    caller_site_records: Vec::new(),
                    current_action: String::new(),
                    call_counter: 0,
                    helper_depth: 0,
                    oblig_prefix: String::new(),
                    suppress_obligations: false,
                    in_guard: false,
                };
                let opname = &mname[mname.find('_').unwrap() + 1..];
                probe.arith_oblig(opname, &x, &y, &plain, width, signed, &Expr::Bool(true));
                let overflow = Expr::or(
                    probe
                        .obligations
                        .values()
                        .flat_map(|v| v.iter().cloned())
                        .collect(),
                );
                if mname.starts_with("checked") {
                    let mut leaves = BTreeMap::new();
                    leaves.insert(".is_some".to_string(), overflow.not());
                    leaves.insert(".value".to_string(), plain);
                    return Ok(Val {
                        ty: Ty::Option(Box::new(ty)),
                        leaves,
                    });
                }
                // Saturating: clamp to MIN/MAX by direction.
                let (min_v, max_v) = if signed {
                    (
                        Expr::bv(1u128 << (width - 1), width),
                        Expr::bv((1u128 << (width - 1)) - 1, width),
                    )
                } else {
                    (Expr::bv(0, width), Expr::bv(u128::MAX, width))
                };
                let goes_high = match opname {
                    "add" => {
                        if signed {
                            Expr::sge(y.clone(), Expr::bv(0, width))
                        } else {
                            Expr::Bool(true)
                        }
                    }
                    "sub" => {
                        if signed {
                            Expr::slt(y.clone(), Expr::bv(0, width))
                        } else {
                            Expr::Bool(false)
                        }
                    }
                    _ => {
                        // mul: sign of product
                        if signed {
                            Expr::eq(
                                Expr::slt(x.clone(), Expr::bv(0, width)),
                                Expr::slt(y.clone(), Expr::bv(0, width)),
                            )
                        } else {
                            Expr::Bool(true)
                        }
                    }
                };
                let clamped = Expr::ite(goes_high, max_v, min_v);
                Ok(Val::scalar(
                    ty,
                    Expr::ite(overflow, clamped, plain),
                ))
            }
            "min" | "max" | "clamp" => {
                let signed = base.ty.is_signed();
                let width = base.ty.width().unwrap_or(64);
                let lt = |a: Expr, b: Expr| {
                    if signed {
                        Expr::slt(a, b)
                    } else {
                        Expr::ult(a, b)
                    }
                };
                let other = arg(self, 0)?;
                let (x, y) = unify_signed(base.expr(), other.expr(), signed);
                let mut r = if mname == "min" {
                    Expr::ite(lt(x.clone(), y.clone()), x, y)
                } else {
                    Expr::ite(lt(x.clone(), y.clone()), y, x)
                };
                if mname == "clamp" {
                    let hi = arg(self, 1)?;
                    let hi = coerce_signed(hi.expr(), signed, Sort::Bv(width));
                    r = Expr::ite(lt(r.clone(), hi.clone()), r, hi);
                }
                Ok(Val::scalar(base.ty.clone(), r))
            }
            "abs" | "unsigned_abs" | "abs_diff" => {
                let width = base.ty.width().unwrap_or(64);
                let neg = Expr::BvNeg(Box::new(base.expr()));
                let is_neg = Expr::slt(base.expr(), Expr::bv(0, width));
                if mname == "abs_diff" {
                    let other = arg(self, 0)?;
                    let (x, y) = unify(base.expr(), other.expr());
                    return Ok(Val::scalar(
                        Ty::Int { width, signed: false, bits: false },
                        Expr::ite(
                            Expr::uge(x.clone(), y.clone()),
                            Expr::sub(x.clone(), y.clone()),
                            Expr::sub(y, x),
                        ),
                    ));
                }
                let ty = if mname == "unsigned_abs" {
                    Ty::Int { width, signed: false, bits: false }
                } else {
                    base.ty.clone()
                };
                if mname == "abs" {
                    self.oblig(
                        "overflow",
                        cond,
                        Expr::eq(
                            base.expr(),
                            Expr::bv(1u128 << (width - 1), width),
                        ),
                    );
                }
                Ok(Val::scalar(ty, Expr::ite(is_neg, neg, base.expr())))
            }
            "count_ones" | "count_zeros" | "leading_zeros" | "trailing_zeros"
            | "is_power_of_two" => {
                let width = base.ty.width().unwrap_or(64);
                let x = base.expr();
                let bit = |i: u32| {
                    Expr::bvand(
                        Expr::lshr(x.clone(), Expr::bv(i as u128, width)),
                        Expr::bv(1, width),
                    )
                };
                let out_ty = Ty::Int { width: 32, signed: false, bits: false };
                match mname {
                    "count_ones" | "count_zeros" => {
                        let mut acc = Expr::bv(0, 32);
                        for i in 0..width {
                            acc = Expr::add(
                                acc,
                                coerce(bit(i), Sort::Bv(32)),
                            );
                        }
                        if mname == "count_zeros" {
                            acc = Expr::sub(Expr::bv(width as u128, 32), acc);
                        }
                        Ok(Val::scalar(out_ty, acc))
                    }
                    "leading_zeros" | "trailing_zeros" => {
                        let mut acc = Expr::bv(width as u128, 32);
                        let order: Vec<u32> = if mname == "leading_zeros" {
                            (0..width).collect()
                        } else {
                            (0..width).rev().collect()
                        };
                        for (pos, i) in order.iter().enumerate() {
                            let is_one =
                                Expr::eq(bit(*i), Expr::bv(1, width));
                            acc = Expr::ite(
                                is_one,
                                Expr::bv(pos as u128, 32),
                                acc,
                            );
                        }
                        // ite chain above picks the last match in
                        // iteration order; order chosen so the
                        // first set bit from the relevant end
                        // wins by being applied last.
                        Ok(Val::scalar(out_ty, acc))
                    }
                    _ => Ok(Val::bool_v(Expr::and(vec![
                        Expr::eq(x.clone(), Expr::bv(0, width)).not(),
                        Expr::eq(
                            Expr::bvand(
                                x.clone(),
                                Expr::sub(x, Expr::bv(1, width)),
                            ),
                            Expr::bv(0, width),
                        ),
                    ]))),
                }
            }
            "len" => {
                if let Some(dlen) = base.leaves.get(".len") {
                    return Ok(Val::scalar(
                        Ty::Int { width: 64, signed: false, bits: false },
                        int_to_bv_bounded(dlen, 64, 64),
                    ));
                }
                match &base.ty {
                    Ty::Array(_, n) => Ok(Val::scalar(
                        Ty::Int { width: 64, signed: false, bits: false },
                        Expr::bv(*n as u128, 64),
                    )),
                    _ => err("len method outside formal subset"),
                }
            }
            "is_empty" => {
                if let Some(dlen) = base.leaves.get(".len") {
                    return Ok(Val::bool_v(Expr::eq(dlen.clone(), Expr::int(0))));
                }
                err("is_empty method outside formal subset")
            }
            "iter" | "as_slice" | "into_iter" => Ok(base),
            "then_some" => {
                let v = arg(self, 0)?;
                let mut leaves = BTreeMap::new();
                leaves.insert(".is_some".to_string(), base.expr());
                v.with_prefix(".value", &mut leaves);
                Ok(Val {
                    ty: Ty::Option(Box::new(v.ty.clone())),
                    leaves,
                })
            }
            "map" | "and_then" | "filter" | "then" => err(format!(
                "closure method {mname} outside formal subset (named refusal)"
            )),
            other => {
                // Plain helper method on a struct value, or a
                // free helper named like a method.
                if let Some(fdef) = self.world.find_fn(other).cloned() {
                    let arg_exprs: Vec<syn::Expr> =
                        mc.args.iter().cloned().collect();
                    return self.call_helper(&fdef, &arg_exprs, Some(base), cond, None);
                }
                err(format!(
                    "method call {other} on {} outside formal subset (named refusal)",
                    base.ty.describe()
                ))
            }
        }
    }

    fn call_expr(&mut self, c: &syn::ExprCall, cond: &Expr) -> EncResult<Val> {
        let (segs, turbo) = match &*c.func {
            syn::Expr::Path(p) => {
                let segs: Vec<String> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                let turbo = p.path.segments.last().and_then(|seg| match &seg.arguments {
                    syn::PathArguments::AngleBracketed(ab) => Some(
                        ab.args
                            .iter()
                            .filter_map(|a| generic_arg_const(a, self.cfg, &self.subst, self.world))
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                });
                (segs, turbo)
            }
            _ => {
                return err(
                    "call of non-path function outside formal subset (named refusal)",
                )
            }
        };
        let last = segs.last().cloned().unwrap_or_default();
        let arg_exprs: Vec<syn::Expr> = c.args.iter().cloned().collect();
        match last.as_str() {
            "Some" => {
                self.shape("option-value");
                let v = self.expr(&arg_exprs[0], cond)?;
                let mut leaves = BTreeMap::new();
                leaves.insert(".is_some".to_string(), Expr::Bool(true));
                v.with_prefix(".value", &mut leaves);
                return Ok(Val {
                    ty: Ty::Option(Box::new(v.ty.clone())),
                    leaves,
                });
            }
            "Ok" | "Err" => {
                return err("Result value outside formal subset (named refusal)")
            }
            "from_u64" | "from_u128" | "from_bool" => {
                self.shape("bits-construct");
                // Width from turbofish on Bits segment or subst.
                let w = segs
                    .iter()
                    .position(|s| s == "Bits")
                    .and_then(|_| {
                        if let syn::Expr::Path(p) = &*c.func {
                            p.path.segments.iter().find(|s| s.ident == "Bits").and_then(|seg| {
                                match &seg.arguments {
                                    syn::PathArguments::AngleBracketed(ab) => ab
                                        .args
                                        .iter()
                                        .find_map(|a| generic_arg_const(a, self.cfg, &self.subst, self.world)),
                                    _ => None,
                                }
                            })
                        } else {
                            None
                        }
                    })
                    .unwrap_or(64) as u32;
                let v = self.expr(&arg_exprs[0], cond)?;
                return Ok(Val::scalar(
                    Ty::Int { width: w, signed: false, bits: true },
                    coerce(v.expr(), Sort::Bv(w)),
                ));
            }
            _ => {}
        }
        // Enum tuple variant: Enum::Variant(args) or Variant(args).
        let enum_name = if segs.len() >= 2 {
            Some(segs[segs.len() - 2].clone())
        } else {
            self.world
                .enums
                .iter()
                .find(|(_, def)| def.variants.iter().any(|(n, _)| n == &last))
                .map(|(n, _)| n.clone())
        };
        if let Some(ename) = enum_name {
            if let Some(def) = self.world.enums.get(&ename).cloned() {
                if let Some((vi, _)) =
                    def.variants.iter().enumerate().find(|(_, (n, _))| n == &last)
                {
                    self.shape("enum-value");
                    let ty = resolve_ty(
                        &syn::parse_str::<syn::Type>(&ename).unwrap(),
                        self.cfg,
                        &self.subst,
                        self.world,
                    )?;
                    let mut payload = Vec::new();
                    for a in &arg_exprs {
                        payload.push(self.expr(a, cond)?);
                    }
                    return Ok(self.enum_val(ty, vi, payload));
                }
            }
        }
        // Tuple-struct constructor.
        if let Some(def) = self.world.structs.get(&last).cloned() {
            if def.tuple_fields.is_some() {
                self.shape("tuple-struct-value");
                let mut leaves = BTreeMap::new();
                let mut tys = Vec::new();
                for (i, a) in arg_exprs.iter().enumerate() {
                    let v = self.expr(a, cond)?;
                    tys.push(v.ty.clone());
                    v.with_prefix(&format!(".{i}"), &mut leaves);
                }
                return Ok(Val { ty: Ty::Tuple(tys), leaves });
            }
        }
        // Plain component method via Self::m(...)
        if segs.first().map(|s| s.as_str()) == Some("Self") {
            if let Some(m) = self
                .comp
                .methods
                .iter()
                .find(|m| m.name == last && m.kind == MethodKind::Plain && m.usable)
                .cloned()
            {
                return self.call_plain_method(&m, &arg_exprs, cond);
            }
        }
        // Free helper (pure::f or f).
        if let Some(fdef) = self.world.find_fn(&last).cloned() {
            return self.call_helper(&fdef, &arg_exprs, None, cond, turbo);
        }
        err(format!(
            "call to {last} outside formal subset (named refusal)"
        ))
    }

    fn call_plain_method(
        &mut self,
        m: &Method,
        arg_exprs: &[syn::Expr],
        cond: &Expr,
    ) -> EncResult<Val> {
        self.shape("pure-helper-inline");
        if self.helper_depth >= 16 {
            return err("helper inlining depth exceeded (recursive helper outside formal subset)");
        }
        let mut arg_vals = Vec::new();
        for a in arg_exprs {
            arg_vals.push(self.expr(a, cond)?);
        }
        self.call_counter += 1;
        let saved_prefix = self.prefix.clone();
        let saved_returned = self.returned.clone();
        let saved_ret = self.ret_val.take();
        let saved_ret_ty = self.ret_ty.clone();
        self.prefix = format!("__h{}_", self.call_counter);
        for ((name, _), v) in m.args.iter().zip(arg_vals) {
            self.params.insert(self.mangle(name));
            self.define_local(name, v, cond);
        }
        self.returned = Expr::Bool(false);
        self.ret_ty = m.ret.clone();
        self.helper_depth += 1;
        let tail = self.block_value(&m.block, cond);
        self.helper_depth -= 1;
        let result = tail.map(|tail| self.finish_value(tail));
        self.prefix = saved_prefix;
        self.returned = saved_returned;
        self.ret_val = saved_ret;
        self.ret_ty = saved_ret_ty;
        result
    }

    fn finish_value(&mut self, tail: Val) -> Val {
        match self.ret_val.take() {
            None => tail,
            Some(ret) => {
                let not_returned = self.returned.clone().not();
                self.merge_val(&not_returned, tail, ret)
            }
        }
    }

    fn call_helper(
        &mut self,
        fdef: &FnDef,
        arg_exprs: &[syn::Expr],
        self_val: Option<Val>,
        cond: &Expr,
        turbo: Option<Vec<i64>>,
    ) -> EncResult<Val> {
        self.shape("pure-helper-inline");
        if self.helper_depth >= 16 {
            return err("helper inlining depth exceeded (recursive helper outside formal subset)");
        }
        // Evaluate args; &mut place args become aliases.
        enum ArgBind {
            Val(Val),
            Alias(String, Ty),
        }
        let mut binds: Vec<ArgBind> = Vec::new();
        let mut subst = self.subst.clone();
        if let Some(turbo) = &turbo {
            for (i, cp) in fdef.const_params.iter().enumerate() {
                if let Some(v) = turbo.get(i) {
                    subst.consts.insert(cp.clone(), *v);
                }
            }
        }
        for (i, a) in arg_exprs.iter().enumerate() {
            let param_ty = fdef.args.get(i).map(|(_, t)| t.clone());
            // &mut self.field / &self.field / &mut local
            let reference = match a {
                syn::Expr::Reference(r) => Some(&*r.expr),
                _ => None,
            };
            if let Some(place_expr) = reference {
                if let Some((field, elem, _)) =
                    self.field_place(place_expr, cond)?
                {
                    self.shape("helper-mut-field");
                    let prefix = self.slot_prefix(&field, elem);
                    let ty = param_ty
                        .as_ref()
                        .and_then(|t| {
                            resolve_ty(t, self.cfg, &subst, self.world).ok()
                        })
                        .unwrap_or(Ty::Unit);
                    binds.push(ArgBind::Alias(prefix, ty));
                    continue;
                }
                if let syn::Expr::Path(p) = place_expr {
                    let id = p.path.segments.last().unwrap().ident.to_string();
                    if self.read_local(&id).is_some() {
                        let ty = self
                            .local_tys
                            .get(&self.mangle(&id))
                            .cloned()
                            .unwrap_or(Ty::Unit);
                        binds.push(ArgBind::Alias(self.mangle(&id), ty));
                        continue;
                    }
                }
            }
            let v = self.expr(a, cond)?;
            if let Some(pt) = &param_ty {
                infer_subst(pt, &v.ty, self.cfg, &mut subst, self.world);
            }
            binds.push(ArgBind::Val(v));
        }
        if let Some(sv) = &self_val {
            // Method-style helper: first param is self by value
            // in the FnDef only if spelled; struct methods
            // collected from impls have no self arg entry.
            let _ = sv;
        }
        let ret_ty = match &fdef.ret {
            Some(t) => resolve_ty(t, self.cfg, &subst, self.world)?,
            None => Ty::Unit,
        };
        self.call_counter += 1;
        let saved_prefix = self.prefix.clone();
        let saved_returned = self.returned.clone();
        let saved_ret = self.ret_val.take();
        let saved_ret_ty = self.ret_ty.clone();
        let saved_subst = self.subst.clone();
        self.prefix = format!("__h{}_", self.call_counter);
        self.subst = subst;
        if let Some(sv) = self_val {
            self.define_local("self", sv, cond);
        }
        for (i, bind) in binds.into_iter().enumerate() {
            let pname = fdef
                .args
                .get(i)
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| format!("arg{i}"));
            match bind {
                ArgBind::Val(v) => {
                    // Coerce scalar args to parameter width.
                    let v = if let Some((_, pt)) = fdef.args.get(i) {
                        if let Ok(pty) =
                            resolve_ty(pt, self.cfg, &self.subst, self.world)
                        {
                            if let Some(sort) = pty.scalar_sort() {
                                if v.ty.scalar_sort().is_some() {
                                    Val::scalar(
                                        pty,
                                        coerce_signed(
                                            v.expr(),
                                            v.ty.is_signed(),
                                            sort,
                                        ),
                                    )
                                } else {
                                    v
                                }
                            } else {
                                v
                            }
                        } else {
                            v
                        }
                    } else {
                        v
                    };
                    self.params.insert(self.mangle(&pname));
                    self.define_local(&pname, v, cond);
                }
                ArgBind::Alias(prefix, ty) => {
                    let mangled = self.mangle(&pname);
                    self.aliases.insert(mangled.clone(), prefix.clone());
                    self.local_tys.insert(prefix, ty);
                }
            }
        }
        self.returned = Expr::Bool(false);
        self.ret_ty = ret_ty;
        self.helper_depth += 1;
        let tail = self.block_value(&fdef.block, cond);
        self.helper_depth -= 1;
        let result = tail.map(|tail| self.finish_value(tail));
        self.prefix = saved_prefix;
        self.returned = saved_returned;
        self.ret_val = saved_ret;
        self.ret_ty = saved_ret_ty;
        self.subst = saved_subst;
        result
    }
}

fn adapt_literal(e: Expr, other: &Expr) -> Expr {
    if let (Expr::Bv(v, 64), Sort::Bv(w)) = (&e, other.sort()) {
        if w < 64 {
            return Expr::bv(*v, w);
        }
    }
    e
}

impl<'a> Lower<'a> {
    /// SSA-version a control flag update. Without versioning,
    /// break/return flag trees embed the previous flag tree in
    /// every later condition and grow exponentially across
    /// loop unroll iterations.
    fn flag_or(&mut self, cur: Expr, cond: &Expr) -> Expr {
        if matches!(cur, Expr::Bool(false)) {
            return cond.clone();
        }
        if matches!(cond, Expr::Bool(false)) {
            return cur;
        }
        let name = format!("flag{}", self.env.assigns.len());
        self.env.assign(&name, Expr::or(vec![cur, cond.clone()]))
    }

    fn eff_cond(&self, cond: &Expr) -> Expr {
        let mut parts = vec![cond.clone(), self.returned.clone().not()];
        if let Some((brk, cont)) = self.loop_flags.last() {
            parts.push(brk.clone().not());
            parts.push(cont.clone().not());
        }
        Expr::and(parts)
    }

    fn block_value(&mut self, block: &syn::Block, cond: &Expr) -> EncResult<Val> {
        let mut tail = Val::unit();
        let n = block.stmts.len();
        for (i, stmt) in block.stmts.iter().enumerate() {
            let eff = self.eff_cond(cond);
            if matches!(eff, Expr::Bool(false)) {
                break;
            }
            if i + 1 == n {
                if let syn::Stmt::Expr(e, None) = stmt {
                    if !matches!(e, syn::Expr::If(_) | syn::Expr::Match(_))
                        || matches!(e, syn::Expr::If(_))
                    {
                        tail = self.expr(e, &eff)?;
                        continue;
                    }
                }
            }
            tail = self.stmt(stmt, &eff)?;
        }
        Ok(tail)
    }

    fn stmt(&mut self, stmt: &syn::Stmt, cond: &Expr) -> EncResult<Val> {
        match stmt {
            syn::Stmt::Local(local) => {
                let init = local
                    .init
                    .as_ref()
                    .ok_or("let without init outside formal subset (named refusal)")?;
                // let-else
                if let Some((_, diverge)) = &init.diverge {
                    self.shape("let-else");
                    let v = self.expr(&init.expr, cond)?;
                    let (pc, binds) = self.pattern_match(&local.pat, &v)?;
                    let else_cond = Expr::and(vec![cond.clone(), pc.clone().not()]);
                    self.expr(diverge, &else_cond)?;
                    let then_cond = Expr::and(vec![cond.clone(), pc]);
                    for (name, bv) in binds {
                        self.define_local(&name, bv, &then_cond);
                    }
                    return Ok(Val::unit());
                }
                let mut v = self.expr(&init.expr, cond)?;
                // Type ascription coercion.
                if let syn::Pat::Type(t) = &local.pat {
                    if let Ok(pty) =
                        resolve_ty(&t.ty, self.cfg, &self.subst, self.world)
                    {
                        if let Some(sort) = pty.scalar_sort() {
                            if v.ty.scalar_sort().is_some() {
                                v = Val::scalar(
                                    pty,
                                    coerce_signed(v.expr(), v.ty.is_signed(), sort),
                                );
                            }
                        } else if v.ty == Ty::Option(Box::new(Ty::Unit)) {
                            // None with ascribed Option<T>.
                            if let Ty::Option(inner) = &pty {
                                let mut leaves = BTreeMap::new();
                                leaves.insert(
                                    ".is_some".to_string(),
                                    Expr::Bool(false),
                                );
                                let zero = Val::zero((**inner).clone());
                                zero.with_prefix(".value", &mut leaves);
                                v = Val { ty: pty, leaves };
                            }
                        }
                    }
                }
                self.bind_pattern(&local.pat, v, cond)?;
                Ok(Val::unit())
            }
            syn::Stmt::Expr(e, semi) => {
                if semi.is_none() {
                    return self.expr(e, cond);
                }
                self.expr(e, cond)?;
                Ok(Val::unit())
            }
            syn::Stmt::Item(_) => {
                err("item in body outside formal subset (named refusal)")
            }
            syn::Stmt::Macro(m) => {
                let e = syn::Expr::Macro(syn::ExprMacro {
                    attrs: Vec::new(),
                    mac: m.mac.clone(),
                });
                self.expr(&e, cond)?;
                Ok(Val::unit())
            }
        }
    }

    fn bind_pattern(
        &mut self,
        pat: &syn::Pat,
        val: Val,
        cond: &Expr,
    ) -> EncResult<()> {
        match pat {
            syn::Pat::Ident(p) => {
                self.define_local(&p.ident.to_string(), val, cond);
                Ok(())
            }
            syn::Pat::Wild(_) => Ok(()),
            syn::Pat::Type(t) => self.bind_pattern(&t.pat, val, cond),
            syn::Pat::Tuple(_) | syn::Pat::Struct(_) | syn::Pat::TupleStruct(_) => {
                let (_, binds) = self.pattern_match(pat, &val)?;
                for (name, v) in binds {
                    self.define_local(&name, v, cond);
                }
                Ok(())
            }
            syn::Pat::Paren(p) => self.bind_pattern(&p.pat, val, cond),
            syn::Pat::Reference(r) => self.bind_pattern(&r.pat, val, cond),
            other => err(format!(
                "let pattern outside formal subset: {}",
                quote::ToTokens::to_token_stream(other)
            )),
        }
    }

    fn assign(
        &mut self,
        left: &syn::Expr,
        right: &syn::Expr,
        op: Option<&syn::BinOp>,
        cond: &Expr,
    ) -> EncResult<()> {
        let rhs = self.expr(right, cond)?;
        self.assign_val(left, rhs, op, cond)
    }

    fn assign_val(
        &mut self,
        left: &syn::Expr,
        rhs: Val,
        op: Option<&syn::BinOp>,
        cond: &Expr,
    ) -> EncResult<()> {
        // Combine for compound assignment.
        let combine = |this: &mut Self, cur: Val| -> EncResult<Val> {
            match op {
                None => Ok(rhs.clone()),
                Some(o) => {
                    let plain_op = match o {
                        syn::BinOp::AddAssign(_) => {
                            syn::BinOp::Add(Default::default())
                        }
                        syn::BinOp::SubAssign(_) => {
                            syn::BinOp::Sub(Default::default())
                        }
                        syn::BinOp::MulAssign(_) => {
                            syn::BinOp::Mul(Default::default())
                        }
                        syn::BinOp::BitAndAssign(_) => {
                            syn::BinOp::BitAnd(Default::default())
                        }
                        syn::BinOp::BitOrAssign(_) => {
                            syn::BinOp::BitOr(Default::default())
                        }
                        syn::BinOp::BitXorAssign(_) => {
                            syn::BinOp::BitXor(Default::default())
                        }
                        syn::BinOp::ShlAssign(_) => {
                            syn::BinOp::Shl(Default::default())
                        }
                        syn::BinOp::ShrAssign(_) => {
                            syn::BinOp::Shr(Default::default())
                        }
                        syn::BinOp::DivAssign(_) => {
                            syn::BinOp::Div(Default::default())
                        }
                        syn::BinOp::RemAssign(_) => {
                            syn::BinOp::Rem(Default::default())
                        }
                        _ => return err("assign op outside formal subset"),
                    };
                    this.scalar_binary(&plain_op, cur, rhs.clone(), cond)
                }
            }
        };
        match left {
            syn::Expr::Field(f) => {
                // self.<field> = ...
                if let syn::Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") && self.read_local("self").is_none() {
                        if let syn::Member::Named(id) = &f.member {
                            let name = id.to_string();
                            let field = self.field(&name)?.clone();
                            return match &field.kind {
                                FieldKind::State { ty, .. } => {
                                    self.shape("state-write");
                                    let cur = self.read_leaves(&name, ty);
                                    let v = combine(self, cur)?;
                                    self.write_leaves(&name, &v, cond);
                                    Ok(())
                                }
                                FieldKind::Next { ty } => {
                                    self.shape("next-set");
                                    let cur =
                                        self.read_leaves(&format!("{name}.value"), ty);
                                    let v = combine(self, cur)?;
                                    self.write_leaves(
                                        &format!("{name}.value"),
                                        &v,
                                        cond,
                                    );
                                    self.env.assign_if(
                                        &format!("{name}.valid"),
                                        cond.clone(),
                                        Expr::Bool(true),
                                    );
                                    Ok(())
                                }
                                FieldKind::Pending { .. } => {
                                    if op.is_some() {
                                        return err("compound assign to pending slot outside formal subset");
                                    }
                                    self.slot_op(
                                        &name,
                                        None,
                                        None,
                                        "set",
                                        Some(rhs),
                                        cond,
                                    )?;
                                    Ok(())
                                }
                                _ => err(format!(
                                    "assign to field {name} outside formal subset (named refusal)"
                                )),
                            };
                        }
                    }
                }
                // local.field = ... / self.state_struct.field = ...
                if let Some(prefix) = self.place_prefix(left, cond)? {
                    let cur_ty = self
                        .local_tys
                        .get(&prefix)
                        .cloned()
                        .unwrap_or_else(|| rhs.ty.clone());
                    let cur = self.read_leaves(&prefix, &cur_ty);
                    let v = combine(self, cur)?;
                    self.write_leaves(&prefix, &v, cond);
                    return Ok(());
                }
                err("assign target field form outside formal subset (named refusal)")
            }
            syn::Expr::Index(ix) => {
                // self.<array>[i] = ... / local[i] = ...
                if let Some((field, elem, idx)) =
                    self.field_place(&ix.expr, cond)?
                {
                    let f = self.field(&field)?.clone();
                    if let FieldKind::State { ty, poison } = &f.kind {
                        let (elem_ty, len) = match ty {
                            Ty::Array(t, n) => ((**t).clone(), *n),
                            _ => return err(format!("field {field} is not an array")),
                        };
                        let (e2, idx_expr) = self.index_elem(&ix.index, cond)?;
                        let _ = (elem, idx);
                        self.array_oob(cond, &idx_expr, len);
                        self.shape("state-write");
                        let cur = self.array_read(
                            &field, e2, &idx_expr, &elem_ty, len,
                        );
                        let v = combine(self, cur)?;
                        match e2 {
                            Some(i) => {
                                self.write_leaves(
                                    &format!("{field}[{i}]"),
                                    &v,
                                    cond,
                                );
                                if *poison {
                                    self.env.assign_if(
                                        &format!("{field}.init[{i}]"),
                                        cond.clone(),
                                        Expr::Bool(true),
                                    );
                                }
                            }
                            None => {
                                for i in 0..len {
                                    let c = Expr::and(vec![
                                        cond.clone(),
                                        Expr::eq(
                                            idx_expr.clone(),
                                            Expr::bv(i as u128, 64),
                                        ),
                                    ]);
                                    self.write_leaves(
                                        &format!("{field}[{i}]"),
                                        &v,
                                        &c,
                                    );
                                    if *poison {
                                        self.env.assign_if(
                                            &format!("{field}.init[{i}]"),
                                            c,
                                            Expr::Bool(true),
                                        );
                                    }
                                }
                            }
                        }
                        return Ok(());
                    }
                }
                // Local array element.
                if let Some(prefix) = self.place_prefix(&ix.expr, cond)? {
                    let arr_ty = self
                        .local_tys
                        .get(&prefix)
                        .cloned()
                        .ok_or("assign to unknown local array")?;
                    let (elem_ty, len) = match &arr_ty {
                        Ty::Array(t, n) => ((**t).clone(), *n),
                        _ => return err("assign index on non-array local"),
                    };
                    let (elem, idx_expr) = self.index_elem(&ix.index, cond)?;
                    self.array_oob(cond, &idx_expr, len);
                    let cur = {
                        let base = self.read_leaves(&prefix, &arr_ty);
                        let mut spec = Vec::new();
                        elem_ty.leaves(&mut spec);
                        let leaves = spec
                            .into_iter()
                            .map(|(suffix, sort)| {
                                let v = match elem {
                                    Some(i) => base
                                        .leaves
                                        .get(&format!("[{i}]{suffix}"))
                                        .cloned()
                                        .unwrap_or_else(|| zero_expr(sort)),
                                    None => {
                                        let elems: Vec<Expr> = (0..len)
                                            .map(|i| {
                                                base.leaves
                                                    .get(&format!("[{i}]{suffix}"))
                                                    .cloned()
                                                    .unwrap_or_else(|| {
                                                        zero_expr(sort)
                                                    })
                                            })
                                            .collect();
                                        self.mux_elems(&idx_expr, elems)
                                    }
                                };
                                (suffix, v)
                            })
                            .collect();
                        Val { ty: elem_ty.clone(), leaves }
                    };
                    let v = combine(self, cur)?;
                    // `[None; N]` locals upgrade element type
                    // on first `Some(..)` assignment.
                    if v.ty != elem_ty
                        && (elem_ty == Ty::Unit
                            || matches!(&elem_ty, Ty::Option(inner) if **inner == Ty::Unit))
                    {
                        self.local_tys.insert(
                            prefix.clone(),
                            Ty::Array(Box::new(v.ty.clone()), len),
                        );
                        let mut spec = Vec::new();
                        v.ty.leaves(&mut spec);
                        for i in 0..len {
                            for (suffix, sort) in &spec {
                                let key = format!("{prefix}[{i}]{suffix}");
                                if !self.env.cur.contains_key(&key) {
                                    self.env.assign(&key, zero_expr(*sort));
                                }
                            }
                        }
                    }
                    // Fill leaves the RHS lacks (assigning
                    // `None` to Option<T> element) with zero.
                    let mut v = v;
                    if v.ty != elem_ty {
                        let mut spec = Vec::new();
                        elem_ty.leaves(&mut spec);
                        for (suffix, sort) in spec {
                            v.leaves
                                .entry(suffix)
                                .or_insert_with(|| zero_expr(sort));
                        }
                    }
                    match elem {
                        Some(i) => {
                            self.write_leaves(&format!("{prefix}[{i}]"), &v, cond)
                        }
                        None => {
                            for i in 0..len {
                                let c = Expr::and(vec![
                                    cond.clone(),
                                    Expr::eq(
                                        idx_expr.clone(),
                                        Expr::bv(i as u128, 64),
                                    ),
                                ]);
                                self.write_leaves(
                                    &format!("{prefix}[{i}]"),
                                    &v,
                                    &c,
                                );
                            }
                        }
                    }
                    return Ok(());
                }
                err("assign index target outside formal subset (named refusal)")
            }
            syn::Expr::Path(p) => {
                let name = p.path.segments.last().unwrap().ident.to_string();
                let mangled = self.mangle(&name);
                if let Some(prefix) = self.aliases.get(&mangled).cloned() {
                    let ty = self
                        .local_tys
                        .get(&prefix)
                        .cloned()
                        .unwrap_or_else(|| rhs.ty.clone());
                    let cur = self.read_leaves(&prefix, &ty);
                    let v = combine(self, cur)?;
                    self.write_leaves(&prefix, &v, cond);
                    return Ok(());
                }
                let cur = self
                    .read_local(&name)
                    .ok_or_else(|| format!("assign to unknown local {name}"))?;
                let cur_ty = cur.ty.clone();
                let mut v = combine(self, cur)?;
                // Preserve the local's declared type: assigning
                // `None` (Option<()>) to an Option<T> local must
                // not shrink its leaf set.
                if v.ty != cur_ty {
                    let mut spec = Vec::new();
                    cur_ty.leaves(&mut spec);
                    let leaves = spec
                        .into_iter()
                        .map(|(suffix, sort)| {
                            let e = v
                                .leaves
                                .get(&suffix)
                                .cloned()
                                .unwrap_or_else(|| zero_expr(sort));
                            (suffix, e)
                        })
                        .collect();
                    v = Val { ty: cur_ty, leaves };
                }
                self.local_tys.insert(mangled.clone(), v.ty.clone());
                self.set_concrete(&mangled, &v, cond);
                self.write_leaves(&mangled, &v, cond);
                Ok(())
            }
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => {
                // *alias = v / *self.slot.peek_mut() = v
                if let Some(prefix) = self.alias_of(&u.expr) {
                    let ty = self
                        .local_tys
                        .get(&prefix)
                        .cloned()
                        .unwrap_or_else(|| rhs.ty.clone());
                    let cur = self.read_leaves(&prefix, &ty);
                    let v = combine(self, cur)?;
                    self.write_leaves(&prefix, &v, cond);
                    return Ok(());
                }
                if let syn::Expr::MethodCall(mc) = &*u.expr {
                    if mc.method == "peek_mut" {
                        if let Some((field, elem, idx)) =
                            self.field_place(&mc.receiver, cond)?
                        {
                            self.shape("slot-payload-write");
                            // Obligation via peek_mut op.
                            let _ = self.slot_op(
                                &field,
                                elem,
                                idx.as_ref(),
                                "peek_mut",
                                None,
                                cond,
                            )?;
                            let prefix = self.slot_prefix(&field, elem);
                            match idx {
                                None => self.write_leaves(
                                    &format!("{prefix}.payload"),
                                    &rhs,
                                    cond,
                                ),
                                Some(ix) => {
                                    let flen = self
                                        .family_len_of(self.field(&field)?)
                                        .unwrap_or(1);
                                    for i in 0..flen {
                                        let c = Expr::and(vec![
                                            cond.clone(),
                                            Expr::eq(
                                                ix.clone(),
                                                Expr::bv(i as u128, 64),
                                            ),
                                        ]);
                                        self.write_leaves(
                                            &format!("{field}[{i}].payload"),
                                            &rhs,
                                            &c,
                                        );
                                    }
                                }
                            }
                            return Ok(());
                        }
                    }
                }
                err("deref assign target outside formal subset (named refusal)")
            }
            syn::Expr::Paren(p) => self.assign_val(&p.expr, rhs, op, cond),
            syn::Expr::Group(g) => self.assign_val(&g.expr, rhs, op, cond),
            _ => err("assign target outside formal subset (named refusal)"),
        }
    }

    /// Env leaf prefix for a local place (local, local.field,
    /// local[i] concrete, self.state.field).
    fn place_prefix(
        &mut self,
        e: &syn::Expr,
        cond: &Expr,
    ) -> EncResult<Option<String>> {
        match e {
            syn::Expr::Path(p) => {
                let id = p.path.segments.last().unwrap().ident.to_string();
                if self.read_local(&id).is_some() {
                    Ok(Some(self.mangle(&id)))
                } else {
                    Ok(self.aliases.get(&self.mangle(&id)).cloned())
                }
            }
            syn::Expr::Field(f) => {
                let member = match &f.member {
                    syn::Member::Named(id) => id.to_string(),
                    syn::Member::Unnamed(i) => i.index.to_string(),
                };
                if let syn::Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") && self.read_local("self").is_none() {
                        // self.<state field> as prefix base.
                        if let Ok(field) = self.field(&member) {
                            if matches!(field.kind, FieldKind::State { .. }) {
                                return Ok(Some(member));
                            }
                        }
                        return Ok(None);
                    }
                }
                match self.place_prefix(&f.base, cond)? {
                    Some(base) => Ok(Some(format!("{base}.{member}"))),
                    None => Ok(None),
                }
            }
            syn::Expr::Index(ix) => {
                match self.place_prefix(&ix.expr, cond)? {
                    Some(base) => {
                        let (elem, _) = self.index_elem(&ix.index, cond)?;
                        match elem {
                            Some(i) => Ok(Some(format!("{base}[{i}]"))),
                            None => Ok(None),
                        }
                    }
                    None => Ok(None),
                }
            }
            syn::Expr::Paren(p) => self.place_prefix(&p.expr, cond),
            syn::Expr::Group(g) => self.place_prefix(&g.expr, cond),
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => {
                Ok(self.alias_of(&u.expr))
            }
            _ => Ok(None),
        }
    }

    fn const_eval_cond(&self, e: &Expr, cond: &Expr) -> Option<bool> {
        // Substitute concrete locals' current version vars.
        let mut map = BTreeMap::new();
        for (name, _) in &self.concrete {
            if let Some(v) = self.concrete_get(name, cond) {
                if let Some(cur) = self.env.cur.get(name) {
                    if let Expr::Var(var_name, sort) = cur {
                        let lit = match sort {
                            Sort::Bool => Expr::Bool(v != 0),
                            Sort::Bv(w) => Expr::bv(v as u128, *w),
                            Sort::Int => Expr::int(v),
                        };
                        map.insert(var_name.clone(), lit);
                    }
                }
            }
        }
        let sub = e.subst(&map);
        fold_const(&sub).map(|v| v != 0)
    }

    /// Sound (lower, upper) bounds for an SSA expression, when
    /// derivable from literals, ite/add/sub/mul structure, and
    /// batch occupancy caps (auto-invariant: 0 <= len <= cap).
    /// Used only to tighten counter-loop unroll bounds; a
    /// wrong bound would be unsound, so unknown forms return
    /// None.
    fn expr_bounds(&self, e: &Expr, depth: usize) -> Option<(i128, i128)> {
        if depth > 96 {
            return None;
        }
        match e {
            Expr::Bool(v) => Some((*v as i128, *v as i128)),
            Expr::Bv(v, 0) => {
                let v = *v as i128;
                if v.abs() > 1_000_000 { None } else { Some((v, v)) }
            }
            Expr::Bv(v, _) => {
                if *v > 1_000_000 {
                    None
                } else {
                    Some((*v as i128, *v as i128))
                }
            }
            Expr::Var(name, sort) => {
                if *sort == Sort::Bool {
                    return Some((0, 1));
                }
                if let Some(a) =
                    self.env.assigns.iter().rev().find(|a| &a.target == name)
                {
                    let ae = a.expr.clone();
                    return self.expr_bounds(&ae, depth + 1);
                }
                // Batch occupancy state leaf: cap-bounded.
                if let Some(prefix) = name.strip_suffix(".len") {
                    let field_name = prefix.split('[').next().unwrap_or(prefix);
                    if let Ok(f) = self.field(field_name) {
                        if let FieldKind::Batch { cap, .. } = f.kind {
                            return Some((0, cap as i128));
                        }
                    }
                }
                None
            }
            Expr::Ite(_, a, b) => {
                let (al, au) = self.expr_bounds(a, depth + 1)?;
                let (bl, bu) = self.expr_bounds(b, depth + 1)?;
                Some((al.min(bl), au.max(bu)))
            }
            Expr::BvBin(op, a, b) => {
                let (al, au) = self.expr_bounds(a, depth + 1)?;
                let (bl, bu) = self.expr_bounds(b, depth + 1)?;
                match *op {
                    "bvadd" | "+" => Some((al + bl, au + bu)),
                    "bvsub" | "-" => Some((al - bu, au - bl)),
                    "bvmul" | "*" if al >= 0 && bl >= 0 => Some((al * bl, au * bu)),
                    "bvand" if al >= 0 && bl >= 0 => Some((0, au.min(bu))),
                    "bvor" | "bvxor" if al >= 0 && bl >= 0 => Some((0, au + bu)),
                    "bvudiv" | "bvurem" if al >= 0 => Some((0, au)),
                    _ => None,
                }
            }
            Expr::ZExt(a, _) => self.expr_bounds(a, depth + 1),
            Expr::SExt(a, _) => {
                let (l, u) = self.expr_bounds(a, depth + 1)?;
                if l >= 0 { Some((l, u)) } else { None }
            }
            Expr::Extract(_, hi, lo) => {
                let w = hi - lo + 1;
                if w >= 21 {
                    None
                } else {
                    Some((0, (1i128 << w) - 1))
                }
            }
            Expr::Not(_)
            | Expr::And(_)
            | Expr::Or(_)
            | Expr::Implies(..)
            | Expr::Eq(..)
            | Expr::BvCmp(..) => Some((0, 1)),
            _ => None,
        }
    }

    fn local_bounds(&self, mangled: &str) -> Option<(i128, i128)> {
        let cur = self.env.cur.get(mangled)?.clone();
        self.expr_bounds(&cur, 0)
    }

    /// Trip-count bound for the counter-loop pattern:
    /// `while k < B { ...; k += step; }` (or mirrored
    /// decrement), k concrete at entry, the increment a
    /// direct body statement, no other write to k anywhere in
    /// the body (token scan), no `continue`. The bound only
    /// caps symbolic unrolling; the loop condition itself is
    /// still encoded per iteration, so a wrong bound would be
    /// unsound — hence the conservative scan, falling back to
    /// the generic cap (and named refusal) when unsure.
    /// Counter-loop trip bound: (bound, proven). Unproven
    /// bounds (non-concrete limit/init) cap unrolling and
    /// leave a `loop-bound` obligation for the remainder.
    fn counter_loop_bound(
        &self,
        w: &syn::ExprWhile,
        cond: &Expr,
    ) -> Option<(usize, bool)> {
        fn strip(e: &syn::Expr) -> &syn::Expr {
            match e {
                syn::Expr::Paren(p) => strip(&p.expr),
                syn::Expr::Cast(c) => strip(&c.expr),
                syn::Expr::Group(g) => strip(&g.expr),
                _ => e,
            }
        }
        let syn::Expr::Binary(b) = strip(&w.cond) else {
            return None;
        };
        let (kname, limit_e, increasing) = match (&b.op, strip(&b.left), strip(&b.right)) {
            (syn::BinOp::Lt(_), syn::Expr::Path(p), r) => {
                (p.path.segments.last()?.ident.to_string(), r, true)
            }
            (syn::BinOp::Le(_), syn::Expr::Path(p), r) => {
                (p.path.segments.last()?.ident.to_string(), r, true)
            }
            (syn::BinOp::Gt(_), syn::Expr::Path(p), r) => {
                (p.path.segments.last()?.ident.to_string(), r, false)
            }
            (syn::BinOp::Ge(_), syn::Expr::Path(p), r) => {
                (p.path.segments.last()?.ident.to_string(), r, false)
            }
            _ => return None,
        };
        let limit_name = match strip(limit_e) {
            syn::Expr::Path(p) => {
                Some(p.path.segments.last()?.ident.to_string())
            }
            _ => None,
        };
        let limit = match const_eval_int(limit_e, self.cfg, &self.subst, self.world) {
            Ok(v) => Some(v as i128),
            Err(_) => match &limit_name {
                Some(name) => {
                    self.concrete_get_loose(&self.mangle(name), cond)
                }
                None => None,
            },
        };
        // Tightened bounds: limit/init need not be concrete if
        // their SSA expressions are cap-bounded (e.g. a drain
        // count over a unit-cap batch: 0 <= count <= 1). This
        // collapses the StorageManager commit loops from the
        // generic 64-iteration cap to their real trip counts.
        let limit_bounds = match limit {
            Some(v) => Some((v, v)),
            None => match &limit_name {
                Some(name) => self.local_bounds(&self.mangle(name)),
                None => match strip(limit_e) {
                    // self.<batch>.len() limit: occupancy cap.
                    syn::Expr::MethodCall(mc)
                        if mc.method == "len" && mc.args.is_empty() =>
                    {
                        match &*mc.receiver {
                            syn::Expr::Field(f) => match &f.member {
                                syn::Member::Named(id) => {
                                    match self.field(&id.to_string()) {
                                        Ok(fld) => match fld.kind {
                                            FieldKind::Batch { cap, .. } => {
                                                Some((0, cap as i128))
                                            }
                                            _ => None,
                                        },
                                        Err(_) => None,
                                    }
                                }
                                _ => None,
                            },
                            _ => None,
                        }
                    }
                    _ => None,
                },
            },
        };
        let init = self.concrete_get_loose(&self.mangle(&kname), cond);
        let init_bounds = match init {
            Some(v) => Some((v, v)),
            None => self.local_bounds(&self.mangle(&kname)),
        };
        // Direct top-level increment statement, exactly one:
        // `k += step`, `k = k + step`, `k = k.wrapping_add(step)`
        // (and mirrored subtraction forms).
        let mut step: Option<i128> = None;
        let mut assign_form = false;
        let is_k = |e: &syn::Expr| -> bool {
            matches!(strip(e), syn::Expr::Path(p)
                if p.path.segments.last().map(|s| s.ident == kname).unwrap_or(false))
        };
        for stmt in &w.body.stmts {
            let syn::Stmt::Expr(e, _) = stmt else { continue };
            match e {
                syn::Expr::Binary(b2) if is_k(&b2.left) => {
                    let v = const_eval_int(&b2.right, self.cfg, &self.subst, self.world)
                        .ok()? as i128;
                    let ok = match b2.op {
                        syn::BinOp::AddAssign(_) => increasing && v > 0,
                        syn::BinOp::SubAssign(_) => !increasing && v > 0,
                        _ => return None,
                    };
                    if !ok || step.is_some() {
                        return None;
                    }
                    step = Some(v);
                }
                syn::Expr::Assign(a) if is_k(&a.left) => {
                    let (v, inc) = match strip(&a.right) {
                        syn::Expr::Binary(rb) if is_k(&rb.left) => {
                            let v = const_eval_int(
                                &rb.right,
                                self.cfg,
                                &self.subst,
                                self.world,
                            )
                            .ok()? as i128;
                            let inc = match rb.op {
                                syn::BinOp::Add(_) => true,
                                syn::BinOp::Sub(_) => false,
                                _ => return None,
                            };
                            (v, inc)
                        }
                        syn::Expr::MethodCall(mc)
                            if is_k(&mc.receiver) && mc.args.len() == 1 =>
                        {
                            let v = const_eval_int(
                                &mc.args[0],
                                self.cfg,
                                &self.subst,
                                self.world,
                            )
                            .ok()? as i128;
                            let inc = match mc.method.to_string().as_str() {
                                "wrapping_add" => true,
                                "wrapping_sub" => false,
                                _ => return None,
                            };
                            (v, inc)
                        }
                        _ => return None,
                    };
                    if inc != increasing || v <= 0 || step.is_some() {
                        return None;
                    }
                    step = Some(v);
                    assign_form = true;
                }
                _ => {}
            }
        }
        let step = step?;
        // Token scan: no other write to k, no shadow, no
        // continue, no &mut k, no method call on k (other than
        // the wrapping increment receiver).
        fn flatten(ts: &proc_macro2::TokenStream, out: &mut Vec<String>) {
            for tt in ts.clone() {
                match tt {
                    proc_macro2::TokenTree::Group(g) => {
                        out.push("(".to_string());
                        flatten(&g.stream(), out);
                        out.push(")".to_string());
                    }
                    proc_macro2::TokenTree::Ident(id) => {
                        out.push(id.to_string())
                    }
                    proc_macro2::TokenTree::Punct(p) => {
                        out.push(p.as_char().to_string())
                    }
                    proc_macro2::TokenTree::Literal(_) => {
                        out.push("#lit".to_string())
                    }
                }
            }
        }
        let mut toks = Vec::new();
        flatten(&quote::ToTokens::to_token_stream(&w.body), &mut toks);
        let mut increments = 0usize;
        let mut assigns = 0usize;
        for i in 0..toks.len() {
            let name = &toks[i];
            if name == "continue" {
                return None;
            }
            if name != &kname {
                continue;
            }
            let prev = if i > 0 { Some(toks[i - 1].as_str()) } else { None };
            let prev2 = if i > 1 { Some(toks[i - 2].as_str()) } else { None };
            let next = toks.get(i + 1).map(|s| s.as_str());
            let next2 = toks.get(i + 2).map(|s| s.as_str());
            if prev == Some("&") && prev2 != Some("&") && next != Some("&") {
                return None;
            }
            if next == Some(".")
                && !matches!(next2, Some("wrapping_add") | Some("wrapping_sub"))
            {
                return None;
            }
            if prev == Some("let") || prev == Some("mut") {
                return None;
            }
            if next == Some("+") || next == Some("-") {
                if next2 == Some("=") {
                    increments += 1;
                }
            } else if next == Some("=") {
                assigns += 1;
            }
        }
        if assign_form {
            if assigns != 1 || increments != 0 {
                return None;
            }
        } else if increments != 1 || assigns != 0 {
            return None;
        }
        // A limit local written in the body invalidates any
        // entry bound: fall back to the unproven cap.
        let limit_mutated = match &limit_name {
            Some(lname) if lname != &kname => toks.iter().enumerate().any(|(i, t)| {
                t == lname
                    && matches!(
                        toks.get(i + 1).map(|x| x.as_str()),
                        Some("=") | Some("+") | Some("-")
                    )
                    && (toks.get(i + 1).map(|x| x.as_str()) == Some("=")
                        || toks.get(i + 2).map(|x| x.as_str()) == Some("="))
            }),
            _ => false,
        };
        match (limit_bounds, init_bounds) {
            (Some((ll, lu)), Some((il, iu))) if !limit_mutated => {
                let span = if increasing { lu - il } else { iu - ll };
                if span < 0 {
                    return Some((1, true));
                }
                Some(((span / step) as usize + 2, true))
            }
            _ => Some((64, false)),
        }
    }

    fn while_stmt(&mut self, w: &syn::ExprWhile, cond: &Expr) -> EncResult<()> {
        self.shape("while-unroll");
        let counter_bound = self.counter_loop_bound(w, cond);
        if counter_bound.is_some() {
            self.shape("counter-loop-bound");
        }
        self.loop_flags.push((Expr::Bool(false), Expr::Bool(false)));
        let mut symbolic_iters = 0usize;
        for _ in 0..256 {
            let eff = Expr::and(vec![
                cond.clone(),
                self.loop_flags.last().unwrap().0.clone().not(),
                self.returned.clone().not(),
            ]);
            if matches!(eff, Expr::Bool(false)) {
                break;
            }
            let (loop_cond, binds) = if let syn::Expr::Let(l) = &*w.cond {
                let v = self.expr(&l.expr, &eff)?;
                let (pc, binds) = self.pattern_match(&l.pat, &v)?;
                (pc, binds)
            } else {
                let c = self.expr(&w.cond, &eff)?;
                (c.expr(), Vec::new())
            };
            match self.const_eval_cond(&loop_cond, cond) {
                Some(false) => break,
                Some(true) => {
                    for (name, v) in binds {
                        self.define_local(&name, v, &eff);
                    }
                    self.loop_flags.last_mut().unwrap().1 = Expr::Bool(false);
                    self.block_value(&w.body, &eff)?;
                }
                None => {
                    symbolic_iters += 1;
                    if let Some((bound, proven)) = counter_bound {
                        if symbolic_iters > bound {
                            if !proven {
                                // Remainder must be dead:
                                // obligation, discharged by
                                // solver/BMC, never assumed.
                                self.shape("counter-loop-bound-obligation");
                                self.oblig(
                                    "loop-bound",
                                    &eff,
                                    loop_cond.clone(),
                                );
                            }
                            // Remaining iterations are dead:
                            // either the loop broke or the
                            // counter reached its limit.
                            break;
                        }
                    } else if symbolic_iters > 64 {
                        self.loop_flags.pop();
                        return err(format!(
                            "while loop unroll bound exceeded at `while {}`: data-dependent loop outside formal subset (named refusal)",
                            quote::ToTokens::to_token_stream(&w.cond)
                        ));
                    }
                    let iter_cond = Expr::and(vec![eff, loop_cond]);
                    for (name, v) in binds {
                        self.define_local(&name, v, &iter_cond);
                    }
                    self.loop_flags.last_mut().unwrap().1 = Expr::Bool(false);
                    self.block_value(&w.body, &iter_cond)?;
                }
            }
        }
        self.loop_flags.pop();
        Ok(())
    }

    fn loop_stmt(&mut self, l: &syn::ExprLoop, cond: &Expr) -> EncResult<()> {
        self.shape("while-unroll");
        self.loop_flags.push((Expr::Bool(false), Expr::Bool(false)));
        for _ in 0..256 {
            let eff = Expr::and(vec![
                cond.clone(),
                self.loop_flags.last().unwrap().0.clone().not(),
                self.returned.clone().not(),
            ]);
            if matches!(eff, Expr::Bool(false)) {
                break;
            }
            let brk = self.loop_flags.last().unwrap().0.clone();
            if self.const_eval_cond(&brk, cond) == Some(true) {
                break;
            }
            self.loop_flags.last_mut().unwrap().1 = Expr::Bool(false);
            self.block_value(&l.body, &eff)?;
        }
        let brk = self.loop_flags.last().unwrap().0.clone();
        self.loop_flags.pop();
        if self.const_eval_cond(&brk, cond) != Some(true)
            && self.const_eval_cond(&self.returned.clone(), cond) != Some(true)
        {
            return err(
                "loop without concrete break bound outside formal subset (named refusal)",
            );
        }
        Ok(())
    }

    fn for_stmt(&mut self, fl: &syn::ExprForLoop, cond: &Expr) -> EncResult<()> {
        self.shape("for-unroll");
        // Range form: for i in a..b / a..=b with concrete or
        // concrete-local bounds.
        if let syn::Expr::Range(r) = &*fl.expr {
            let start = match &r.start {
                Some(e) => self.const_bound(e, cond)?,
                None => 0,
            };
            let end = match &r.end {
                Some(e) => {
                    let v = self.const_bound(e, cond)?;
                    if matches!(r.limits, syn::RangeLimits::Closed(_)) {
                        v + 1
                    } else {
                        v
                    }
                }
                None => {
                    return err(
                        "open-ended range in for loop outside formal subset (named refusal)",
                    )
                }
            };
            if end - start > 256 {
                return err("for range unroll bound exceeded (named refusal)");
            }
            self.loop_flags.push((Expr::Bool(false), Expr::Bool(false)));
            for i in start..end {
                let eff = Expr::and(vec![
                    cond.clone(),
                    self.loop_flags.last().unwrap().0.clone().not(),
                    self.returned.clone().not(),
                ]);
                if matches!(eff, Expr::Bool(false)) {
                    break;
                }
                let v = Val::scalar(
                    Ty::Int { width: 64, signed: false, bits: false },
                    Expr::bv(i as u128, 64),
                );
                self.bind_pattern(&fl.pat, v, &eff)?;
                self.loop_flags.last_mut().unwrap().1 = Expr::Bool(false);
                self.block_value(&fl.body, &eff)?;
            }
            self.loop_flags.pop();
            return Ok(());
        }
        // Iterator form over a lowered array/drain value:
        // leaves [j] for j < cap, gated on j < .len when the
        // value carries a length (batch drain snapshot).
        let v = self.expr(&fl.expr, cond)?;
        let (elem_ty, cap) = match &v.ty {
            Ty::Array(t, n) => ((**t).clone(), *n),
            _ => {
                return err(format!(
                    "for loop over {} outside formal subset (named refusal)",
                    v.ty.describe()
                ))
            }
        };
        if cap > 256 {
            return err("for loop unroll bound exceeded (named refusal)");
        }
        let len_expr = v.leaves.get(".len").cloned();
        self.loop_flags.push((Expr::Bool(false), Expr::Bool(false)));
        for j in 0..cap {
            let mut eff = Expr::and(vec![
                cond.clone(),
                self.loop_flags.last().unwrap().0.clone().not(),
                self.returned.clone().not(),
            ]);
            if let Some(len) = &len_expr {
                eff = Expr::and(vec![
                    eff,
                    Expr::ult(len.clone(), Expr::int(j as i128)).not(),
                    Expr::eq(len.clone(), Expr::int(j as i128)).not(),
                ]);
                // j < len, Int-sorted length.
                eff = Expr::and(vec![
                    cond.clone(),
                    self.loop_flags.last().unwrap().0.clone().not(),
                    self.returned.clone().not(),
                    Expr::ult(Expr::int(j as i128), len.clone()),
                ]);
            }
            if matches!(eff, Expr::Bool(false)) {
                break;
            }
            let mut spec = Vec::new();
            elem_ty.leaves(&mut spec);
            let leaves = spec
                .into_iter()
                .map(|(suffix, sort)| {
                    let e = v
                        .leaves
                        .get(&format!("[{j}]{suffix}"))
                        .cloned()
                        .unwrap_or_else(|| zero_expr(sort));
                    (suffix, e)
                })
                .collect();
            let elem = Val { ty: elem_ty.clone(), leaves };
            self.bind_pattern(&fl.pat, elem, &eff)?;
            self.loop_flags.last_mut().unwrap().1 = Expr::Bool(false);
            self.block_value(&fl.body, &eff)?;
        }
        self.loop_flags.pop();
        Ok(())
    }

    fn const_bound(&self, e: &syn::Expr, cond: &Expr) -> EncResult<i64> {
        if let Ok(v) = const_eval_int(e, self.cfg, &self.subst, self.world) {
            return Ok(v);
        }
        if let syn::Expr::Path(p) = e {
            let id = p.path.segments.last().unwrap().ident.to_string();
            if let Some(v) = self.concrete_get_loose(&self.mangle(&id), cond) {
                return Ok(v as i64);
            }
        }
        err(format!(
            "for-loop bound `{}` not concrete outside formal subset (named refusal)",
            quote::ToTokens::to_token_stream(e)
        ))
    }
}


// ---------- encode ----------

struct Action {
    name: String,
    display: String,
    method: usize,
    family_idx: Option<usize>,
    site: usize,
    sites: usize,
    /// Input/output base override (forwarded hierarchy
    /// interface field name).
    base: Option<String>,
}

/// Owner-instance substitution for a (possibly prefixed)
/// method/field name.
fn owner_subst(comp: &Component, name: &str) -> Subst {
    if let Some((owner, _)) = name.split_once("__") {
        if let Some(subst) = comp.instance_substs.get(owner) {
            return subst.clone();
        }
    }
    Subst::default()
}

/// Hierarchy display name: instance.method for subcomponent
/// actions, component.method otherwise.
fn action_display(comp: &Component, cfg: &EncodeConfig, method: &str) -> String {
    if let Some((owner, rest)) = method.split_once("__") {
        if comp.instances.iter().any(|i| i == owner) {
            return format!("{owner}.{rest}");
        }
    }
    format!("{}.{}", cfg.component, method)
}

fn leaf_spec(ty: &Ty) -> Vec<(String, Sort)> {
    let mut spec = Vec::new();
    ty.leaves(&mut spec);
    spec
}

/// Leaf spec with signedness, for contract census.
fn leaf_spec_signed(ty: &Ty) -> Vec<(String, Sort, bool)> {
    fn walk(ty: &Ty, prefix: &str, out: &mut Vec<(String, Sort, bool)>) {
        match ty {
            Ty::Bool => out.push((prefix.into(), Sort::Bool, false)),
            Ty::Int { width, signed, .. } => {
                out.push((prefix.into(), Sort::Bv(*width), *signed))
            }
            Ty::Unit => {}
            Ty::Struct(_, fields) => {
                for (n, t) in fields {
                    walk(t, &format!("{prefix}.{n}"), out);
                }
            }
            Ty::Tuple(ts) => {
                for (i, t) in ts.iter().enumerate() {
                    walk(t, &format!("{prefix}.{i}"), out);
                }
            }
            Ty::Array(t, n) => {
                for i in 0..*n {
                    walk(t, &format!("{prefix}[{i}]"), out);
                }
            }
            Ty::Option(t) => {
                out.push((format!("{prefix}.is_some"), Sort::Bool, false));
                walk(t, &format!("{prefix}.value"), out);
            }
            Ty::Enum(_, variants) => {
                out.push((format!("{prefix}.tag"), Sort::Bv(8), false));
                for (i, (_, ts)) in variants.iter().enumerate() {
                    for (j, t) in ts.iter().enumerate() {
                        walk(t, &format!("{prefix}.v{i}.{j}"), out);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(ty, "", &mut out);
    out
}

/// Boundary-state leaf census for contract lowering,
/// mirroring the state-variable construction in encode().
fn contract_census(
    comp: &Component,
    cfg: &EncodeConfig,
    m: &Method,
) -> ContractCensus {
    let mut census = ContractCensus {
        family_param: m.family_param.clone(),
        ..Default::default()
    };
    for (name, ty) in &m.args {
        census.args.insert(name.clone(), leaf_spec_signed(ty));
    }
    census.ret = leaf_spec_signed(&m.ret);
    for (k, v) in &cfg.const_params {
        census.consts.insert(k.clone(), *v);
    }
    for f in &comp.fields {
        match &f.kind {
            FieldKind::State { ty, poison } => {
                for (suffix, sort, signed) in leaf_spec_signed(ty) {
                    census
                        .state
                        .insert(format!("{}{suffix}", f.name), (sort, signed));
                }
                if *poison {
                    match ty {
                        Ty::Array(_, n) => {
                            for i in 0..*n {
                                census.state.insert(
                                    format!("{}.init[{i}]", f.name),
                                    (Sort::Bool, false),
                                );
                            }
                        }
                        _ => {
                            census.state.insert(
                                format!("{}.init", f.name),
                                (Sort::Bool, false),
                            );
                        }
                    }
                }
            }
            FieldKind::Pending { payload, family, .. } => {
                census.slot_fields.push(f.name.clone());
                let elems: Vec<Option<usize>> = match family {
                    Some(n) => (0..*n).map(Some).collect(),
                    None => vec![None],
                };
                for e in elems {
                    let prefix = match e {
                        Some(i) => format!("{}[{i}]", f.name),
                        None => f.name.clone(),
                    };
                    census
                        .state
                        .insert(format!("{prefix}.valid"), (Sort::Bool, false));
                    census.state.insert(
                        format!("{prefix}.consumed"),
                        (Sort::Bool, false),
                    );
                    for (suffix, sort, signed) in leaf_spec_signed(payload) {
                        census.state.insert(
                            format!("{prefix}.payload{suffix}"),
                            (sort, signed),
                        );
                    }
                }
            }
            FieldKind::Batch { payload, cap, family, .. } => {
                census.batch_fields.push(f.name.clone());
                let elems: Vec<Option<usize>> = match family {
                    Some(n) => (0..*n).map(Some).collect(),
                    None => vec![None],
                };
                for e in elems {
                    let prefix = match e {
                        Some(i) => format!("{}[{i}]", f.name),
                        None => f.name.clone(),
                    };
                    census
                        .state
                        .insert(format!("{prefix}.len"), (Sort::Int, true));
                    for j in 0..*cap {
                        for (suffix, sort, signed) in leaf_spec_signed(payload) {
                            census.state.insert(
                                format!("{prefix}.entry[{j}]{suffix}"),
                                (sort, signed),
                            );
                        }
                    }
                }
            }
            FieldKind::Next { ty } => {
                census
                    .state
                    .insert(format!("{}.valid", f.name), (Sort::Bool, false));
                for (suffix, sort, signed) in leaf_spec_signed(ty) {
                    census.state.insert(
                        format!("{}.value{suffix}", f.name),
                        (sort, signed),
                    );
                }
            }
            FieldKind::Caller { .. } | FieldKind::Plain { .. } | FieldKind::Probe { .. } => {}
        }
    }
    census
}

/// Lower every method contract in the component.
fn build_contracts(
    comp: &Component,
    cfg: &EncodeConfig,
) -> EncResult<Vec<Contract>> {
    let mut out = Vec::new();
    for m in &comp.methods {
        if m.requires.is_none() && m.ensures.is_none() {
            continue;
        }
        let mut census = contract_census(comp, cfg, m);
        if let Some((owner, _)) = m.name.split_once("__") {
            if let Some(subst) = comp.instance_substs.get(owner) {
                for (k, v) in &subst.consts {
                    census.consts.insert(k.clone(), *v);
                }
            }
        }
        let ctx = format!("{}.{}", cfg.component, m.name);
        let requires = match &m.requires {
            Some(e) => lower_contract_expr(e, &census, false, &ctx)?,
            None => Expr::Bool(true),
        };
        let ensures = match &m.ensures {
            Some(e) => lower_contract_expr(e, &census, true, &ctx)?,
            None => Expr::Bool(true),
        };
        let arg_shape: Vec<(String, Sort)> = census
            .args
            .values()
            .flat_map(|leaves| {
                leaves.iter().map(|(suffix, sort, _)| (suffix.clone(), *sort))
            })
            .collect();
        let ret_shape: Vec<(String, Sort)> = census
            .ret
            .iter()
            .map(|(suffix, sort, _)| (suffix.clone(), *sort))
            .collect();
        out.push(Contract {
            component: cfg.component.clone(),
            method: m.name.clone(),
            requires,
            ensures,
            arg_shape: Some(arg_shape),
            ret_shape: Some(ret_shape),
        });
    }
    Ok(out)
}

/// Rename internal `instance__leaf` names to the boundary
/// spelling `instance.leaf` across the emitted artifacts.
fn rename_hierarchy(
    instances: &[String],
    ts: &mut TransitionSystem,
    summaries: &mut [MethodSummary],
    contracts: &mut [Contract],
    caller_sites: &mut [CallerSite],
) {
    let rn = |name: &str| -> String {
        let mut out = name.to_string();
        for inst in instances {
            out = out.replace(&format!("{inst}__"), &format!("{inst}."));
        }
        out
    };
    let re = |e: &Expr| -> Expr { e.rename(&|n| rn(n)) };
    for v in &mut ts.state {
        v.name = rn(&v.name);
    }
    for v in &mut ts.inputs {
        v.name = rn(&v.name);
    }
    for (n, e) in &mut ts.init {
        *n = rn(n);
        *e = re(e);
    }
    for a in &mut ts.step {
        a.target = rn(&a.target);
        a.expr = re(&a.expr);
    }
    for c in &mut ts.constraints {
        *c = re(c);
    }
    for (n, e) in &mut ts.next_state {
        *n = rn(n);
        *e = re(e);
    }
    for (n, e) in &mut ts.post_commit {
        *n = rn(n);
        *e = re(e);
    }
    for (n, e) in &mut ts.outputs {
        *n = rn(n);
        *e = re(e);
    }
    ts.leaves = ts
        .leaves
        .iter()
        .map(|(n, e)| (rn(n), re(e)))
        .collect();
    for (_, e) in &mut ts.obligations {
        *e = re(e);
    }
    if let Some(inv) = &mut ts.auto_invariant {
        *inv = re(inv);
    }
    for summary in summaries.iter_mut() {
        summary.name = rn(&summary.name);
        summary.called_input = rn(&summary.called_input);
        for (_, leaves) in &mut summary.arg_inputs {
            for (_, input) in leaves {
                *input = rn(input);
            }
        }
        summary.input_sorts = summary
            .input_sorts
            .iter()
            .map(|(n, s)| (rn(n), *s))
            .collect();
        for (_, e) in &mut summary.ret_exprs {
            *e = re(e);
        }
        summary.rdy = re(&summary.rdy);
        summary.pre = summary
            .pre
            .iter()
            .map(|(n, e)| (rn(n), re(e)))
            .collect();
        summary.post = summary
            .post
            .iter()
            .map(|(n, e)| (rn(n), re(e)))
            .collect();
    }
    for contract in contracts.iter_mut() {
        contract.method = rn(&contract.method);
        contract.requires = re(&contract.requires);
        contract.ensures = re(&contract.ensures);
    }
    for site in caller_sites.iter_mut() {
        site.action = rn(&site.action);
        site.field = rn(&site.field);
        site.attempt = re(&site.attempt);
        for (_, e) in &mut site.arg_leaves {
            *e = re(e);
        }
        site.ok_input = rn(&site.ok_input);
        for (_, input, _) in &mut site.ret_inputs {
            *input = rn(input);
        }
    }
}

/// Encode one component from source text to a transition
/// system. Tick = COMMIT (auto-commit of paired `#[next]`
/// fields, `#[commit]` blocks in declaration order, clearing
/// of consumed slots) then ONCE actions (external callee
/// calls + `#[once]` blocks) interleaved in the derived
/// schedule. External calls happen at their schedule points,
/// at most one per site per tick, in schedule order (named
/// assumption). No reset tick is modeled: boundary state
/// starts at field defaults, slots invalid, batches empty.
pub fn encode(sources: &[&str], cfg: &EncodeConfig) -> EncResult<Encoded> {
    let (comp, world) = parse_component(sources, cfg)?;
    let contracts = build_contracts(&comp, cfg)?;
    let mut ts = TransitionSystem {
        name: cfg.component.clone(),
        ..Default::default()
    };
    let mut env = Env::new();
    let mut auto_invariant: Vec<Expr> = Vec::new();
    // Boundary state variables + env definitions.
    let mut add_state = |ts: &mut TransitionSystem,
                         env: &mut Env,
                         name: String,
                         sort: Sort,
                         init: Expr| {
        env.define(&name.clone(), Expr::var(name.clone(), sort));
        ts.state.push(Var { name: name.clone(), sort });
        ts.init.push((name, init));
    };
    for f in &comp.fields {
        match &f.kind {
            FieldKind::State { ty, poison } => {
                for (suffix, sort) in leaf_spec(ty) {
                    add_state(
                        &mut ts,
                        &mut env,
                        format!("{}{suffix}", f.name),
                        sort,
                        zero_expr(sort),
                    );
                }
                if *poison {
                    match ty {
                        Ty::Array(_, n) => {
                            for i in 0..*n {
                                add_state(
                                    &mut ts,
                                    &mut env,
                                    format!("{}.init[{i}]", f.name),
                                    Sort::Bool,
                                    Expr::Bool(!f.uninit),
                                );
                            }
                        }
                        _ => add_state(
                            &mut ts,
                            &mut env,
                            format!("{}.init", f.name),
                            Sort::Bool,
                            Expr::Bool(!f.uninit),
                        ),
                    }
                }
            }
            FieldKind::Pending { payload, family, .. } => {
                let elems: Vec<Option<usize>> = match family {
                    Some(n) => (0..*n).map(Some).collect(),
                    None => vec![None],
                };
                for e in elems {
                    let prefix = match e {
                        Some(i) => format!("{}[{i}]", f.name),
                        None => f.name.clone(),
                    };
                    add_state(
                        &mut ts,
                        &mut env,
                        format!("{prefix}.valid"),
                        Sort::Bool,
                        Expr::Bool(false),
                    );
                    add_state(
                        &mut ts,
                        &mut env,
                        format!("{prefix}.consumed"),
                        Sort::Bool,
                        Expr::Bool(false),
                    );
                    for (suffix, sort) in leaf_spec(payload) {
                        add_state(
                            &mut ts,
                            &mut env,
                            format!("{prefix}.payload{suffix}"),
                            sort,
                            zero_expr(sort),
                        );
                    }
                    auto_invariant.push(Expr::implies(
                        Expr::bool_var(format!("{prefix}.consumed")),
                        Expr::bool_var(format!("{prefix}.valid")),
                    ));
                }
            }
            FieldKind::Batch { payload, cap, family, .. } => {
                let elems: Vec<Option<usize>> = match family {
                    Some(n) => (0..*n).map(Some).collect(),
                    None => vec![None],
                };
                for e in elems {
                    let prefix = match e {
                        Some(i) => format!("{}[{i}]", f.name),
                        None => f.name.clone(),
                    };
                    // Occupancy is Int-sorted from the start
                    // (ruling: BV count state explodes).
                    add_state(
                        &mut ts,
                        &mut env,
                        format!("{prefix}.len"),
                        Sort::Int,
                        Expr::int(0),
                    );
                    for j in 0..*cap {
                        for (suffix, sort) in leaf_spec(payload) {
                            add_state(
                                &mut ts,
                                &mut env,
                                format!("{prefix}.entry[{j}]{suffix}"),
                                sort,
                                zero_expr(sort),
                            );
                        }
                    }
                    auto_invariant.push(Expr::and(vec![
                        Expr::ule(
                            Expr::int(0),
                            Expr::int_var(format!("{prefix}.len")),
                        ),
                        Expr::ule(
                            Expr::int_var(format!("{prefix}.len")),
                            Expr::int(*cap as i128),
                        ),
                    ]));
                }
            }
            FieldKind::Next { ty } => {
                add_state(
                    &mut ts,
                    &mut env,
                    format!("{}.valid", f.name),
                    Sort::Bool,
                    Expr::Bool(false),
                );
                for (suffix, sort) in leaf_spec(ty) {
                    add_state(
                        &mut ts,
                        &mut env,
                        format!("{}.value{suffix}", f.name),
                        sort,
                        zero_expr(sort),
                    );
                }
            }
            FieldKind::Caller { .. } | FieldKind::Plain { .. } | FieldKind::Probe { .. } => {}
        }
    }

    let mut lower = Lower {
        comp: &comp,
        world: &world,
        cfg,
        env,
        constraints: Vec::new(),
        obligations: BTreeMap::new(),
        shapes: BTreeSet::new(),
        inputs: Vec::new(),
        input_names: BTreeSet::new(),
        local_tys: BTreeMap::new(),
        concrete: BTreeMap::new(),
        params: BTreeSet::new(),
        aliases: BTreeMap::new(),
        prefix: String::new(),
        subst: Subst::default(),
        returned: Expr::Bool(false),
        ret_val: None,
        ret_ty: Ty::Unit,
        loop_flags: Vec::new(),
        caller_sites: BTreeMap::new(),
                    caller_site_records: Vec::new(),
        current_action: String::new(),
        call_counter: 0,
        helper_depth: 0,
        oblig_prefix: String::new(),
        suppress_obligations: false,
        in_guard: false,
    };

    // Plain config fields: specialized from config values;
    // subcomponent handles refuse by name (hierarchy is C2).
    for f in &comp.fields {
        if let FieldKind::Plain { ty } = &f.kind {
            let config_value = cfg.config_values.get(&f.name).or_else(|| {
                f.name
                    .split_once("__")
                    .and_then(|(_, rest)| cfg.config_values.get(rest))
            });
            match (ty, config_value) {
                (Some(ty), Some(text)) => {
                    lower.shape("plain-config-field");
                    lower.subst = owner_subst(&comp, &f.name);
                    let e: syn::Expr = syn::parse_str(text).map_err(|e| {
                        format!("config value for {}: {e}", f.name)
                    })?;
                    lower.suppress_obligations = true;
                    let v = lower.expr(&e, &Expr::Bool(true))?;
                    lower.suppress_obligations = false;
                    for (suffix, sort) in leaf_spec(ty) {
                        let leaf = v
                            .leaves
                            .get(&suffix)
                            .cloned()
                            .unwrap_or_else(|| zero_expr(sort));
                        let leaf = coerce(leaf, sort);
                        lower.env.define(&format!("{}{suffix}", f.name), leaf);
                    }
                    ts.assumptions.push(format!(
                        "plain config field {} specialized to `{text}`",
                        f.name
                    ));
                }
                (Some(ty), None) => {
                    return err(format!(
                        "field {}: plain field `{}` without a config value (config-specialized shape; named refusal)",
                        f.name,
                        ty.describe()
                    ));
                }
                (None, _) => {
                    return err(format!(
                        "field {}: subcomponent handle (hierarchy/composition is C2; named refusal)",
                        f.name
                    ));
                }
            }
        }
    }

    // State defaults: fold literal defaults into init.
    for f in &comp.fields {
        if let (FieldKind::State { ty, .. }, Some(default)) = (&f.kind, &f.default) {
            lower.subst = owner_subst(&comp, &f.name);
            lower.suppress_obligations = true;
            if let Ok(v) = lower.expr(default, &Expr::Bool(true)) {
                for (suffix, sort) in leaf_spec(ty) {
                    if let Some(leaf) = v.leaves.get(&suffix) {
                        if let Some(c) = fold_const(&coerce(leaf.clone(), sort)) {
                            let name = format!("{}{suffix}", f.name);
                            let init = match sort {
                                Sort::Bool => Expr::Bool(c != 0),
                                Sort::Bv(w) => Expr::bv(c as u128, w),
                                Sort::Int => Expr::int(c),
                            };
                            if let Some(slot) =
                                ts.init.iter_mut().find(|(n, _)| *n == name)
                            {
                                slot.1 = init;
                            }
                        }
                    }
                }
            }
            lower.suppress_obligations = false;
        }
    }

    // Actions: callee pseudo-actions + once blocks. Commit
    // blocks run in the COMMIT phase, not the schedule.
    let mut actions: Vec<Action> = Vec::new();
    for (mi, m) in comp.methods.iter().enumerate() {
        match m.kind {
            MethodKind::Once => actions.push(Action {
                name: m.name.clone(),
                // Elaborator node display: component.block
                // (instance.block in a hierarchy); tie-break
                // is smallest display, so this spelling is
                // schedule-significant.
                display: action_display(&comp, cfg, &m.name),
                method: mi,
                family_idx: None,
                site: 0,
                sites: 1,
                base: None,
            }),
            MethodKind::Callee => {
                // Hierarchy: internal callees are reached
                // only through bound caller sites; forwarded
                // interfaces get actions below. Only the
                // top's own callees are external here.
                if !comp.instances.is_empty()
                    && m.name
                        .split_once("__")
                        .is_some_and(|(owner, _)| {
                            comp.instances.iter().any(|i| i == owner)
                        })
                {
                    continue;
                }
                if m.family {
                    let summary = method_summary(&comp, &world, m);
                    let len = summary
                        .touches
                        .iter()
                        .filter_map(|(field, _, _)| {
                            comp.fields
                                .iter()
                                .find(|f| &f.name == field)
                                .and_then(|f| lower.family_len_of(f))
                        })
                        .next()
                        .ok_or_else(|| {
                            format!(
                                "family callee {}: family length not frozen by config (named refusal)",
                                m.name
                            )
                        })?;
                    for i in 0..len {
                        actions.push(Action {
                            name: m.name.clone(),
                            display: format!(
                                "testbench({}[{i}])",
                                action_display(&comp, cfg, &m.name)
                            ),
                            method: mi,
                            family_idx: Some(i),
                            site: 0,
                            sites: 1,
                            base: None,
                        });
                    }
                } else {
                    let sites = cfg.method_sites.get(&m.name).copied().unwrap_or(1);
                    for site in 0..sites {
                        actions.push(Action {
                            name: m.name.clone(),
                            display: format!(
                                "testbench({})",
                                action_display(&comp, cfg, &m.name)
                            ),
                            method: mi,
                            family_idx: None,
                            site,
                            sites,
                            base: None,
                        });
                    }
                }
            }
            MethodKind::Commit | MethodKind::Plain => {}
        }
    }
    // Forwarded hierarchy interfaces are external actions
    // named by the top caller field.
    for (field, callee_name) in &comp.forwarded {
        let mi = comp
            .methods
            .iter()
            .position(|m| &m.name == callee_name)
            .ok_or_else(|| format!("forwarded callee {callee_name} not found"))?;
        if comp.methods[mi].family {
            return err(format!(
                "forwarded family callee {field} -> {callee_name} (named refusal)"
            ));
        }
        actions.push(Action {
            name: callee_name.clone(),
            display: format!("testbench({}.{})", cfg.component, field),
            method: mi,
            family_idx: None,
            site: 0,
            sites: 1,
            base: Some(field.clone()),
        });
    }
    let summaries: Vec<Summary> = actions
        .iter()
        .map(|a| {
            method_summary(&comp, &world, &comp.methods[a.method])
                .resolved(a.family_idx)
        })
        .collect();

    // Vis resolution per field (field vis + callee vis).
    let mut slot_vis: BTreeMap<String, Vis> = BTreeMap::new();
    for f in &comp.fields {
        let vis = match &f.kind {
            FieldKind::Pending { vis, .. } | FieldKind::Batch { vis, .. } => *vis,
            _ => None,
        };
        if let Some(v) = vis {
            slot_vis.insert(f.name.clone(), v);
        }
    }
    // Vis classes from every callee method (bound callees
    // are not actions but their vis still orders setters
    // against readers), then from actions.
    let mut vis_sources: Vec<(Option<Vis>, Summary, String)> = comp
        .methods
        .iter()
        .filter(|m| m.kind == MethodKind::Callee)
        .map(|m| (m.vis, method_summary(&comp, &world, m), m.name.clone()))
        .collect();
    for (ai, a) in actions.iter().enumerate() {
        let m = &comp.methods[a.method];
        vis_sources.push((m.vis, summaries[ai].clone(), m.name.clone()));
    }
    for (vis, summary, mname) in &vis_sources {
        if let Some(v) = vis {
            for (field, _, op) in &summary.touches {
                if *op == Op::Set {
                    match slot_vis.get(field) {
                        Some(existing) if existing != v => {
                            return err(format!(
                                "conflicting vis classes for slot {field}: {} vs {} (declared on field / setting method {})",
                                existing.name(),
                                v.name(),
                                mname
                            ));
                        }
                        _ => {
                            slot_vis.insert(field.clone(), *v);
                        }
                    }
                }
            }
        }
    }

    // Schedule edges: next RAW + vis-generated + witnesses.
    let n = actions.len();
    let mut edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    let add_edge = |edges: &mut BTreeSet<(usize, usize)>, a: usize, b: usize| {
        if a != b {
            edges.insert((a, b));
        }
    };
    for i in 0..n {
        for (field, elem, op) in &summaries[i].touches {
            if *op == Op::NextWrite {
                for j in 0..n {
                    if summaries[j].touches.iter().any(|(f2, e2, o2)| {
                        f2 == field
                            && e2.overlaps(elem)
                            && matches!(o2, Op::NextRead | Op::NextTake)
                    }) {
                        add_edge(&mut edges, i, j);
                    }
                }
            }
            if *op == Op::NextTake {
                for j in 0..n {
                    if summaries[j].touches.iter().any(|(f2, e2, o2)| {
                        f2 == field && e2.overlaps(elem) && *o2 == Op::NextRead
                    }) {
                        add_edge(&mut edges, j, i);
                    }
                }
            }
        }
    }
    // Vis edges: bypass = setter before readers (same-cycle
    // visibility); pipe = readers before setter (carried
    // value visible).
    for (field, vis) in &slot_vis {
        for s in 0..n {
            let setter_elems: Vec<Elem> = summaries[s]
                .touches
                .iter()
                .filter(|(f, _, op)| f == field && *op == Op::Set)
                .map(|(_, e, _)| *e)
                .collect();
            if setter_elems.is_empty() {
                continue;
            }
            for o in 0..n {
                if o == s {
                    continue;
                }
                let touches = summaries[o].touches.iter().any(|(f, e, op)| {
                    f == field
                        && !matches!(op, Op::NextWrite | Op::NextRead | Op::NextTake)
                        && setter_elems.iter().any(|se| se.overlaps(e))
                });
                if touches {
                    match vis {
                        Vis::Bypass => add_edge(&mut edges, s, o),
                        Vis::Pipe => add_edge(&mut edges, o, s),
                    }
                }
            }
        }
    }
    for (a_name, b_name) in &cfg.order_before {
        let a_nodes: Vec<usize> = actions
            .iter()
            .enumerate()
            .filter(|(_, a)| &a.name == a_name)
            .map(|(i, _)| i)
            .collect();
        let b_nodes: Vec<usize> = actions
            .iter()
            .enumerate()
            .filter(|(_, a)| &a.name == b_name)
            .map(|(i, _)| i)
            .collect();
        if a_nodes.is_empty() || b_nodes.is_empty() {
            return err(format!(
                "order witness {a_name} < {b_name}: action not found (named refusal)"
            ));
        }
        for &a in &a_nodes {
            for &b in &b_nodes {
                add_edge(&mut edges, a, b);
            }
        }
    }
    // Encoder-level mutation (formal negative controls only):
    // dropped edges leave the DAG and their pair leaves the
    // ambiguity check, exactly as if derivation had missed
    // the dependency. Recorded in assumptions below.
    let mut dropped_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    for &(a, b) in &cfg.schedule_drop_edges {
        if a >= n || b >= n || !edges.remove(&(a, b)) {
            return err(format!(
                "schedule_drop_edge {a}->{b}: no such derived edge (named refusal)"
            ));
        }
        dropped_edges.insert((a, b));
    }
    // Reachability + ambiguity refusal + cycle refusal.
    let mut reach = vec![vec![false; n]; n];
    for &(a, b) in &edges {
        reach[a][b] = true;
    }
    for k in 0..n {
        for i in 0..n {
            if reach[i][k] {
                for j in 0..n {
                    if reach[k][j] {
                        reach[i][j] = true;
                    }
                }
            }
        }
    }
    for i in 0..n {
        if reach[i][i] {
            return err(format!(
                "schedule cycle (§5) through action {}: combinational loop through #[once] blocks (named refusal)",
                actions[i].display
            ));
        }
    }
    for i in 0..n {
        for j in (i + 1)..n {
            if reach[i][j] || reach[j][i] {
                continue;
            }
            if dropped_edges.contains(&(i, j))
                || dropped_edges.contains(&(j, i))
            {
                continue;
            }
            for (f1, e1, o1) in &summaries[i].touches {
                for (f2, e2, o2) in &summaries[j].touches {
                    if f1 == f2 && e1.overlaps(e2) {
                        let is_batch = matches!(
                            comp.fields
                                .iter()
                                .find(|f| &f.name == f1)
                                .map(|f| &f.kind),
                            Some(FieldKind::Batch { .. })
                        );
                        if o1.observable(*o2, is_batch) {
                            return err(format!(
                                "ambiguous schedule order (§5): {} ({}) and {} ({}) on slot {f1} are unordered and observable; declare vis or an order witness (named refusal)",
                                actions[i].display,
                                o1.name(),
                                actions[j].display,
                                o2.name()
                            ));
                        }
                    }
                }
            }
        }
    }
    // Order selection: explicit (C4 alternate extension /
    // pair subset), validated against the DAG; otherwise
    // topological with tie-break by display name.
    let order: Vec<usize> = match &cfg.schedule_order {
        Some(explicit) => {
            let mut seen = BTreeSet::new();
            for &i in explicit {
                if i >= n || !seen.insert(i) {
                    return err(format!(
                        "schedule_order {explicit:?}: invalid or duplicate action index {i} (named refusal)"
                    ));
                }
            }
            if !cfg.schedule_subset && explicit.len() != n {
                return err(format!(
                    "schedule_order {explicit:?}: not a permutation of {n} actions (named refusal)"
                ));
            }
            if cfg.schedule_subset && explicit.is_empty() {
                return err(
                    "schedule_subset: empty action subset (named refusal)"
                        .to_string(),
                );
            }
            let pos: BTreeMap<usize, usize> = explicit
                .iter()
                .enumerate()
                .map(|(p, &i)| (i, p))
                .collect();
            for &(a, b) in &edges {
                if let (Some(&pa), Some(&pb)) = (pos.get(&a), pos.get(&b)) {
                    if pa > pb {
                        return err(format!(
                            "schedule_order {explicit:?}: violates derived edge {} -> {} (named refusal)",
                            actions[a].display, actions[b].display
                        ));
                    }
                }
            }
            explicit.clone()
        }
        None => {
            if cfg.schedule_subset {
                return err(
                    "schedule_subset without schedule_order (named refusal)"
                        .to_string(),
                );
            }
            let mut order: Vec<usize> = Vec::new();
            let mut done = vec![false; n];
            while order.len() < n {
                let mut ready: Vec<usize> = (0..n)
                    .filter(|&i| {
                        !done[i]
                            && !edges
                                .iter()
                                .any(|&(a, b)| b == i && !done[a])
                    })
                    .collect();
                ready.sort_by(|&a, &b| {
                    actions[a].display.cmp(&actions[b].display)
                });
                let next =
                    *ready.first().ok_or("schedule cycle (named refusal)")?;
                done[next] = true;
                order.push(next);
            }
            order
        }
    };
    let schedule_dag = ScheduleDag {
        actions: actions
            .iter()
            .enumerate()
            .map(|(i, a)| ScheduleAction {
                index: i,
                name: a.name.clone(),
                display: a.display.clone(),
                kind: match comp.methods[a.method].kind {
                    MethodKind::Once => "once".to_string(),
                    _ => "callee".to_string(),
                },
                family_idx: a.family_idx,
                site: a.site,
            })
            .collect(),
        edges: edges.iter().copied().collect(),
        order: order.clone(),
    };
    ts.schedule = order.iter().map(|&i| actions[i].display.clone()).collect();
    ts.assumptions.push(
        "external callee calls occur at their derived-schedule points, at most one per site per tick, in schedule order"
            .to_string(),
    );
    if !comp.instances.is_empty() {
        ts.assumptions.push(
            "hierarchy flattened via construct() bind graph: internal caller sites resolve exactly to callee bodies under derived readiness; only forwarded interfaces are external; unbound subcomponent callees are not callable from the environment"
                .to_string(),
        );
    }
    let unbound_caller = comp.fields.iter().any(|f| {
        matches!(f.kind, FieldKind::Caller { .. })
            && !comp.binds.contains_key(&f.name)
            && !comp.forwarded.contains_key(&f.name)
    });
    if unbound_caller {
        ts.assumptions.push(
            "caller-field downstream readiness and return values are environment inputs per textual site (composition contract is C2)"
                .to_string(),
        );
    }
    ts.assumptions
        .push("no reset tick modeled; boundary state starts at field defaults".to_string());
    for &(a, b) in &dropped_edges {
        ts.assumptions.push(format!(
            "schedule mutation (negative control): derived edge {} -> {} dropped",
            actions[a].display, actions[b].display
        ));
    }
    if cfg.schedule_subset {
        ts.assumptions.push(
            "schedule subset encoding: COMMIT skipped, mid-tick leaf state is the symbolic pre-state (C4 pair commutativity)"
                .to_string(),
        );
    }

    // ----- COMMIT phase (skipped for schedule subsets) -----
    if !cfg.schedule_subset {
    // Auto-commit paired #[next] fields: `x_next` pairs with
    // state field `x` when both exist with matching leaves.
    for f in &comp.fields {
        if let FieldKind::Next { ty } = &f.kind {
            if let Some(base) = f.name.strip_suffix("_next") {
                let paired = comp.fields.iter().any(|g| {
                    g.name == base && matches!(g.kind, FieldKind::State { .. })
                });
                if paired {
                    lower.shape("next-auto-commit");
                    let valid = lower.env.read(&format!("{}.valid", f.name));
                    for (suffix, sort) in leaf_spec(ty) {
                        let key = format!("{base}{suffix}");
                        if lower.env.cur.contains_key(&key) {
                            let cur = lower.env.read(&key);
                            let nxt =
                                lower.env.read(&format!("{}.value{suffix}", f.name));
                            lower.env.assign_if(
                                &key,
                                valid.clone(),
                                coerce(nxt, sort),
                            );
                            let _ = cur;
                        }
                    }
                    lower.env.assign_if(
                        &format!("{}.valid", f.name),
                        Expr::Bool(true),
                        Expr::Bool(false),
                    );
                }
            }
        }
    }
    // Commit blocks in declaration order.
    let mut commit_idx = 0usize;
    for m in comp.methods.iter().filter(|m| m.kind == MethodKind::Commit) {
        lower.subst = owner_subst(&comp, &m.name);
        lower.shape("commit-block");
        lower.prefix = format!("__commit{commit_idx}_");
        commit_idx += 1;
        lower.returned = Expr::Bool(false);
        lower.ret_val = None;
        lower.ret_ty = Ty::Unit;
        lower.block_value(&m.block, &Expr::Bool(true))?;
    }
    lower.prefix = String::new();
    // Clear consumed pending slots at end of COMMIT.
    for f in &comp.fields {
        if let FieldKind::Pending { family, .. } = &f.kind {
            let elems: Vec<Option<usize>> = match family {
                Some(n) => (0..*n).map(Some).collect(),
                None => vec![None],
            };
            for e in elems {
                let prefix = match e {
                    Some(i) => format!("{}[{i}]", f.name),
                    None => f.name.clone(),
                };
                let consumed = lower.env.read(&format!("{prefix}.consumed"));
                lower.env.assign_if(
                    &format!("{prefix}.valid"),
                    consumed.clone(),
                    Expr::Bool(false),
                );
                lower.env.assign_if(
                    &format!("{prefix}.consumed"),
                    consumed,
                    Expr::Bool(false),
                );
            }
        }
    }

    }
    // Post-COMMIT boundary snapshot (C3): the SV register
    // values during this tick's cycle.
    ts.post_commit = ts
        .state
        .iter()
        .map(|v| (v.name.clone(), lower.env.read(&v.name)))
        .collect();

    // ----- ONCE actions in derived schedule order -----
    let mut method_summaries: Vec<MethodSummary> = Vec::new();
    for &ai in &order {
        let a = &actions[ai];
        lower.current_action = a.display.clone();
        let m = comp.methods[a.method].clone();
        lower.subst = owner_subst(&comp, &m.name);
        lower.returned = Expr::Bool(false);
        lower.ret_val = None;
        lower.ret_ty = m.ret.clone();
        match m.kind {
            MethodKind::Once => {
                lower.shape("once-block");
                lower.prefix = format!("__once_{}_", m.name);
                lower.block_value(&m.block, &Expr::Bool(true))?;
            }
            MethodKind::Callee => {
                lower.shape("callee-call");
                let base = match (&a.base, a.family_idx, a.sites) {
                    (Some(b), _, _) => b.clone(),
                    (None, Some(i), _) => format!("{}_{i}", m.name),
                    (None, None, 1) => m.name.clone(),
                    (None, None, _) => format!("{}_site{}", m.name, a.site),
                };
                let called = lower.add_input(format!("{base}_called"), Sort::Bool);
                // Guard + exact derived rdy, evaluated at the
                // call's schedule point.
                lower.prefix = format!("__callee_{base}_");
                if let Some(fp) = &m.family_param {
                    let v = Val::scalar(
                        Ty::Int { width: 64, signed: false, bits: false },
                        Expr::bv(a.family_idx.unwrap_or(0) as u128, 64),
                    );
                    lower.params.insert(lower.mangle(fp));
                    lower.define_local(fp, v, &called);
                }
                let legality = lower.callee_legality(&m, a.family_idx)?;
                if !legality.is_empty() {
                    lower.constraints.push(Expr::implies(
                        called.clone(),
                        Expr::and(legality.clone()),
                    ));
                }
                // Call-point pre snapshot for contract
                // discharge (boundary-state leaves as they
                // stand at this schedule point).
                let pre_snapshot: BTreeMap<String, Expr> = ts
                    .state
                    .iter()
                    .map(|v| (v.name.clone(), lower.env.read(&v.name)))
                    .collect();
                let rdy_expr = if legality.is_empty() {
                    Expr::Bool(true)
                } else {
                    Expr::and(legality.clone())
                };
                // Arguments from inputs; family index is the
                // literal element index.
                let mut arg_i = 0usize;
                let mut arg_inputs: Vec<(String, Vec<(String, String)>)> =
                    Vec::new();
                for (name, ty) in &m.args {
                    let mut leaves = BTreeMap::new();
                    let mut input_leaves = Vec::new();
                    for (suffix, sort) in leaf_spec(ty) {
                        let input_name = format!("{base}_arg{arg_i}{suffix}");
                        let v = lower.add_input(input_name.clone(), sort);
                        input_leaves.push((suffix.clone(), input_name));
                        leaves.insert(suffix, v);
                    }
                    arg_inputs.push((name.clone(), input_leaves));
                    arg_i += 1;
                    lower.params.insert(lower.mangle(name));
                    lower.define_local(
                        name,
                        Val { ty: ty.clone(), leaves },
                        &called,
                    );
                }
                let tail = lower.block_value(&m.block, &called)?;
                let ret = lower.finish_value(tail);
                let mut ret_exprs = Vec::new();
                for (suffix, sort) in leaf_spec(&m.ret) {
                    // A missing return leaf is an encoder gap
                    // (value type narrower than the declared
                    // return type); zero-filling silently
                    // encoded a wrong return value (PackCL
                    // deq payload), so refuse by name.
                    let leaf = ret.leaves.get(&suffix).cloned().ok_or_else(|| {
                        format!(
                            "{}: callee return leaf `{suffix}` missing from lowered value of type {} (named refusal)",
                            m.name,
                            ret.ty.describe()
                        )
                    })?;
                    let out_expr = Expr::ite(
                        called.clone(),
                        coerce(leaf, sort),
                        zero_expr(sort),
                    );
                    ret_exprs.push((suffix.clone(), out_expr.clone()));
                    ts.outputs.push((format!("{base}_ret{suffix}"), out_expr));
                }
                let post_snapshot: BTreeMap<String, Expr> = ts
                    .state
                    .iter()
                    .map(|v| (v.name.clone(), lower.env.read(&v.name)))
                    .collect();
                method_summaries.push(MethodSummary {
                    name: m.name.clone(),
                    base: base.clone(),
                    family_idx: a.family_idx,
                    called_input: format!("{base}_called"),
                    arg_inputs,
                    input_sorts: BTreeMap::new(),
                    ret_exprs,
                    rdy: rdy_expr,
                    pre: pre_snapshot,
                    post: post_snapshot,
                });
            }
            _ => unreachable!(),
        }
        lower.prefix = String::new();
    }

    // ----- finalize -----
    ts.inputs = lower.inputs.clone();
    ts.step = lower.env.assigns.clone();
    ts.constraints = lower.constraints.clone();
    ts.next_state = ts
        .state
        .iter()
        .map(|v| (v.name.clone(), lower.env.read(&v.name)))
        .collect();
    ts.obligations = lower
        .obligations
        .iter()
        .map(|(class, bads)| (class.clone(), Expr::or(bads.clone())))
        .collect();
    if !auto_invariant.is_empty() {
        ts.auto_invariant = Some(Expr::and(auto_invariant));
    }
    // Field-kind shapes (ledger vocabulary) join the
    // body shapes exercised during lowering.
    for f in &comp.fields {
        let shape = match &f.kind {
            FieldKind::State { poison: true, .. } => "poison-field",
            FieldKind::State { .. } => "state-field",
            FieldKind::Pending { family: Some(_), .. } => {
                "pending-slot-family"
            }
            FieldKind::Pending { .. } => "pending-slot",
            FieldKind::Batch { family: Some(_), .. } => {
                "pending-batch-family"
            }
            FieldKind::Batch { .. } => "pending-batch",
            FieldKind::Next { .. } => "next-field",
            FieldKind::Caller { family: Some(_), .. } => "caller-family",
            FieldKind::Caller { .. } => "caller-env",
            FieldKind::Plain { .. } => "plain-config-field",
            FieldKind::Probe { rw: true, .. } => "probe-rw",
            FieldKind::Probe { .. } => "probe-field",
        };
        lower.shapes.insert(shape.to_string());
    }
    if !contracts.is_empty() {
        lower.shapes.insert("contract".to_string());
    }
    if !comp.instances.is_empty() {
        lower.shapes.insert("hierarchy-flattened".to_string());
        lower.shapes.insert("bind-graph".to_string());
        if !comp.forwarded.is_empty() {
            lower.shapes.insert("forwarded-interface".to_string());
        }
    }
    if !lower.caller_site_records.is_empty() {
        lower.shapes.insert("caller-site-record".to_string());
    }
    ts.shapes = lower.shapes.iter().cloned().collect();
    let input_sorts: BTreeMap<String, Sort> =
        ts.inputs.iter().map(|v| (v.name.clone(), v.sort)).collect();
    for summary in &mut method_summaries {
        summary.input_sorts = input_sorts.clone();
    }
    for v in &ts.state {
        ts.leaves
            .insert(v.name.clone(), Expr::var(v.name.clone(), v.sort));
    }
    for v in &ts.inputs {
        ts.leaves
            .insert(v.name.clone(), Expr::var(v.name.clone(), v.sort));
    }
    for (n, e) in &ts.outputs {
        ts.leaves.insert(n.clone(), e.clone());
    }

    let mut caller_sites = lower.caller_site_records.clone();
    drop(lower);
    let mut contracts = contracts;
    let mut schedule_dag = schedule_dag;
    if !comp.instances.is_empty() {
        rename_hierarchy(&comp.instances, &mut ts, &mut method_summaries, &mut contracts, &mut caller_sites);
        for a in &mut schedule_dag.actions {
            for inst in &comp.instances {
                a.name = a.name.replace(&format!("{inst}__"), &format!("{inst}."));
            }
        }
    }
    Ok(Encoded {
        ts,
        invariant: comp.invariant,
        props: comp.props,
        assumes: comp.assumes,
        covers: comp.covers,
        contracts,
        caller_sites,
        methods: method_summaries,
        schedule_dag,
    })
}

