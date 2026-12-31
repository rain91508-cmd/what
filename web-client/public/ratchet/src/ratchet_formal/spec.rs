//! Spec reuse: `#[spec]` pure helpers (bool predicate or
//! integer value return) callable from `#[requires]` /
//! `#[ensures]` /
//! invariant / property predicates. Tier 1 expanded them at
//! census time; Tier 2 makes closed specs (body roots only
//! parameters, other specs, const parameters) named formal
//! objects — a `FunDef` emitted as SMT-LIB `define-fun`,
//! referenced by `Expr::App` — while captured-leaf specs
//! keep the Tier 1 expansion form. Invariant/property/`sva!`
//! predicates keep expansion (the Prop AST has no
//! application node); bounded quantification there unrolls
//! at parse time.
//!
//! A spec is a free function in the model source:
//!
//! ```ignore
//! #[spec]
//! pub fn queue_has_room(count: u32, cap: u32) -> bool {
//!     count < cap
//! }
//! #[requires(queue_has_room(self.count, N as u32))]
//! ```
//!
//! Semantics: expansion is substitution. Parameters bind to
//! the call-site argument expressions (lowered in the
//! call-site census, phase, and `ok` permission); free
//! `self.` / `ok` / `ret` / `old(..)` / `post(..)` leaves in
//! the spec body bind at the call site (hygiene rule,
//! fixture-tested). A spec body may not capture a method
//! argument by name — pass it as a parameter. Recursion in
//! the expansion form refuses by name (closed recursive
//! specs discharge via define-fun-rec / define-funs-rec);
//! expansion depth is
//! capped. After expansion the existing fragment validation
//! runs unchanged, so an out-of-fragment body (division,
//! non-spec calls, dynamic index) refuses at the use site
//! naming the spec. Value-returning specs (integer return)
//! are the Tier 2 ghost/value component: callable wherever
//! an integer expression is, same closed/captured split.

use crate::smt::{DataTypeDef, Expr, FunDef, Sort};
use std::collections::BTreeMap;

/// Maximum nested spec-expansion depth (named cap).
pub const MAX_SPEC_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecParamTy {
    Bool,
    Int {
        width: u32,
        signed: bool,
    },
    /// Inductive datatype (`#[spec(datatype)]` enum): `sort`
    /// is the mangled SMT sort name (definition hash in the
    /// name), `source` the enum name as written.
    Data {
        sort: &'static str,
        source: &'static str,
    },
}

impl SpecParamTy {
    pub fn sort(&self) -> Sort {
        match self {
            SpecParamTy::Bool => Sort::Bool,
            SpecParamTy::Int { width, .. } => Sort::Bv(*width),
            SpecParamTy::Data { sort, .. } => Sort::Data(sort),
        }
    }
    pub fn signed(&self) -> bool {
        match self {
            SpecParamTy::Bool | SpecParamTy::Data { .. } => false,
            SpecParamTy::Int { signed, .. } => *signed,
        }
    }
    pub(crate) fn parse_with(
        ty: &syn::Type,
        ctx: &str,
        datatypes: &BTreeMap<String, DataTypeDef>,
    ) -> Result<SpecParamTy, String> {
        // `Box<T>` is transparent: recursive Rust enums need
        // the indirection, the datatype sort does not.
        if let syn::Type::Path(p) = ty {
            if p.qself.is_none() && p.path.segments.len() == 1 && p.path.segments[0].ident == "Box"
            {
                if let syn::PathArguments::AngleBracketed(ab) = &p.path.segments[0].arguments {
                    if ab.args.len() == 1 {
                        if let syn::GenericArgument::Type(inner) = &ab.args[0] {
                            return Self::parse_with(inner, ctx, datatypes);
                        }
                    }
                }
                return Err(format!(
                    "{ctx}: spec parameter type `Box<..>` outside fragment (only Box<Datatype>; named refusal)"
                ));
            }
        }
        let name = match ty {
            syn::Type::Path(p) if p.qself.is_none() && p.path.segments.len() == 1 => {
                p.path.segments[0].ident.to_string()
            }
            _ => {
                return Err(format!(
                "{ctx}: spec parameter type outside scalar/bool/datatype fragment (named refusal)"
            ))
            }
        };
        if let Some(dt) = datatypes.get(&name) {
            return Ok(SpecParamTy::Data {
                sort: dt.name,
                source: intern(&name),
            });
        }
        Ok(match name.as_str() {
            "bool" => SpecParamTy::Bool,
            "u8" => SpecParamTy::Int { width: 8, signed: false },
            "i8" => SpecParamTy::Int { width: 8, signed: true },
            "u16" => SpecParamTy::Int { width: 16, signed: false },
            "i16" => SpecParamTy::Int { width: 16, signed: true },
            "u32" => SpecParamTy::Int { width: 32, signed: false },
            "i32" => SpecParamTy::Int { width: 32, signed: true },
            "u64" | "usize" => SpecParamTy::Int { width: 64, signed: false },
            "i64" | "isize" => SpecParamTy::Int { width: 64, signed: true },
            "u128" => SpecParamTy::Int { width: 128, signed: false },
            "i128" => SpecParamTy::Int { width: 128, signed: true },
            other => {
                return Err(format!(
                    "{ctx}: spec parameter type `{other}` outside scalar/bool/datatype fragment (declare it #[spec(datatype)] first; named refusal)"
                ))
            }
        })
    }
}

/// One use of a dependent (refinement) type in a spec
/// signature: `Queue<n>`, `Queue<{n + 1}>`, `Queue<3>`, or
/// a non-indexed `NonEmpty`. The index expression is over
/// the spec's own parameters (substituted with call
/// arguments at a call site).
#[derive(Clone)]
pub struct RefinedUse {
    pub type_name: String,
    pub index: Option<syn::Expr>,
}

/// Dependent (refinement) type definition:
/// `#[spec(invariant = "len(self) == N")] pub struct
/// Queue<const N: u32>(pub List);` — a base sort plus an
/// invariant predicate over `self` (the base value) and,
/// for an indexed type, the index binder `N`. A value of
/// the refined type is represented by its base value; the
/// invariant is a proof obligation at every position where
/// a base value enters the refined type (spec argument,
/// spec return), and an assumption inside a spec body
/// whose parameter carries the type. Illegal states are
/// therefore unrepresentable in a discharged contract:
/// e.g. `pop(q: Queue<{n + 1}>) -> Queue<n>` can only be
/// called with a queue proved to hold `n + 1` entries.
#[derive(Clone)]
pub struct RefinedTypeDef {
    pub name: String,
    pub base: SpecParamTy,
    pub index_name: Option<String>,
    pub index_ty: Option<SpecParamTy>,
    pub invariant: syn::Expr,
}

impl std::fmt::Debug for RefinedUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefinedUse")
            .field("type_name", &self.type_name)
            .field("index", &self.index.as_ref().map(|_| "<expr>"))
            .finish()
    }
}

impl std::fmt::Debug for RefinedTypeDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefinedTypeDef")
            .field("name", &self.name)
            .field("base", &self.base)
            .field("index_name", &self.index_name)
            .finish_non_exhaustive()
    }
}

/// Combinator form of a dependent (refinement) type: a
/// base sort plus an invariant `Expr` over the variable
/// `self` (and the optional index variable). `obligation`
/// is the proof obligation for a value entering the type.
#[derive(Clone, Debug)]
pub struct InvariantType {
    pub name: String,
    pub base: Sort,
    pub index: Option<(String, Sort)>,
    pub invariant: Expr,
}

impl InvariantType {
    pub fn new(
        name: &str,
        base: Sort,
        index: Option<(String, Sort)>,
        invariant: Expr,
    ) -> Result<InvariantType, String> {
        if invariant.sort() != Sort::Bool {
            return Err(format!(
                "invariant type `{name}`: invariant must be bool, got {:?} (named refusal)",
                invariant.sort()
            ));
        }
        let mut free = BTreeMap::new();
        invariant.free_vars(&mut free);
        for var in free.keys() {
            if var != "self" && index.as_ref().is_none_or(|(n, _)| n != var) {
                return Err(format!(
                    "invariant type `{name}`: invariant references free variable `{var}` (only `self` and the index; named refusal)"
                ));
            }
        }
        if let Some(sort) = free.get("self") {
            if *sort != base {
                return Err(format!(
                    "invariant type `{name}`: `self` sort {sort:?} does not match base sort {base:?} (named refusal)"
                ));
            }
        }
        Ok(InvariantType {
            name: name.into(),
            base,
            index,
            invariant,
        })
    }

    /// Proof obligation for `value` (at `index`, when the
    /// type is indexed) entering this type.
    pub fn obligation(
        &self,
        value: Expr,
        index: Option<Expr>,
    ) -> Result<Expr, String> {
        if value.sort() != self.base {
            return Err(format!(
                "invariant type `{}`: value sort {:?} does not match base sort {:?} (named refusal)",
                self.name,
                value.sort(),
                self.base
            ));
        }
        let mut subst = BTreeMap::new();
        subst.insert("self".to_string(), value);
        match (&self.index, index) {
            (Some((iname, isort)), Some(ivalue)) => {
                if ivalue.sort() != *isort {
                    return Err(format!(
                        "invariant type `{}`: index sort {:?} does not match index sort {isort:?} (named refusal)",
                        self.name,
                        ivalue.sort()
                    ));
                }
                subst.insert(iname.clone(), ivalue);
            }
            (Some(_), None) => {
                return Err(format!(
                    "invariant type `{}`: indexed type used without an index (named refusal)",
                    self.name
                ));
            }
            (None, Some(_)) => {
                return Err(format!(
                    "invariant type `{}`: non-indexed type used with an index (named refusal)",
                    self.name
                ));
            }
            (None, None) => {}
        }
        Ok(self.invariant.subst(&subst))
    }
}

#[derive(Clone)]
pub struct SpecDef {
    pub name: String,
    /// `#[spec(recursive)]`: recursive spec, lowered as a
    /// `define-fun-rec` formal object (a mutually recursive
    /// group of closed recursive specs lowers as one
    /// `define-funs-rec`). Closed specs only.
    pub recursive: bool,
    pub params: Vec<(String, SpecParamTy)>,
    /// Dependent-type refinement per parameter (parallel to
    /// `params`); the parameter sort is the refined type's
    /// base sort.
    pub param_refinements: Vec<Option<RefinedUse>>,
    /// Return type: Bool for predicate specs, Int for value
    /// specs (Tier 2).
    pub ret: SpecParamTy,
    /// Dependent-type refinement of the return value.
    pub ret_refinement: Option<RefinedUse>,
    pub body: syn::Expr,
}

impl SpecDef {
    /// Carries a dependent (refinement) type parameter or
    /// return: invariant obligations discharge in contracts,
    /// not on the property surface.
    pub fn has_refinement(&self) -> bool {
        self.ret_refinement.is_some()
            || self.param_refinements.iter().any(|r| r.is_some())
    }
}

impl std::fmt::Debug for SpecDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpecDef")
            .field("name", &self.name)
            .field("params", &self.params)
            .field("ret", &self.ret)
            .finish_non_exhaustive()
    }
}

/// Intern a source name to `&'static str` (datatype sort
/// names ride in the `Copy` `Sort`). Bounded by the source
/// set: one small leak per distinct datatype/field name per
/// registry parse.
pub(crate) fn intern(name: &str) -> &'static str {
    Box::leak(name.to_string().into_boxed_str())
}

#[derive(Clone, Debug, Default)]
pub struct SpecRegistry {
    pub specs: BTreeMap<String, SpecDef>,
    /// `#[spec(datatype)]` enums by source name.
    pub datatypes: BTreeMap<String, DataTypeDef>,
    /// Dependent (refinement) types by source name:
    /// `#[spec(invariant = "..")]` tuple structs.
    pub refined: BTreeMap<String, RefinedTypeDef>,
}

impl SpecRegistry {
    pub fn get(&self, name: &str) -> Option<&SpecDef> {
        self.specs.get(name)
    }
    pub fn is_empty(&self) -> bool {
        self.specs.is_empty() && self.datatypes.is_empty() && self.refined.is_empty()
    }
    pub fn refined_type(&self, source: &str) -> Option<&RefinedTypeDef> {
        self.refined.get(source)
    }
    /// Every datatype definition, for query registration.
    pub fn datatype_defs(&self) -> Vec<DataTypeDef> {
        self.datatypes.values().cloned().collect()
    }
    pub fn datatype(&self, source: &str) -> Option<&DataTypeDef> {
        self.datatypes.get(source)
    }
}

fn has_spec_attr(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "spec"))
}

/// Parse a spec parameter/return type: a scalar, bool, a
/// datatype, or a dependent (refinement) type use
/// (`Queue<n>` / `Queue<{n + 1}>` / `NonEmpty`), which
/// lowers to its base sort plus the refinement.
fn parse_spec_type(
    ty: &syn::Type,
    ctx: &str,
    datatypes: &BTreeMap<String, DataTypeDef>,
    refined: &BTreeMap<String, RefinedTypeDef>,
) -> Result<(SpecParamTy, Option<RefinedUse>), String> {
    if let syn::Type::Path(p) = ty {
        if p.qself.is_none() && p.path.segments.len() == 1 {
            let seg = &p.path.segments[0];
            let name = seg.ident.to_string();
            if let Some(def) = refined.get(&name) {
                let args: Vec<&syn::GenericArgument> = match &seg.arguments {
                    syn::PathArguments::None => Vec::new(),
                    syn::PathArguments::AngleBracketed(ab) => ab.args.iter().collect(),
                    syn::PathArguments::Parenthesized(_) => {
                        return Err(format!(
                            "{ctx}: dependent type `{name}` with parenthesized arguments outside fragment (named refusal)"
                        ));
                    }
                };
                let index = match (&def.index_name, args.as_slice()) {
                    (Some(_), [arg]) => Some(match arg {
                        syn::GenericArgument::Const(e) => match e {
                            syn::Expr::Block(b) => match b.block.stmts.as_slice() {
                                [syn::Stmt::Expr(inner, None)] => inner.clone(),
                                _ => {
                                    return Err(format!(
                                        "{ctx}: dependent type `{name}` index must be a single expression (named refusal)"
                                    ));
                                }
                            },
                            other => other.clone(),
                        },
                        // `Queue<n>`: syn spells a bare const
                        // generic argument as a type path.
                        syn::GenericArgument::Type(syn::Type::Path(tp))
                            if tp.qself.is_none() && tp.path.segments.len() == 1 =>
                        {
                            syn::Expr::Path(syn::ExprPath {
                                attrs: Vec::new(),
                                qself: None,
                                path: tp.path.clone(),
                            })
                        }
                        _ => {
                            return Err(format!(
                                "{ctx}: dependent type `{name}` index outside fragment (spell `Queue<n>`, `Queue<{{n + 1}}>`, or `Queue<3>`; named refusal)"
                            ));
                        }
                    }),
                    (Some(iname), _) => {
                        return Err(format!(
                            "{ctx}: dependent type `{name}` is indexed by `{iname}` and needs exactly one index argument (named refusal)"
                        ));
                    }
                    (None, []) => None,
                    (None, _) => {
                        return Err(format!(
                            "{ctx}: dependent type `{name}` is not indexed but was given an index argument (named refusal)"
                        ));
                    }
                };
                return Ok((
                    def.base,
                    Some(RefinedUse {
                        type_name: name,
                        index,
                    }),
                ));
            }
        }
    }
    Ok((SpecParamTy::parse_with(ty, ctx, datatypes)?, None))
}

fn parse_spec_fn(
    f: &syn::ItemFn,
    datatypes: &BTreeMap<String, DataTypeDef>,
    refined: &BTreeMap<String, RefinedTypeDef>,
) -> Result<SpecDef, String> {
    let name = f.sig.ident.to_string();
    let mut recursive = false;
    for a in &f.attrs {
        if a.path()
            .segments
            .last()
            .is_some_and(|sg| sg.ident == "spec")
        {
            match &a.meta {
                syn::Meta::Path(_) => {}
                syn::Meta::List(l) => {
                    let toks = l.tokens.to_string();
                    if toks.trim() == "recursive" {
                        recursive = true;
                    } else {
                        return Err(format!(
                            "spec `{name}`: unknown #[spec({toks})] argument (only `recursive`; named refusal)"
                        ));
                    }
                }
                syn::Meta::NameValue(_) => {
                    return Err(format!(
                        "spec `{name}`: #[spec = ..] form outside fragment (named refusal)"
                    ))
                }
            }
        }
    }
    let ctx = format!("spec `{name}`");
    if !f.sig.generics.params.is_empty() {
        return Err(format!(
            "{ctx}: generic spec parameters are Tier 2 (named refusal)"
        ));
    }
    let (ret, ret_refinement) = match &f.sig.output {
        syn::ReturnType::Type(_, ty) => parse_spec_type(ty, &ctx, datatypes, refined)
            .map_err(|e| {
                if e.contains("dependent type") {
                    e
                } else {
                    format!(
                        "{ctx}: spec return type outside bool/integer/datatype/dependent fragment (named refusal)"
                    )
                }
            })?,
        syn::ReturnType::Default => {
            return Err(format!(
                "{ctx}: spec must return bool, a scalar integer, or a datatype (named refusal)"
            ))
        }
    };
    let mut params = Vec::new();
    let mut param_refinements: Vec<Option<RefinedUse>> = Vec::new();
    for input in &f.sig.inputs {
        match input {
            syn::FnArg::Receiver(_) => {
                return Err(format!(
                    "{ctx}: spec takes no self receiver (named refusal)"
                ))
            }
            syn::FnArg::Typed(t) => {
                let pname = match &*t.pat {
                    syn::Pat::Ident(p) if p.by_ref.is_none() && p.subpat.is_none() => {
                        p.ident.to_string()
                    }
                    _ => {
                        return Err(format!(
                            "{ctx}: spec parameter pattern outside fragment (named refusal)"
                        ))
                    }
                };
                if matches!(
                    pname.as_str(),
                    "self" | "ok" | "ret" | "result" | "old" | "post"
                ) {
                    return Err(format!(
                        "{ctx}: spec parameter `{pname}` shadows a contract leaf (named refusal)"
                    ));
                }
                if params.iter().any(|(n, _)| n == &pname) {
                    return Err(format!(
                        "{ctx}: duplicate spec parameter `{pname}` (named refusal)"
                    ));
                }
                let (pty, refinement) = parse_spec_type(&t.ty, &ctx, datatypes, refined)?;
                params.push((pname, pty));
                param_refinements.push(refinement);
            }
        }
    }
    // Body: a single tail expression.
    let body = match f.block.stmts.as_slice() {
        [syn::Stmt::Expr(e, None)] => e.clone(),
        _ => {
            return Err(format!(
                "{ctx}: spec body must be a single expression (named refusal)"
            ))
        }
    };
    // Index expressions are over the spec's parameters.
    for refinement in param_refinements.iter().chain([&ret_refinement]) {
        if let Some(RefinedUse {
            type_name,
            index: Some(index),
        }) = refinement
        {
            let mut roots = Vec::new();
            expr_roots(index, &mut roots);
            for root in &roots {
                if !params.iter().any(|(n, _)| n == root) {
                    return Err(format!(
                        "{ctx}: dependent type `{type_name}` index references `{root}`, not a spec parameter (named refusal)"
                    ));
                }
            }
        }
    }
    if recursive
        && (ret_refinement.is_some() || param_refinements.iter().any(|r| r.is_some()))
    {
        return Err(format!(
            "{ctx}: recursive spec with a dependent (refinement) type parameter/return outside fragment (the invariant obligation at a recursive call is not generated; named refusal)"
        ));
    }
    Ok(SpecDef {
        name,
        recursive,
        params,
        param_refinements,
        ret,
        ret_refinement,
        body,
    })
}

fn has_datatype_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path()
            .segments
            .last()
            .is_some_and(|sg| sg.ident == "spec")
            && matches!(&a.meta, syn::Meta::List(l) if l.tokens.to_string().trim() == "datatype")
    })
}

/// Parse one `#[spec(datatype)]` enum into a datatype
/// definition. Tuple variants only (unit or tuple fields);
/// field types scalar/bool/declared datatype/`Box<..>`.
/// Constructor and selector SMT names are mangled
/// `Type_Ctor` / `Type_Ctor_<i>` (group uniqueness), and the
/// sort name carries a definition hash so two same-named
/// enums with different shapes never collide in one query.
/// Self-reference hashes over the placeholder `Self`.
fn parse_datatype_enum(
    e: &syn::ItemEnum,
    known: &BTreeMap<String, DataTypeDef>,
) -> Result<DataTypeDef, String> {
    let name = e.ident.to_string();
    let ctx = format!("datatype `{name}`");
    if !e.generics.params.is_empty() {
        return Err(format!(
            "{ctx}: generic datatype parameters outside fragment (named refusal)"
        ));
    }
    if e.variants.is_empty() {
        return Err(format!(
            "{ctx}: datatype has no constructors (named refusal)"
        ));
    }
    // Field sorts need the sort name for self-reference;
    // resolve in two steps: shape first (self as placeholder
    // sort), hash, then rewrite placeholder to mangled name.
    let placeholder: &'static str = intern(&format!("{name}__self_placeholder"));
    let mut with_self = known.clone();
    with_self.insert(
        name.clone(),
        DataTypeDef {
            name: placeholder,
            ctors: Vec::new(),
        },
    );
    let mut ctors: Vec<(String, Vec<(String, Sort)>)> = Vec::new();
    for v in &e.variants {
        let ctor = v.ident.to_string();
        if v.discriminant.is_some() {
            return Err(format!(
                "{ctx}: constructor `{ctor}` has an explicit discriminant (named refusal)"
            ));
        }
        let fields = match &v.fields {
            syn::Fields::Unit => Vec::new(),
            syn::Fields::Unnamed(u) => {
                let mut fs = Vec::new();
                for (i, f) in u.unnamed.iter().enumerate() {
                    let ty = SpecParamTy::parse_with(&f.ty, &ctx, &with_self)?;
                    fs.push((format!("{name}_{ctor}_{i}"), ty.sort()));
                }
                fs
            }
            syn::Fields::Named(_) => {
                return Err(format!(
                "{ctx}: constructor `{ctor}` has named fields (tuple variants only; named refusal)"
            ))
            }
        };
        ctors.push((format!("{name}_{ctor}"), fields));
    }
    // Definition hash over the shape with self-reference
    // spelled `Self` (a hash fixed point is impossible).
    let shape = format!(
        "{:?}",
        ctors
            .iter()
            .map(|(c, fs)| (
                c.clone(),
                fs.iter()
                    .map(|(sel, sort)| (
                        sel.clone(),
                        match sort {
                            Sort::Data(n) if *n == placeholder => "Self".to_string(),
                            other => format!("{other:?}"),
                        },
                    ))
                    .collect::<Vec<_>>(),
            ))
            .collect::<Vec<_>>()
    );
    let mut h: u64 = 0xcbf29ce484222325;
    for b in shape.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let sort_name: &'static str = intern(&format!("{name}__{h:016x}"));
    for (_, fields) in &mut ctors {
        for (_, sort) in fields.iter_mut() {
            if *sort == Sort::Data(placeholder) {
                *sort = Sort::Data(sort_name);
            }
        }
    }
    DataTypeDef::new(sort_name, ctors).map_err(|e| format!("{ctx}: {e}"))
}

fn collect_datatypes(items: &[syn::Item], reg: &mut SpecRegistry) -> Result<(), String> {
    for item in items {
        match item {
            syn::Item::Enum(e) if has_datatype_attr(&e.attrs) => {
                let source = e.ident.to_string();
                if reg.datatypes.contains_key(&source) {
                    return Err(format!(
                        "datatype `{source}` defined twice in the source set (named refusal)"
                    ));
                }
                // Field types may name datatypes declared
                // earlier in the source set (mutual datatypes
                // via the combinator form / one query group).
                let def = parse_datatype_enum(e, &reg.datatypes)?;
                reg.datatypes.insert(source, def);
            }
            syn::Item::Mod(m) => {
                if let Some((_, items)) = &m.content {
                    collect_datatypes(items, reg)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn refined_invariant_attr(attrs: &[syn::Attribute]) -> Option<Result<String, String>> {
    for a in attrs {
        if a.path()
            .segments
            .last()
            .is_some_and(|sg| sg.ident == "spec")
        {
            if let syn::Meta::List(l) = &a.meta {
                let toks = l.tokens.to_string();
                if toks.trim_start().starts_with("invariant") {
                    return Some(
                        a.parse_args::<syn::MetaNameValue>()
                            .map_err(|e| format!("dependent type invariant attribute: {e}"))
                            .and_then(|nv| match nv.value {
                                syn::Expr::Lit(lit) => match lit.lit {
                                    syn::Lit::Str(text) => Ok(text.value()),
                                    _ => Err(
                                        "dependent type invariant must be a string literal (named refusal)"
                                            .to_string(),
                                    ),
                                },
                                _ => Err(
                                    "dependent type invariant must be a string literal (named refusal)"
                                        .to_string(),
                                ),
                            }),
                    );
                }
            }
        }
    }
    None
}

/// Parse one dependent (refinement) type declaration:
/// `#[spec(invariant = "<pred>")] pub struct
/// Queue<const N: u32>(pub List);` Tuple struct with one
/// field (the base value); at most one const index
/// parameter. The invariant is a contract-fragment
/// predicate over `self` and the index binder, calling
/// `#[spec]` helpers / datatype constructors.
fn parse_refined_struct(
    st: &syn::ItemStruct,
    datatypes: &BTreeMap<String, DataTypeDef>,
    invariant_text: &str,
) -> Result<RefinedTypeDef, String> {
    let name = st.ident.to_string();
    let ctx = format!("dependent type `{name}`");
    let mut index_name = None;
    let mut index_ty = None;
    for param in &st.generics.params {
        match param {
            syn::GenericParam::Const(c) if index_name.is_none() => {
                index_name = Some(c.ident.to_string());
                index_ty = Some(SpecParamTy::parse_with(&c.ty, &ctx, datatypes)?);
                if !matches!(index_ty, Some(SpecParamTy::Int { .. })) {
                    return Err(format!(
                        "{ctx}: index parameter must be an integer type (named refusal)"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "{ctx}: only one const index parameter is supported (named refusal)"
                ));
            }
        }
    }
    let base = match &st.fields {
        syn::Fields::Unnamed(u) if u.unnamed.len() == 1 => {
            SpecParamTy::parse_with(&u.unnamed[0].ty, &ctx, datatypes)?
        }
        _ => {
            return Err(format!(
                "{ctx}: dependent type must be a tuple struct with exactly one field, the base value (named refusal)"
            ));
        }
    };
    let invariant: syn::Expr = syn::parse_str(invariant_text).map_err(|e| {
        format!("{ctx}: invariant `{invariant_text}` does not parse: {e} (named refusal)")
    })?;
    Ok(RefinedTypeDef {
        name,
        base,
        index_name,
        index_ty,
        invariant,
    })
}

fn collect_refined(items: &[syn::Item], reg: &mut SpecRegistry) -> Result<(), String> {
    for item in items {
        match item {
            syn::Item::Struct(st) => {
                if let Some(invariant) = refined_invariant_attr(&st.attrs) {
                    let invariant = invariant?;
                    let source = st.ident.to_string();
                    if reg.refined.contains_key(&source) || reg.datatypes.contains_key(&source) {
                        return Err(format!(
                            "dependent type `{source}` defined twice in the source set (named refusal)"
                        ));
                    }
                    let def = parse_refined_struct(st, &reg.datatypes, &invariant)?;
                    reg.refined.insert(source, def);
                }
            }
            syn::Item::Mod(m) => {
                if let Some((_, items)) = &m.content {
                    collect_refined(items, reg)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_specs(items: &[syn::Item], reg: &mut SpecRegistry) -> Result<(), String> {
    for item in items {
        match item {
            syn::Item::Fn(f) if has_spec_attr(&f.attrs) => {
                let def = parse_spec_fn(f, &reg.datatypes, &reg.refined)?;
                if reg.specs.insert(def.name.clone(), def.clone()).is_some() {
                    return Err(format!(
                        "spec `{}` defined twice in the source set (named refusal)",
                        def.name
                    ));
                }
            }
            syn::Item::Mod(m) => {
                if let Some((_, items)) = &m.content {
                    collect_specs(items, reg)?;
                }
            }
            syn::Item::Impl(imp) => {
                for it in &imp.items {
                    if let syn::ImplItem::Fn(m) = it {
                        if has_spec_attr(&m.attrs) {
                            // Associated spec: same validation,
                            // via a synthetic free-fn view.
                            let f = syn::ItemFn {
                                attrs: m.attrs.clone(),
                                vis: m.vis.clone(),
                                sig: m.sig.clone(),
                                block: Box::new(m.block.clone()),
                            };
                            let def = parse_spec_fn(&f, &reg.datatypes, &reg.refined)?;
                            if reg.specs.insert(def.name.clone(), def.clone()).is_some() {
                                return Err(format!(
                                    "spec `{}` defined twice in the source set (named refusal)",
                                    def.name
                                ));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Collect every `#[spec]` definition and `#[spec(datatype)]`
/// enum in the parsed source set (top level, inline modules,
/// impl blocks). Datatypes collect first so spec signatures
/// can name them regardless of declaration order.
pub fn parse_specs(files: &[syn::File]) -> Result<SpecRegistry, String> {
    let mut reg = SpecRegistry::default();
    for file in files {
        collect_datatypes(&file.items, &mut reg)?;
    }
    for file in files {
        collect_refined(&file.items, &mut reg)?;
    }
    for file in files {
        collect_specs(&file.items, &mut reg)?;
    }
    // Invariant predicates are closed over `self`, the
    // index binder, spec helpers, and datatype
    // constructors: anything else would capture a call-site
    // leaf, which a type invariant must not do.
    for def in reg.refined.values() {
        let mut roots = Vec::new();
        expr_roots(&def.invariant, &mut roots);
        for root in &roots {
            let known = root == "self"
                || root == "Box"
                || Some(root) == def.index_name.as_ref()
                || reg.specs.contains_key(root)
                || reg.datatypes.contains_key(root);
            if !known {
                return Err(format!(
                    "dependent type `{}`: invariant references `{root}` (only `self`, the index, #[spec] helpers, and datatype constructors; named refusal)",
                    def.name
                ));
            }
        }
        if reg.specs.contains_key(&def.name) {
            return Err(format!(
                "dependent type `{}` collides with a spec of the same name (named refusal)",
                def.name
            ));
        }
    }
    Ok(reg)
}

/// Root identifiers referenced by an expression (leaf roots
/// and call names), for capture checks.
pub fn expr_roots(e: &syn::Expr, out: &mut Vec<String>) {
    match e {
        syn::Expr::Path(p) => {
            if let Some(seg) = p.path.segments.first() {
                out.push(seg.ident.to_string());
            }
        }
        syn::Expr::Field(f) => expr_roots(&f.base, out),
        syn::Expr::Index(ix) => {
            expr_roots(&ix.expr, out);
            expr_roots(&ix.index, out);
        }
        syn::Expr::MethodCall(mc) => {
            expr_roots(&mc.receiver, out);
            for a in &mc.args {
                expr_roots(a, out);
            }
        }
        syn::Expr::Call(c) => {
            expr_roots(&c.func, out);
            for a in &c.args {
                expr_roots(a, out);
            }
        }
        syn::Expr::Binary(b) => {
            expr_roots(&b.left, out);
            expr_roots(&b.right, out);
        }
        syn::Expr::Unary(u) => expr_roots(&u.expr, out),
        syn::Expr::Paren(p) => expr_roots(&p.expr, out),
        syn::Expr::Group(g) => expr_roots(&g.expr, out),
        syn::Expr::Cast(c) => expr_roots(&c.expr, out),
        syn::Expr::Block(b) => {
            for stmt in &b.block.stmts {
                if let syn::Stmt::Expr(e, _) = stmt {
                    expr_roots(e, out);
                }
            }
        }
        syn::Expr::Match(m) => {
            expr_roots(&m.expr, out);
            for arm in &m.arms {
                // Pattern binders are local roots, not
                // captures; constructor path roots (the
                // datatype name) are.
                if let syn::Pat::TupleStruct(t) = &arm.pat {
                    if let Some(seg) = t.path.segments.first() {
                        out.push(seg.ident.to_string());
                    }
                }
                if let syn::Pat::Path(p) = &arm.pat {
                    if let Some(seg) = p.path.segments.first() {
                        out.push(seg.ident.to_string());
                    }
                }
                let mut bound: Vec<String> = Vec::new();
                fn pat_idents(p: &syn::Pat, out: &mut Vec<String>) {
                    match p {
                        syn::Pat::Ident(i) => out.push(i.ident.to_string()),
                        syn::Pat::TupleStruct(t) => {
                            for e in &t.elems {
                                pat_idents(e, out);
                            }
                        }
                        syn::Pat::Tuple(t) => {
                            for e in &t.elems {
                                pat_idents(e, out);
                            }
                        }
                        syn::Pat::Reference(r) => pat_idents(&r.pat, out),
                        syn::Pat::Paren(p) => pat_idents(&p.pat, out),
                        syn::Pat::Or(o) => {
                            for c in &o.cases {
                                pat_idents(c, out);
                            }
                        }
                        _ => {}
                    }
                }
                pat_idents(&arm.pat, &mut bound);
                let mut inner = Vec::new();
                if let Some((_, guard)) = &arm.guard {
                    expr_roots(guard, &mut inner);
                }
                expr_roots(&arm.body, &mut inner);
                out.extend(inner.into_iter().filter(|r| !bound.contains(r)));
            }
        }
        syn::Expr::Reference(r) => expr_roots(&r.expr, out),
        syn::Expr::If(i) => {
            expr_roots(&i.cond, out);
            for stmt in &i.then_branch.stmts {
                if let syn::Stmt::Expr(e, _) = stmt {
                    expr_roots(e, out);
                }
            }
            if let Some((_, e)) = &i.else_branch {
                expr_roots(e, out);
            }
        }
        _ => {}
    }
}

/// Simultaneous parameter substitution on a spec body AST
/// (property-surface expansion path). Inserted argument
/// expressions are not re-substituted, so an argument naming
/// another parameter cannot be captured.
pub fn substitute_params(body: &syn::Expr, args: &BTreeMap<String, syn::Expr>) -> syn::Expr {
    match body {
        syn::Expr::Path(p) if p.path.segments.len() == 1 => {
            let name = p.path.segments[0].ident.to_string();
            match args.get(&name) {
                Some(arg) => {
                    let arg = arg.clone();
                    syn::parse_quote!((#arg))
                }
                None => body.clone(),
            }
        }
        syn::Expr::Paren(p) => {
            let inner = substitute_params(&p.expr, args);
            syn::parse_quote!((#inner))
        }
        syn::Expr::Group(g) => substitute_params(&g.expr, args),
        syn::Expr::Unary(u) => {
            let inner = substitute_params(&u.expr, args);
            let op = u.op;
            syn::parse_quote!(#op (#inner))
        }
        syn::Expr::Binary(b) => {
            let l = substitute_params(&b.left, args);
            let r = substitute_params(&b.right, args);
            let op = b.op;
            syn::parse_quote!((#l) #op (#r))
        }
        syn::Expr::Call(c) => {
            let func = substitute_params(&c.func, args);
            let cargs: Vec<syn::Expr> = c.args.iter().map(|a| substitute_params(a, args)).collect();
            syn::parse_quote!(#func(#(#cargs),*))
        }
        syn::Expr::MethodCall(mc) => {
            let recv = substitute_params(&mc.receiver, args);
            let method = &mc.method;
            let cargs: Vec<syn::Expr> =
                mc.args.iter().map(|a| substitute_params(a, args)).collect();
            syn::parse_quote!((#recv).#method(#(#cargs),*))
        }
        syn::Expr::Field(f) => {
            let base = substitute_params(&f.base, args);
            let member = &f.member;
            syn::parse_quote!((#base).#member)
        }
        syn::Expr::Index(ix) => {
            let base = substitute_params(&ix.expr, args);
            let index = substitute_params(&ix.index, args);
            syn::parse_quote!((#base)[#index])
        }
        syn::Expr::Cast(c) => {
            let inner = substitute_params(&c.expr, args);
            let ty = &c.ty;
            syn::parse_quote!((#inner) as #ty)
        }
        syn::Expr::Reference(r) => {
            let inner = substitute_params(&r.expr, args);
            syn::parse_quote!(&(#inner))
        }
        syn::Expr::Match(m) => {
            // Datatype match: scrutinee substitutes; arm
            // patterns bind fresh names (not parameters), arm
            // bodies substitute with binders shadowed out.
            let scrut = substitute_params(&m.expr, args);
            let arms: Vec<syn::Arm> = m
                .arms
                .iter()
                .map(|arm| {
                    let mut bound: Vec<String> = Vec::new();
                    fn pat_idents(p: &syn::Pat, out: &mut Vec<String>) {
                        match p {
                            syn::Pat::Ident(i) => out.push(i.ident.to_string()),
                            syn::Pat::TupleStruct(t) => {
                                for e in &t.elems {
                                    pat_idents(e, out);
                                }
                            }
                            syn::Pat::Tuple(t) => {
                                for e in &t.elems {
                                    pat_idents(e, out);
                                }
                            }
                            syn::Pat::Reference(r) => pat_idents(&r.pat, out),
                            syn::Pat::Paren(p) => pat_idents(&p.pat, out),
                            syn::Pat::Or(o) => {
                                for c in &o.cases {
                                    pat_idents(c, out);
                                }
                            }
                            _ => {}
                        }
                    }
                    pat_idents(&arm.pat, &mut bound);
                    let inner: BTreeMap<String, syn::Expr> = args
                        .iter()
                        .filter(|(k, _)| !bound.contains(k))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    let mut arm = arm.clone();
                    if let Some((_, guard)) = &mut arm.guard {
                        **guard = substitute_params(guard, &inner);
                    }
                    *arm.body = substitute_params(&arm.body, &inner);
                    arm
                })
                .collect();
            syn::parse_quote!(match #scrut { #(#arms),* })
        }
        other => other.clone(),
    }
}

// ---------- combinator form ----------

/// Programmatic spec (combinator form): a named predicate
/// or value function over parameter leaves. Tier 2: `call(..)`
/// is a named application (`Expr::App`) and `fun_def()`
/// is the definition to register on the contract/query —
/// the same define-fun form as a closed source `#[spec]`.
/// `expand(..)` keeps the Tier 1 substitution form for
/// differential checks.
#[derive(Clone, Debug)]
pub struct SpecPredicate {
    pub name: String,
    pub recursive: bool,
    /// Inductive datatypes the body/params reference;
    /// carried onto the `FunDef` so query registration
    /// declares them.
    pub datatypes: Vec<DataTypeDef>,
    /// (parameter name, sort, signed)
    pub params: Vec<(String, Sort, bool)>,
    /// Body over `Expr::var(param_name, sort)` leaves.
    pub body: Expr,
}

impl SpecPredicate {
    pub fn new(
        name: &str,
        params: Vec<(String, Sort, bool)>,
        body: Expr,
    ) -> Result<SpecPredicate, String> {
        // Bool body = predicate spec; BV/Int body = value
        // spec (Tier 2). Both are named formal objects.
        Ok(SpecPredicate {
            name: name.into(),
            recursive: false,
            datatypes: Vec::new(),
            params,
            body,
        })
    }

    /// Recursive combinator spec: body may apply itself via
    /// `self_call(..)`; emitted `define-fun-rec`.
    pub fn new_recursive(
        name: &str,
        params: Vec<(String, Sort, bool)>,
        body: Expr,
    ) -> Result<SpecPredicate, String> {
        Ok(SpecPredicate {
            name: name.into(),
            recursive: true,
            datatypes: Vec::new(),
            params,
            body,
        })
    }
    /// Attach the inductive datatypes this spec references
    /// (combinator form of `#[spec(datatype)]`).
    pub fn with_datatypes(mut self, datatypes: Vec<DataTypeDef>) -> SpecPredicate {
        self.datatypes = datatypes;
        self
    }
    /// Self-application node for a recursive spec body.
    /// The name is the placeholder the definition lowering
    /// rewrites to the mangled definition name; combinator
    /// bodies spell it through `fun_def()` identity: the
    /// placeholder is `spec__<name>__self`.
    pub fn self_call(&self, args: Vec<Expr>) -> Result<Expr, String> {
        if !self.recursive {
            return Err(format!(
                "spec `{}` is not recursive: self_call outside fragment (named refusal)",
                self.name
            ));
        }
        self.check_args(&args)?;
        Ok(Expr::App(
            format!("spec__{}__self", self.name),
            args,
            self.body.sort(),
        ))
    }
    fn check_args(&self, args: &[Expr]) -> Result<(), String> {
        if args.len() != self.params.len() {
            return Err(format!(
                "spec `{}` takes {} argument(s), got {} (named refusal)",
                self.name,
                self.params.len(),
                args.len()
            ));
        }
        for ((pname, sort, _), arg) in self.params.iter().zip(args.iter()) {
            if arg.sort() != *sort {
                return Err(format!(
                    "spec `{}` parameter `{pname}`: argument sort {:?} != parameter sort {:?} (named refusal)",
                    self.name,
                    arg.sort(),
                    sort
                ));
            }
        }
        Ok(())
    }

    /// The named definition (define-fun form) for this spec.
    pub fn fun_def(&self) -> FunDef {
        let params: Vec<(String, Sort)> = self
            .params
            .iter()
            .map(|(n, sort, _)| (n.clone(), *sort))
            .collect();
        // Recursive identity: hash the body with the
        // self-placeholder, then rewrite the placeholder to
        // the mangled name (a hash fixed point is impossible;
        // placeholder hashing is deterministic and
        // collision-safe in the same sense as define-fun).
        let name = FunDef::mangled_name(&self.name, &params, &self.body);
        let body = if self.recursive {
            rewrite_app_name(&self.body, &format!("spec__{}__self", self.name), &name)
        } else {
            self.body.clone()
        };
        FunDef {
            name,
            params,
            body,
            recursive: self.recursive,
            datatypes: self.datatypes.clone(),
        }
    }

    /// Spec-reference node: named application of this spec
    /// at a contract site. Register `fun_def()` on the
    /// contract (or query) alongside it.
    pub fn call(&self, args: Vec<Expr>) -> Result<Expr, String> {
        self.check_args(&args)?;
        Ok(Expr::App(self.fun_def().name, args, self.body.sort()))
    }

    /// Tier 1 expansion form: substitute argument
    /// expressions for parameter leaves.
    pub fn expand(&self, args: Vec<Expr>) -> Result<Expr, String> {
        if self.recursive {
            return Err(format!(
                "spec `{}` is recursive: no finite expansion form (named refusal; define-fun-rec/define-funs-rec discharge only)",
                self.name
            ));
        }
        self.check_args(&args)?;
        let subst: BTreeMap<String, Expr> = self
            .params
            .iter()
            .map(|(pname, _, _)| pname.clone())
            .zip(args)
            .collect();
        Ok(self.body.subst(&subst))
    }

    /// Mutually recursive group definitions: every member
    /// must be `new_recursive`, bodies apply group members
    /// through their `self_call` placeholders
    /// (`spec__<name>__self`). Returns one `FunDef` per
    /// member, in input order, emitted by the query as a
    /// single `define-funs-rec`. Group identity is one
    /// hash over all placeholder-form bodies (canonical
    /// name order), so changing any member renames all.
    /// Refuses by name: non-recursive member, duplicate
    /// member name, placeholder application of a spec
    /// outside the group.
    pub fn fun_defs_group(specs: &[SpecPredicate]) -> Result<Vec<FunDef>, String> {
        let mut names: Vec<&str> = Vec::new();
        for s in specs {
            if !s.recursive {
                return Err(format!(
                    "spec `{}` is not recursive: mutually recursive group members must all be recursive (named refusal)",
                    s.name
                ));
            }
            if names.contains(&s.name.as_str()) {
                return Err(format!(
                    "mutually recursive group has duplicate spec `{}` (named refusal)",
                    s.name
                ));
            }
            names.push(&s.name);
        }
        for s in specs {
            let mut apps = Vec::new();
            s.body.app_names(&mut apps);
            for app in &apps {
                if let Some(member) = app
                    .strip_prefix("spec__")
                    .and_then(|r| r.strip_suffix("__self"))
                {
                    if !specs.iter().any(|o| o.name == member) {
                        return Err(format!(
                            "spec `{}` applies `{member}`, which is not in the mutually recursive group (named refusal)",
                            s.name
                        ));
                    }
                }
            }
        }
        let params_of = |s: &SpecPredicate| -> Vec<(String, Sort)> {
            s.params
                .iter()
                .map(|(n, sort, _)| (n.clone(), *sort))
                .collect()
        };
        let mut canonical: Vec<&SpecPredicate> = specs.iter().collect();
        canonical.sort_by(|a, b| a.name.cmp(&b.name));
        let member_params: Vec<Vec<(String, Sort)>> =
            canonical.iter().map(|s| params_of(s)).collect();
        let members: Vec<(&str, &[(String, Sort)], &Expr)> = canonical
            .iter()
            .zip(member_params.iter())
            .map(|(s, params)| (s.name.as_str(), params.as_slice(), &s.body))
            .collect();
        let hash = FunDef::group_hash(&members);
        let mangled = |name: &str| format!("spec__{name}__{hash}");
        Ok(specs
            .iter()
            .map(|s| {
                let mut body = s.body.clone();
                for o in specs {
                    body = rewrite_app_name(
                        &body,
                        &format!("spec__{}__self", o.name),
                        &mangled(&o.name),
                    );
                }
                FunDef {
                    name: mangled(&s.name),
                    params: params_of(s),
                    body,
                    recursive: true,
                    datatypes: s.datatypes.clone(),
                }
            })
            .collect())
    }

    /// Application of this spec as a member of a mutually
    /// recursive group (see `fun_defs_group`): the named
    /// application carries the group-mangled name. Register
    /// `fun_defs_group(specs)` on the query alongside it.
    pub fn group_call(&self, specs: &[SpecPredicate], args: Vec<Expr>) -> Result<Expr, String> {
        self.check_args(&args)?;
        let defs = Self::fun_defs_group(specs)?;
        let idx = specs
            .iter()
            .position(|s| s.name == self.name)
            .ok_or_else(|| {
                format!(
                    "spec `{}` is not in the mutually recursive group (named refusal)",
                    self.name
                )
            })?;
        Ok(Expr::App(defs[idx].name.clone(), args, self.body.sort()))
    }
}

/// Value-spec combinator form (Tier 2): same named-object
/// machinery as `SpecPredicate`, with an integer-sorted
/// body. The alias keeps call sites readable; `call(..)`
/// carries the return sort on the application node.
pub type SpecValue = SpecPredicate;

/// Rewrite every application of `from` to `to` (recursive
/// spec self-placeholder -> mangled definition name).
pub(crate) fn rewrite_app_name(e: &Expr, from: &str, to: &str) -> Expr {
    match e {
        Expr::App(name, args, sort) => Expr::App(
            if name == from {
                to.to_string()
            } else {
                name.clone()
            },
            args.iter().map(|a| rewrite_app_name(a, from, to)).collect(),
            *sort,
        ),
        Expr::DataApp(name, args, sort) => Expr::DataApp(
            name.clone(),
            args.iter().map(|a| rewrite_app_name(a, from, to)).collect(),
            *sort,
        ),
        Expr::Not(a) => rewrite_app_name(a, from, to).not(),
        Expr::And(v) => Expr::and(v.iter().map(|x| rewrite_app_name(x, from, to)).collect()),
        Expr::Or(v) => Expr::or(v.iter().map(|x| rewrite_app_name(x, from, to)).collect()),
        Expr::Implies(a, b) => {
            Expr::implies(rewrite_app_name(a, from, to), rewrite_app_name(b, from, to))
        }
        Expr::Eq(a, b) => Expr::eq(rewrite_app_name(a, from, to), rewrite_app_name(b, from, to)),
        Expr::Ite(c, a, b) => Expr::ite(
            rewrite_app_name(c, from, to),
            rewrite_app_name(a, from, to),
            rewrite_app_name(b, from, to),
        ),
        Expr::BvBin(op, a, b) => Expr::BvBin(
            op,
            Box::new(rewrite_app_name(a, from, to)),
            Box::new(rewrite_app_name(b, from, to)),
        ),
        Expr::BvCmp(op, a, b) => Expr::BvCmp(
            op,
            Box::new(rewrite_app_name(a, from, to)),
            Box::new(rewrite_app_name(b, from, to)),
        ),
        Expr::BvNot(a) => Expr::BvNot(Box::new(rewrite_app_name(a, from, to))),
        Expr::BvNeg(a) => Expr::BvNeg(Box::new(rewrite_app_name(a, from, to))),
        Expr::ZExt(a, w) => rewrite_app_name(a, from, to).zext(*w),
        Expr::SExt(a, w) => rewrite_app_name(a, from, to).sext(*w),
        Expr::Extract(a, hi, lo) => {
            Expr::Extract(Box::new(rewrite_app_name(a, from, to)), *hi, *lo)
        }
        Expr::Concat(a, b) => Expr::Concat(
            Box::new(rewrite_app_name(a, from, to)),
            Box::new(rewrite_app_name(b, from, to)),
        ),
        Expr::Forall(binders, body) => {
            Expr::Forall(binders.clone(), Box::new(rewrite_app_name(body, from, to)))
        }
        Expr::Exists(binders, body) => {
            Expr::Exists(binders.clone(), Box::new(rewrite_app_name(body, from, to)))
        }
        Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => e.clone(),
    }
}
