//! Source parsing: collect component/payload/helper/const
//! definitions from Rust source text (syn AST, D10).

use crate::{EmitError, SourceFile};
use ratchet::sv::SynthClass;
use ratchet::Vis;
use std::collections::BTreeMap;
use syn::parse::Parser as _;
use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, Fields, Generics, ImplItem, Item, Signature, Token, Type};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldClass {
    State,
    Pending,
    Next,
    Caller,
    Plain,
    Probe,
}

#[derive(Clone)]
pub struct FieldDef {
    pub name: String,
    pub ty: Type,
    pub class: FieldClass,
    pub vis: Option<Vis>,
    pub default: Option<Expr>,
    pub uninit: bool,
    /// `#[probe(layer = "...", expr = ...)]` (spec probe
    /// layers) or `#[probe(rw, layer = "...", target = ...)]`
    /// (force/release Q7). Emission policy per layer is an
    /// `EmitConfig` argument (strip default, ports/bind per
    /// layer, ruled Q8); force itself is CL-sim only.
    pub probe: Option<ProbeDef>,
}

#[derive(Clone)]
pub struct ProbeDef {
    pub layer: String,
    pub expr: Option<Expr>,
    pub rw: bool,
    pub target: Option<Expr>,
}

#[derive(Clone)]
pub struct StructDef {
    pub name: String,
    pub generics: Generics,
    pub fields: Vec<FieldDef>,
    /// `Some` iff `#[cl_component(..)]` marked.
    pub component: Option<SynthClass>,
}

#[derive(Clone)]
pub struct EnumDef {
    pub generics: Generics,
    /// Variant name -> payload fields (field name if struct-style).
    pub variants: Vec<(String, Vec<(Option<String>, Type)>)>,
}

#[derive(Clone)]
pub enum MethodKind {
    Callee {
        guard: Option<Expr>,
        vis: Option<Vis>,
        family: bool,
    },
    Once,
    Commit,
    /// Plain method: component pure method / associated helper.
    Plain,
}

#[derive(Clone)]
pub struct MethodDef {
    pub name: String,
    pub kind: MethodKind,
    pub sig: Signature,
    pub block: syn::Block,
}

#[derive(Clone)]
pub struct ImplDef {
    pub self_name: String,
    pub methods: Vec<MethodDef>,
}

#[derive(Clone)]
pub struct FnDef {
    /// Qualified name as written at call sites (`pure::f`, `f`).
    pub qual: String,
    pub sig: Signature,
    pub block: syn::Block,
}

/// One `#[cl_interface]` trait (§3 API/impl): method signatures for
/// resolving `ContractCaller<Marker<..>>` field types to arg/ret.
#[derive(Clone)]
pub struct InterfaceDef {
    pub generics: Generics,
    /// Method name -> (arg types, return type).
    pub methods: Vec<(String, Vec<Type>, Type)>,
}

#[derive(Default)]
pub struct World {
    pub interfaces: BTreeMap<String, InterfaceDef>,
    pub structs: BTreeMap<String, StructDef>,
    pub enums: BTreeMap<String, EnumDef>,
    pub impls: Vec<ImplDef>,
    pub fns: Vec<FnDef>,
    pub consts: BTreeMap<String, (Type, Expr)>,
    // Associated consts live in `consts` under `Type::NAME`
    // keys (`FpDivSqrtState::IDLE`); see collect_items.
    pub aliases: BTreeMap<String, Type>,
}

fn attr_name(attr: &Attribute) -> String {
    attr.path()
        .segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn has_attr(attrs: &[Attribute], name: &str) -> bool {
    attrs.iter().any(|a| attr_name(a) == name)
}

/// Split attribute token stream at top-level commas.
pub fn split_top_level_pub(tokens: proc_macro2::TokenStream) -> Vec<proc_macro2::TokenStream> {
    let mut parts = Vec::new();
    let mut cur = proc_macro2::TokenStream::new();
    for tt in tokens {
        match &tt {
            proc_macro2::TokenTree::Punct(p) if p.as_char() == ',' => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.extend([tt]),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn attr_tokens(attr: &Attribute) -> proc_macro2::TokenStream {
    match &attr.meta {
        syn::Meta::List(l) => l.tokens.clone(),
        _ => proc_macro2::TokenStream::new(),
    }
}

fn parse_vis(tokens: &proc_macro2::TokenStream) -> Option<Vis> {
    let s = tokens.to_string();
    if s.contains("bypass") {
        Some(Vis::Bypass)
    } else if s.contains("pipe") {
        Some(Vis::Pipe)
    } else {
        None
    }
}

fn field_def(f: &syn::Field, idx: usize) -> Result<FieldDef, EmitError> {
    let name = f
        .ident
        .as_ref()
        .map(|i| i.to_string())
        .unwrap_or_else(|| idx.to_string());
    let mut class = FieldClass::Plain;
    let mut vis = None;
    let mut default = None;
    let mut uninit = false;
    let mut probe: Option<ProbeDef> = None;
    for attr in &f.attrs {
        match attr_name(attr).as_str() {
            "state" => {
                class = FieldClass::State;
                for part in split_top_level_pub(attr_tokens(attr)) {
                    let s = part.to_string();
                    if s.trim() == "uninit" {
                        uninit = true;
                    } else if let Some(rest) = s.split_once('=') {
                        if rest.0.trim() == "default" {
                            // Re-parse the RHS from tokens after `=`.
                            let toks: Vec<_> = part.into_iter().collect();
                            let pos = toks.iter().position(|t| {
                                matches!(t, proc_macro2::TokenTree::Punct(p) if p.as_char() == '=')
                            });
                            if let Some(pos) = pos {
                                let rhs: proc_macro2::TokenStream =
                                    toks[pos + 1..].iter().cloned().collect();
                                default = Some(syn::parse2::<Expr>(rhs).map_err(|e| {
                                    EmitError(format!("field {name}: bad state default: {e}"))
                                })?);
                            }
                        }
                    }
                }
            }
            "pending" => {
                class = FieldClass::Pending;
                vis = parse_vis(&attr_tokens(attr));
            }
            "next" => class = FieldClass::Next,
            "caller" => class = FieldClass::Caller,
            "probe" => {
                class = FieldClass::Probe;
                let mut layer: Option<String> = None;
                let mut expr: Option<Expr> = None;
                let mut rw = false;
                let mut target: Option<Expr> = None;
                for part in split_top_level_pub(attr_tokens(attr)) {
                    let part_text = part.to_string();
                    let toks: Vec<_> = part.into_iter().collect();
                    let pos = toks.iter().position(|t| {
                        matches!(t, proc_macro2::TokenTree::Punct(p) if p.as_char() == '=')
                    });
                    let Some(pos) = pos else {
                        if part_text.trim() == "rw" {
                            rw = true;
                            continue;
                        }
                        return Err(EmitError(format!(
                            "field {name}: unknown #[probe] argument `{}` (expected layer/expr or rw/target)",
                            part_text.trim()
                        )));
                    };
                    let key: proc_macro2::TokenStream =
                        toks[..pos].iter().cloned().collect();
                    let rhs: proc_macro2::TokenStream =
                        toks[pos + 1..].iter().cloned().collect();
                    match key.to_string().trim() {
                        "layer" => {
                            let e: Expr = syn::parse2(rhs).map_err(|e| {
                                EmitError(format!("field {name}: bad probe layer: {e}"))
                            })?;
                            match &e {
                                Expr::Lit(l) => match &l.lit {
                                    syn::Lit::Str(v) => layer = Some(v.value()),
                                    _ => {
                                        return Err(EmitError(format!(
                                            "field {name}: probe layer must be a string literal"
                                        )))
                                    }
                                },
                                _ => {
                                    return Err(EmitError(format!(
                                        "field {name}: probe layer must be a string literal"
                                    )))
                                }
                            }
                        }
                        "expr" => {
                            expr = Some(syn::parse2::<Expr>(rhs).map_err(|e| {
                                EmitError(format!("field {name}: bad probe expr: {e}"))
                            })?);
                        }
                        "target" => {
                            target = Some(syn::parse2::<Expr>(rhs).map_err(|e| {
                                EmitError(format!("field {name}: bad probe target: {e}"))
                            })?);
                        }
                        other => {
                            return Err(EmitError(format!(
                                "field {name}: unknown #[probe] argument `{other}` (expected layer/expr or rw/target)"
                            )))
                        }
                    }
                }
                let layer = layer.ok_or_else(|| {
                    EmitError(format!("field {name}: #[probe] requires layer = \"...\""))
                })?;
                if rw && expr.is_some() {
                    return Err(EmitError(format!(
                        "field {name}: #[probe(rw, ...)] takes target = self.<field>, not expr (computed probe is not invertible; probe force/release Q7)"
                    )));
                }
                if target.is_some() && !rw {
                    return Err(EmitError(format!(
                        "field {name}: #[probe] target requires the rw flag (probe force/release Q7)"
                    )));
                }
                if rw && target.is_none() {
                    return Err(EmitError(format!(
                        "field {name}: #[probe(rw, ...)] requires target = self.<field> (probe force/release Q7)"
                    )));
                }
                if !rw && expr.is_none() {
                    return Err(EmitError(format!(
                        "field {name}: #[probe] requires expr = ..."
                    )));
                }
                probe = Some(ProbeDef { layer, expr, rw, target });
            }
            _ => {}
        }
    }
    Ok(FieldDef {
        name,
        ty: f.ty.clone(),
        class,
        vis,
        default,
        uninit,
        probe,
    })
}

fn method_def(m: &syn::ImplItemFn) -> Result<MethodDef, EmitError> {
    let mut kind = MethodKind::Plain;
    for attr in &m.attrs {
        match attr_name(attr).as_str() {
            "callee" => {
                let mut guard = None;
                let mut vis = None;
                let mut family = false;
                for part in split_top_level_pub(attr_tokens(attr)) {
                    let s = part.to_string();
                    let t = s.trim();
                    if t == "family" {
                        family = true;
                    } else if t.starts_with("vis") {
                        vis = parse_vis(&part);
                    } else if t.starts_with("rdy") {
                        let toks: Vec<_> = part.into_iter().collect();
                        let pos = toks.iter().position(
                            |x| matches!(x, proc_macro2::TokenTree::Punct(p) if p.as_char() == '='),
                        );
                        if let Some(pos) = pos {
                            let rhs: proc_macro2::TokenStream =
                                toks[pos + 1..].iter().cloned().collect();
                            guard = Some(syn::parse2::<Expr>(rhs).map_err(|e| {
                                EmitError(format!("method {}: bad rdy guard: {e}", m.sig.ident))
                            })?);
                        }
                    }
                }
                kind = MethodKind::Callee { guard, vis, family };
            }
            "once" => kind = MethodKind::Once,
            "commit" => kind = MethodKind::Commit,
            _ => {}
        }
    }
    Ok(MethodDef {
        name: m.sig.ident.to_string(),
        kind,
        sig: m.sig.clone(),
        block: m.block.clone(),
    })
}

fn type_name(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

impl World {
    pub fn parse(sources: &[SourceFile]) -> Result<World, EmitError> {
        let mut world = World::default();
        for src in sources {
            let file = syn::parse_file(&src.text)
                .map_err(|e| EmitError(format!("{}: parse error: {e}", src.name)))?;
            // Restricted macro_rules expansion (ident params /
            // ident args only; see macro_def): expanded items
            // replace the invocation in place.
            let mut defs: BTreeMap<String, (Vec<String>, proc_macro2::TokenStream)> =
                BTreeMap::new();
            for item in &file.items {
                if let Item::Macro(m) = item {
                    if let Some((name, params, body)) = macro_def(m) {
                        defs.entry(name).or_insert((params, body));
                    }
                }
            }
            let mut items: Vec<Item> = Vec::new();
            for item in &file.items {
                match item {
                    Item::Macro(m) => {
                        if let Some(expanded) = expand_macro_invocation(m, &defs)? {
                            items.extend(expanded);
                        } else {
                            items.push(item.clone());
                        }
                    }
                    _ => items.push(item.clone()),
                }
            }
            world.collect_items(&items, "")?;
        }
        Ok(world)
    }

    fn collect_items(&mut self, items: &[Item], prefix: &str) -> Result<(), EmitError> {
        for item in items {
            match item {
                Item::Struct(s) => {
                    let name = s.ident.to_string();
                    let mut component = None;
                    for attr in &s.attrs {
                        if attr_name(attr) == "cl_component" {
                            let toks = attr_tokens(attr).to_string();
                            component = Some(if toks.contains("blackbox") {
                                SynthClass::Blackbox
                            } else if toks.contains("synth") {
                                SynthClass::Synth
                            } else {
                                SynthClass::None
                            });
                        }
                    }
                    let fields = match &s.fields {
                        Fields::Named(n) => n
                            .named
                            .iter()
                            .enumerate()
                            .map(|(i, f)| field_def(f, i))
                            .collect::<Result<Vec<_>, _>>()?,
                        Fields::Unnamed(u) => u
                            .unnamed
                            .iter()
                            .enumerate()
                            .map(|(i, f)| field_def(f, i))
                            .collect::<Result<Vec<_>, _>>()?,
                        Fields::Unit => Vec::new(),
                    };
                    // First definition wins; duplicate simple names
                    // across files (e.g. lib + pipeline both defining
                    // helpers) keep the first, matching the corpus.
                    self.structs.entry(name.clone()).or_insert(StructDef {
                        name,
                        generics: s.generics.clone(),
                        fields,
                        component,
                    });
                }
                Item::Trait(t) if has_attr(&t.attrs, "cl_interface") => {
                    let mut methods = Vec::new();
                    for it in &t.items {
                        if let syn::TraitItem::Fn(m) = it {
                            let args: Vec<Type> = m
                                .sig
                                .inputs
                                .iter()
                                .filter_map(|a| match a {
                                    syn::FnArg::Typed(pt) => Some((*pt.ty).clone()),
                                    _ => None,
                                })
                                .collect();
                            let ret: Type = match &m.sig.output {
                                syn::ReturnType::Default => syn::parse_quote!(()),
                                syn::ReturnType::Type(_, ty) => (**ty).clone(),
                            };
                            methods.push((m.sig.ident.to_string(), args, ret));
                        }
                    }
                    self.interfaces
                        .entry(t.ident.to_string())
                        .or_insert(InterfaceDef {
                            generics: t.generics.clone(),
                            methods,
                        });
                }
                Item::Enum(e) => {
                    let name = e.ident.to_string();
                    let variants = e
                        .variants
                        .iter()
                        .map(|v| {
                            let payload = match &v.fields {
                                Fields::Named(n) => n
                                    .named
                                    .iter()
                                    .map(|f| {
                                        (f.ident.as_ref().map(|i| i.to_string()), f.ty.clone())
                                    })
                                    .collect(),
                                Fields::Unnamed(u) => {
                                    u.unnamed.iter().map(|f| (None, f.ty.clone())).collect()
                                }
                                Fields::Unit => Vec::new(),
                            };
                            (v.ident.to_string(), payload)
                        })
                        .collect();
                    self.enums.entry(name.clone()).or_insert(EnumDef {
                        generics: e.generics.clone(),
                        variants,
                    });
                }
                Item::Impl(im) => {
                    if let Some(self_name) = type_name(&im.self_ty) {
                        let mut methods = Vec::new();
                        for it in &im.items {
                            match it {
                                ImplItem::Fn(m) => methods.push(method_def(m)?),
                                ImplItem::Const(c) => {
                                    self.consts
                                        .entry(format!(
                                            "{self_name}::{}",
                                            c.ident
                                        ))
                                        .or_insert_with(|| {
                                            (c.ty.clone(), c.expr.clone())
                                        });
                                }
                                _ => {}
                            }
                        }
                        let _ = has_attr(&im.attrs, "cl_impl");
                        self.impls.push(ImplDef { self_name, methods });
                    }
                }
                Item::Fn(f) => {
                    let name = f.sig.ident.to_string();
                    let qual = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}::{name}")
                    };
                    self.fns.push(FnDef {
                        qual,
                        sig: f.sig.clone(),
                        block: (*f.block).clone(),
                    });
                }
                Item::Const(c) => {
                    self.consts
                        .entry(c.ident.to_string())
                        .or_insert_with(|| ((*c.ty).clone(), (*c.expr).clone()));
                }
                Item::Type(t) => {
                    self.aliases
                        .entry(t.ident.to_string())
                        .or_insert_with(|| (*t.ty).clone());
                }
                Item::Macro(_) => {
                    // Expanded in World::parse (restricted form)
                    // or unexpanded: defines nothing here.
                }
                Item::Mod(m) => {
                    if let Some((_, inner)) = &m.content {
                        let p = if prefix.is_empty() {
                            m.ident.to_string()
                        } else {
                            format!("{prefix}::{}", m.ident)
                        };
                        self.collect_items(inner, &p)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

}

/// Restricted `macro_rules!` support: a single-arm macro
/// whose parameters are all `:ident` fragments, invoked
/// with single-ident arguments (`macro_ram_1rw!(Name,
/// synth)`), is expanded by token substitution and the
/// resulting items collected. Anything richer (expression/
/// type fragments, repetitions) stays unexpanded, so a
/// component defined only by such a macro remains a named
/// not-found rejection rather than a guessed expansion.
fn macro_def(
m: &syn::ItemMacro,
) -> Option<(String, Vec<String>, proc_macro2::TokenStream)> {
    use proc_macro2::TokenTree;
    let mac_name = m
        .mac
        .path
        .segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default();
    if mac_name == "macro_rules" {
        let name = m.ident.as_ref().map(|i| i.to_string())?;
        // Tokens: ( $p:ident, ... ) => { body } ;
        let toks: Vec<TokenTree> = m.mac.tokens.clone().into_iter().collect();
        let mut params = Vec::new();
        let mut body = None;
        let mut i = 0;
        while i < toks.len() {
            match &toks[i] {
                TokenTree::Group(g) if body.is_none() && params.is_empty() => {
                    // Parameter list group.
                    let inner: Vec<TokenTree> =
                        g.stream().into_iter().collect();
                    let mut j = 0;
                    let mut ok = true;
                    while j < inner.len() {
                        match (&inner[j], inner.get(j + 1), inner.get(j + 2)) {
                            (
                                TokenTree::Punct(d),
                                Some(TokenTree::Ident(pname)),
                                Some(TokenTree::Punct(c)),
                            ) if d.as_char() == '$' && c.as_char() == ':' => {
                                match inner.get(j + 3) {
                                    Some(TokenTree::Ident(frag))
                                        if frag == "ident" =>
                                    {
                                        params.push(pname.to_string());
                                        j += 4;
                                        if matches!(
                                            inner.get(j),
                                            Some(TokenTree::Punct(p))
                                                if p.as_char() == ','
                                        ) {
                                            j += 1;
                                        }
                                    }
                                    _ => {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                            _ => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        return None;
                    }
                }
                TokenTree::Group(g) => {
                    body = Some(g.stream());
                }
                _ => {}
            }
            i += 1;
        }
        let body = body?;
        if params.is_empty() {
            return None;
        }
        return Some((name, params, body));
    }
    None
}

fn expand_macro_invocation(
m: &syn::ItemMacro,
defs: &BTreeMap<String, (Vec<String>, proc_macro2::TokenStream)>,
) -> Result<Option<Vec<Item>>, EmitError> {
use proc_macro2::TokenTree;
let mac_name = m
    .mac
    .path
    .segments
    .last()
    .map(|s| s.ident.to_string())
    .unwrap_or_default();
if mac_name == "macro_rules" {
    return Ok(None);
}
    // Invocation of a known restricted macro.
    let Some((params, body)) = defs.get(&mac_name).cloned() else {
        return Ok(None);
    };
    let args: Vec<proc_macro2::TokenStream> =
        split_top_level_pub(m.mac.tokens.clone());
    if args.len() != params.len() {
        return Ok(None);
    }
    // Every argument must be a single ident.
    let mut subst: BTreeMap<String, proc_macro2::Ident> = BTreeMap::new();
    for (param, arg) in params.iter().zip(args.iter()) {
        let toks: Vec<TokenTree> = arg.clone().into_iter().collect();
        match toks.as_slice() {
            [TokenTree::Ident(id)] => {
                subst.insert(param.clone(), id.clone());
            }
            _ => return Ok(None),
        }
    }
    fn expand(
        toks: proc_macro2::TokenStream,
        subst: &BTreeMap<String, proc_macro2::Ident>,
    ) -> proc_macro2::TokenStream {
        use proc_macro2::TokenTree;
        let mut out = proc_macro2::TokenStream::new();
        let mut iter = toks.into_iter().peekable();
        while let Some(tt) = iter.next() {
            match tt {
                TokenTree::Punct(p) if p.as_char() == '$' => {
                    match iter.next() {
                        Some(TokenTree::Ident(id)) => {
                            if let Some(repl) = subst.get(&id.to_string()) {
                                out.extend([TokenTree::Ident(repl.clone())]);
                            } else {
                                out.extend([
                                    TokenTree::Punct(p),
                                    TokenTree::Ident(id),
                                ]);
                            }
                        }
                        other => {
                            out.extend([TokenTree::Punct(p)]);
                            if let Some(o) = other {
                                out.extend([o]);
                            }
                        }
                    }
                }
                TokenTree::Group(g) => {
                    let inner = expand(g.stream(), subst);
                    out.extend([TokenTree::Group(proc_macro2::Group::new(
                        g.delimiter(),
                        inner,
                    ))]);
                }
                other => out.extend([other]),
            }
        }
        out
    }
    let expanded = expand(body, &subst);
    let file = syn::parse_file(&expanded.to_string()).map_err(|e| {
        EmitError(format!("macro {mac_name} expansion parse error: {e}"))
    })?;
    Ok(Some(file.items))
}


impl World {
    /// All methods (callee/once/commit/plain) defined for a type,
    /// in source order across impl blocks.
    pub fn methods_of(&self, type_name: &str) -> Vec<&MethodDef> {
        let mut out = Vec::new();
        for im in &self.impls {
            if im.self_name == type_name {
                out.extend(im.methods.iter());
            }
        }
        out
    }

    /// Resolve a call from inside `caller` (qualified fn name
    /// when inlining a helper): an unqualified call first
    /// resolves in the caller's own module (`compare` inside
    /// `pure::minmax` is `pure::compare`, not a same-named
    /// top-level fn in another supplied source).
    pub fn find_fn_in(&self, qual: &str, caller: &str) -> Option<&FnDef> {
        if !qual.contains("::") {
            let mut module = caller;
            while let Some((parent, _)) = module.rsplit_once("::") {
                module = parent;
                let cand = format!("{module}::{qual}");
                let hits: Vec<&FnDef> =
                    self.fns.iter().filter(|f| f.qual == cand).collect();
                if hits.len() == 1 {
                    return Some(hits[0]);
                }
                if hits.len() > 1 {
                    return None;
                }
            }
        }
        self.find_fn(qual)
    }

    pub fn find_fn(&self, qual: &str) -> Option<&FnDef> {
        // Exact qualified match first, then suffix match
        // (`super::pure::f`, `crate::pure::f` call sites).
        let exact: Vec<&FnDef> =
            self.fns.iter().filter(|f| f.qual == qual).collect();
        if exact.len() == 1 {
            return Some(exact[0]);
        }
        if exact.len() > 1 {
            // Duplicate unqualified definitions across supplied
            // sources (test harness `compare` vs
            // `pure::compare`): prefer a unique qualified
            // suffix hit over guessing among exact duplicates.
            let suffix = format!("::{qual}");
            let hits: Vec<&FnDef> = self
                .fns
                .iter()
                .filter(|f| f.qual != qual && f.qual.ends_with(&suffix))
                .collect();
            if hits.len() == 1 {
                return Some(hits[0]);
            }
            return None;
        }
        let suffix = format!("::{qual}");
        let mut hits = self.fns.iter().filter(|f| f.qual.ends_with(&suffix));
        match (hits.next(), hits.next()) {
            (Some(f), None) => return Some(f),
            _ => {}
        }
        // Cross-module call (`crate::crc_ecc::pure::ecc_encode`):
        // the definition is recorded under its own module path
        // (`pure::ecc_encode`), so try progressively shorter
        // suffixes of the call path, longest first, requiring a
        // unique hit at each length. Ambiguity stays unresolved
        // (named error at the call site), never a guess.
        let segs: Vec<&str> = qual.split("::").collect();
        for start in 1..segs.len() {
            let cand = segs[start..].join("::");
            let mut hits = self.fns.iter().filter(|f| f.qual == cand);
            match (hits.next(), hits.next()) {
                (Some(f), None) => return Some(f),
                (Some(_), Some(_)) => return None,
                _ => {}
            }
        }
        None
    }
}

/// Generic parameter names (type params) and const-generic names
/// of a definition, in declaration order.
pub fn generic_params(g: &Generics) -> (Vec<String>, Vec<String>) {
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

/// Parse a comma-separated list helper for attribute payloads.
pub fn parse_expr_list(tokens: proc_macro2::TokenStream) -> Result<Vec<Expr>, EmitError> {
    let parsed: Punctuated<Expr, Token![,]> = Punctuated::<Expr, Token![,]>::parse_terminated
        .parse2(tokens)
        .map_err(|e| EmitError(format!("bad expr list: {e}")))?;
    Ok(parsed.into_iter().collect())
}
