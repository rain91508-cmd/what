//! ratchet-expand: syntactic pre-expansion of Ratchet proc macros.
//!
//! Usage:
//!   ratchet-expand <in.rs> <out.rs>
//!   ratchet-expand --out-dir <dir> <in.rs> [<in.rs> ...]
//!     (each output keeps the input's basename, written under <dir>)
//!
//! Per input file, a one-line expansion census goes to stderr
//! (`<in.rs>: cl_component=1 ...`); failures are reported as
//! `<in.rs>: ERROR: ...` and make the exit status non-zero. In
//! --out-dir mode every input is attempted, so one bad file does not
//! hide errors in the others.
//!
//! Parses one .rs file with syn, recursively expands the Ratchet
//! attribute/derive/function-like macros by calling the same
//! ratchet-derive entry points the proc-macro shell calls, prunes
//! macro imports/re-exports, and writes plain Rust. Comments are
//! lost (syn); doc comments survive as #[doc] attributes. Run
//! rustfmt on the output for readable formatting.
//!
//! Rules:
//!  - #[cl_component(..)] / #[cl_impl(..)] / #[cl_interface] /
//!    #[cl_pure] (any path prefix, matched on last segment):
//!    remove that one attribute, pass remaining item + attr tokens
//!    to ratchet_derive::expand_*_item, splice the resulting items
//!    in place, recurse into them.
//!  - #[derive(.., ClTrace, ..)]: remove ClTrace from the derive
//!    list (drop the derive attr if it empties), keep the item,
//!    append expand_trace_derive_item(original item) items, recurse.
//!  - #[invariant]/#[assert_prop]/#[assume_prop]/#[cover_prop]
//!    written *above* any cl_* attribute: census-validate via
//!    expand_formal_attr_item (item still carrying later attrs,
//!    mirroring proc-macro order), then strip the attribute.
//!    Written below a cl_* attribute it is left in place, so the
//!    cl_* expander rejects it exactly as rustc would.
//!  - #[requires]/#[ensures] inside #[cl_impl]: left untouched;
//!    expand_impl census-validates and strips them. Elsewhere
//!    (plain impl/trait/free fn): expand_contract_attr_item
//!    census, then strip.
//!  - sva!{..} in expression/statement position (and nested in
//!    other macro invocation tokens): expand_sva, splice as expr.
//!    Expansion references ::ratchet_formal::prop::*.
//!  - use ratchet::{cl_*, ClTrace, invariant, sva, requires, ...}:
//!    prune those names (incl. renames); drop the use if it empties.
//!    Any `use ratchet_macros::...` (incl. pub re-export): drop.
//!  - macro_rules! definitions whose body contains cl_* attrs:
//!    invocations in the same item list are expanded here (simple
//!    fragment matcher: ident/literal/tt/path) and recursed into;
//!    the definition is then dropped if no unexpanded invocation
//!    remains in that list. Clean macro_rules are kept verbatim.
//!  - #[cfg_attr(.., cl_*/ClTrace/formal..)]: hard error (would
//!    need cfg evaluation to expand soundly).

use proc_macro2::{Delimiter, Group, Ident, Punct, Spacing, TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{BTreeMap, HashMap};
use std::process::ExitCode;
use syn::visit_mut::VisitMut;
use syn::parse::Parser;
use syn::{Attribute, Item, Meta, Path, UseTree};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const CL_ATTRS: &[&str] = &["cl_component", "cl_impl", "cl_interface", "cl_pure"];
const FORMAL_ATTRS: &[&str] = &["invariant", "assert_prop", "assume_prop", "cover_prop"];
const CONTRACT_ATTRS: &[&str] = &["requires", "ensures"];
/// Names that only exist as proc macros re-exported from ratchet.
const MACRO_NAMES: &[&str] = &[
    "cl_component",
    "cl_impl",
    "cl_interface",
    "cl_pure",
    "ClTrace",
    "invariant",
    "assert_prop",
    "assume_prop",
    "cover_prop",
    "requires",
    "ensures",
    "sva",
];

#[derive(Default)]
struct Ctx {
    counts: BTreeMap<String, usize>,
    depth: usize,
}

impl Ctx {
    fn bump(&mut self, k: &str) {
        *self.counts.entry(k.to_string()).or_default() += 1;
    }
}

fn attr_name(attr: &Attribute) -> Option<String> {
    attr.path()
        .segments
        .last()
        .map(|s| s.ident.to_string())
}

fn attr_tokens(attr: &Attribute) -> Res<TokenStream> {
    match &attr.meta {
        Meta::Path(_) => Ok(TokenStream::new()),
        Meta::List(l) => Ok(l.tokens.clone()),
        Meta::NameValue(_) => Err(format!("attribute #[{}] in name=value form unsupported", attr_name(attr).unwrap_or_default()).into()),
    }
}

fn item_attrs_mut(item: &mut Item) -> Option<&mut Vec<Attribute>> {
    match item {
        Item::Const(i) => Some(&mut i.attrs),
        Item::Enum(i) => Some(&mut i.attrs),
        Item::ExternCrate(i) => Some(&mut i.attrs),
        Item::Fn(i) => Some(&mut i.attrs),
        Item::ForeignMod(i) => Some(&mut i.attrs),
        Item::Impl(i) => Some(&mut i.attrs),
        Item::Macro(i) => Some(&mut i.attrs),
        Item::Mod(i) => Some(&mut i.attrs),
        Item::Static(i) => Some(&mut i.attrs),
        Item::Struct(i) => Some(&mut i.attrs),
        Item::Trait(i) => Some(&mut i.attrs),
        Item::TraitAlias(i) => Some(&mut i.attrs),
        Item::Type(i) => Some(&mut i.attrs),
        Item::Union(i) => Some(&mut i.attrs),
        Item::Use(i) => Some(&mut i.attrs),
        _ => None,
    }
}

fn parse_items(ts: TokenStream, what: &str) -> Res<Vec<Item>> {
    let file: syn::File = syn::parse2(ts)
        .map_err(|e| format!("expanded {what} does not re-parse as items: {e}"))?;
    if !file.attrs.is_empty() {
        return Err(format!("expanded {what} produced inner attributes").into());
    }
    if !file.shebang.is_none() {
        return Err("shebang in expansion".into());
    }
    Ok(file.items)
}

/// Reject cfg_attr that would inject a ratchet macro conditionally.
fn check_cfg_attr(attrs: &[Attribute]) -> Res<()> {
    for attr in attrs {
        if attr_name(attr).as_deref() == Some("cfg_attr") {
            let toks = attr_tokens(attr)?.to_string();
            for name in MACRO_NAMES {
                // crude token check: name as a whole word
                if toks
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .any(|w| w == *name)
                {
                    return Err(format!(
                        "#[cfg_attr(.., {name}..)] unsupported: needs cfg evaluation"
                    )
                    .into());
                }
            }
        }
    }
    Ok(())
}

// ---------------- use pruning ----------------

fn prune_use_tree(tree: UseTree, under_ratchet: bool, ctx: &mut Ctx) -> Option<UseTree> {
    match tree {
        UseTree::Path(p) => {
            let id = p.ident.to_string();
            let under = under_ratchet || id == "ratchet" || id == "ratchet_macros";
            let inner = prune_use_tree(*p.tree, under, ctx)?;
            Some(UseTree::Path(syn::UsePath {
                ident: p.ident,
                colon2_token: p.colon2_token,
                tree: Box::new(inner),
            }))
        }
        UseTree::Name(n) => {
            if under_ratchet && MACRO_NAMES.contains(&n.ident.to_string().as_str()) {
                ctx.bump("use-pruned");
                None
            } else {
                Some(UseTree::Name(n))
            }
        }
        UseTree::Rename(r) => {
            if under_ratchet && MACRO_NAMES.contains(&r.ident.to_string().as_str()) {
                ctx.bump("use-pruned");
                None
            } else {
                Some(UseTree::Rename(r))
            }
        }
        UseTree::Glob(g) => Some(UseTree::Glob(g)),
        UseTree::Group(g) => {
            let items: Vec<UseTree> = g
                .items
                .into_iter()
                .filter_map(|t| prune_use_tree(t, under_ratchet, ctx))
                .collect();
            if items.is_empty() {
                None
            } else {
                Some(UseTree::Group(syn::UseGroup {
                    brace_token: g.brace_token,
                    items: items.into_iter().collect(),
                }))
            }
        }
    }
}

fn use_root_is(tree: &UseTree, name: &str) -> bool {
    matches!(tree, UseTree::Path(p) if p.ident == name)
        || matches!(tree, UseTree::Name(n) if n.ident == name)
        || matches!(tree, UseTree::Rename(r) if r.ident == name)
}

// ---------------- macro_rules (simple) ----------------

#[derive(Clone)]
struct MacroDef {
    arms: Vec<(Vec<TokenTree>, Vec<TokenTree>)>, // (pattern, body)
    has_ratchet: bool,
}

fn tokens_contain_ratchet(ts: &TokenStream) -> bool {
    ts.clone().into_iter().any(|t| match t {
        TokenTree::Ident(id) => {
            let s = id.to_string();
            CL_ATTRS.contains(&s.as_str())
                || FORMAL_ATTRS.contains(&s.as_str())
                || s == "ClTrace"
                || s == "sva"
        }
        TokenTree::Group(g) => tokens_contain_ratchet(&g.stream()),
        _ => false,
    })
}

fn parse_macro_rules(tokens: TokenStream) -> Res<MacroDef> {
    let toks: Vec<TokenTree> = tokens.into_iter().collect();
    let has_ratchet = tokens_contain_ratchet(&toks.iter().cloned().collect());
    let mut arms = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        // skip separators
        if matches!(&toks[i], TokenTree::Punct(p) if p.as_char() == ';') {
            i += 1;
            continue;
        }
        let pat = match &toks[i] {
            TokenTree::Group(g) => g.stream().into_iter().collect::<Vec<_>>(),
            t => return Err(format!("macro_rules arm: expected pattern group, got {t}").into()),
        };
        i += 1;
        // =>
        if !(matches!(&toks[i], TokenTree::Punct(p) if p.as_char() == '=')
            && matches!(&toks[i + 1], TokenTree::Punct(p) if p.as_char() == '>'))
        {
            return Err("macro_rules arm: expected =>".into());
        }
        i += 2;
        let body = match &toks[i] {
            TokenTree::Group(g) => g.stream().into_iter().collect::<Vec<_>>(),
            t => return Err(format!("macro_rules arm: expected body group, got {t}").into()),
        };
        i += 1;
        arms.push((pat, body));
    }
    Ok(MacroDef { arms, has_ratchet })
}

/// Match invocation tokens against one pattern; captures $name -> tokens.
/// Supports fragments: ident, literal, tt, path. No repetitions.
fn match_pattern(
    pat: &[TokenTree],
    input: &[TokenTree],
) -> Option<HashMap<String, Vec<TokenTree>>> {
    let mut caps: HashMap<String, Vec<TokenTree>> = HashMap::new();
    let mut pi = 0;
    let mut ii = 0;
    while pi < pat.len() {
        match &pat[pi] {
            TokenTree::Punct(p) if p.as_char() == '$' => {
                let name = match pat.get(pi + 1) {
                    Some(TokenTree::Ident(id)) => id.to_string(),
                    _ => return None, // repetition etc: unsupported
                };
                if !matches!(pat.get(pi + 2), Some(TokenTree::Punct(c)) if c.as_char() == ':') {
                    return None;
                }
                let frag = match pat.get(pi + 3) {
                    Some(TokenTree::Ident(id)) => id.to_string(),
                    _ => return None,
                };
                match frag.as_str() {
                    "ident" => match input.get(ii) {
                        Some(t @ TokenTree::Ident(_)) => {
                            caps.insert(name, vec![t.clone()]);
                            ii += 1;
                        }
                        _ => return None,
                    },
                    "literal" => match input.get(ii) {
                        Some(t @ TokenTree::Literal(_)) => {
                            caps.insert(name, vec![t.clone()]);
                            ii += 1;
                        }
                        _ => return None,
                    },
                    "tt" => match input.get(ii) {
                        Some(t) => {
                            caps.insert(name, vec![t.clone()]);
                            ii += 1;
                        }
                        None => return None,
                    },
                    "path" => {
                        // ident (:: ident)*
                        let start = ii;
                        if !matches!(input.get(ii), Some(TokenTree::Ident(_))) {
                            return None;
                        }
                        ii += 1;
                        while matches!(input.get(ii), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                            && matches!(input.get(ii + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':')
                            && matches!(input.get(ii + 2), Some(TokenTree::Ident(_)))
                        {
                            ii += 3;
                        }
                        caps.insert(name, input[start..ii].to_vec());
                    }
                    _ => return None,
                }
                pi += 4;
            }
            TokenTree::Group(g) => match input.get(ii) {
                Some(TokenTree::Group(ig)) if ig.delimiter() == g.delimiter() => {
                    let sub_pat: Vec<_> = g.stream().into_iter().collect();
                    let sub_in: Vec<_> = ig.stream().into_iter().collect();
                    let sub = match_pattern(&sub_pat, &sub_in)?;
                    caps.extend(sub);
                    ii += 1;
                    pi += 1;
                }
                _ => return None,
            },
            TokenTree::Ident(id) => match input.get(ii) {
                Some(TokenTree::Ident(iid)) if iid == id => {
                    ii += 1;
                    pi += 1;
                }
                _ => return None,
            },
            TokenTree::Punct(p) => match input.get(ii) {
                Some(TokenTree::Punct(ip)) if ip.as_char() == p.as_char() => {
                    ii += 1;
                    pi += 1;
                }
                _ => return None,
            },
            TokenTree::Literal(l) => match input.get(ii) {
                Some(TokenTree::Literal(il)) if il.to_string() == l.to_string() => {
                    ii += 1;
                    pi += 1;
                }
                _ => return None,
            },
        }
    }
    if ii == input.len() {
        Some(caps)
    } else {
        None
    }
}

fn substitute(body: &[TokenTree], caps: &HashMap<String, Vec<TokenTree>>) -> Res<TokenStream> {
    let mut out = TokenStream::new();
    let mut i = 0;
    while i < body.len() {
        match &body[i] {
            TokenTree::Punct(p) if p.as_char() == '$' => match body.get(i + 1) {
                Some(TokenTree::Ident(id)) => {
                    let cap = caps
                        .get(&id.to_string())
                        .ok_or_else(|| format!("macro_rules: unbound ${id}"))?;
                    out.extend(cap.iter().cloned());
                    i += 2;
                }
                _ => return Err("macro_rules: repetition $(..) unsupported".into()),
            },
            TokenTree::Group(g) => {
                let inner: Vec<_> = g.stream().into_iter().collect();
                let mut ng = Group::new(g.delimiter(), substitute(&inner, caps)?);
                ng.set_span(g.span());
                out.extend([TokenTree::Group(ng)]);
                i += 1;
            }
            t => {
                out.extend([t.clone()]);
                i += 1;
            }
        }
    }
    Ok(out)
}

// ---------------- item processing ----------------

fn expand_cl_attr(name: &str, attr: TokenStream, item: TokenStream) -> Res<TokenStream> {
    let r = match name {
        "cl_component" => ratchet_derive::expand_component_item(attr, item),
        "cl_impl" => ratchet_derive::expand_impl_item(attr, item),
        "cl_interface" => {
            if !attr.is_empty() {
                return Err("#[cl_interface(..)] takes no arguments".into());
            }
            ratchet_derive::expand_interface_item(item)
        }
        "cl_pure" => {
            if !attr.is_empty() {
                return Err("#[cl_pure(..)] takes no arguments".into());
            }
            ratchet_derive::expand_pure_item(item)
        }
        _ => unreachable!(),
    };
    r.map_err(|e| format!("#[{name}] expansion failed: {e}").into())
}

/// Strip #[requires]/#[ensures] from a method/fn after census.
fn strip_contract_attrs(attrs: &mut Vec<Attribute>, item_ts: TokenStream, ctx: &mut Ctx) -> Res<()> {
    let mut i = 0;
    while i < attrs.len() {
        let name = attr_name(&attrs[i]).unwrap_or_default();
        if CONTRACT_ATTRS.contains(&name.as_str()) {
            let toks = attr_tokens(&attrs[i])?;
            ratchet_derive::expand_contract_attr_item(&name, toks, item_ts.clone())
                .map_err(|e| format!("#[{name}] census failed: {e}"))?;
            attrs.remove(i);
            ctx.bump(&format!("contract:{name}"));
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn process_items(
    items: Vec<Item>,
    macros: &mut HashMap<String, MacroDef>,
    ctx: &mut Ctx,
) -> Res<Vec<Item>> {
    if ctx.depth > 24 {
        return Err("expansion recursion depth exceeded".into());
    }
    ctx.depth += 1;
    let mut out: Vec<Item> = Vec::new();
    let mut expanded_macros: Vec<String> = Vec::new();
    for item in items {
        let produced = process_item(item, macros, ctx, &mut expanded_macros)?;
        out.extend(produced);
    }
    // Drop macro_rules definitions that carried ratchet attrs, were
    // expanded here, and have no unexpanded invocation left in list.
    if !expanded_macros.is_empty() {
        let remaining: Vec<String> = out
            .iter()
            .filter_map(|it| match it {
                Item::Macro(m) if m.ident.is_none() => m
                    .mac
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string()),
                _ => None,
            })
            .collect();
        out.retain(|it| match it {
            Item::Macro(m) if m.ident.is_some() => {
                let name = m.ident.as_ref().unwrap().to_string();
                let drop = expanded_macros.contains(&name)
                    && !remaining.contains(&name)
                    && macros.get(&name).map(|d| d.has_ratchet).unwrap_or(false);
                if drop {
                    ctx.bump("macro_rules-dropped");
                }
                !drop
            }
            _ => true,
        });
    }
    ctx.depth -= 1;
    Ok(out)
}

fn process_item(
    mut item: Item,
    macros: &mut HashMap<String, MacroDef>,
    ctx: &mut Ctx,
    expanded_macros: &mut Vec<String>,
) -> Res<Vec<Item>> {
    // use pruning / re-export removal
    if let Item::Use(u) = &item {
        if use_root_is(&u.tree, "ratchet_macros") {
            ctx.bump("ratchet_macros-reexport-dropped");
            return Ok(vec![]);
        }
        let mut u = match item {
            Item::Use(u) => u,
            _ => unreachable!(),
        };
        match prune_use_tree(u.tree.clone(), false, ctx) {
            None => {
                ctx.bump("use-dropped");
                return Ok(vec![]);
            }
            Some(tree) => {
                u.tree = tree;
                return Ok(vec![Item::Use(u)]);
            }
        }
    }

    // macro_rules definition: register, keep for now.
    if let Item::Macro(m) = &item {
        if let Some(name) = &m.ident {
            if m.mac.path.segments.last().map(|s| s.ident.to_string()).as_deref()
                == Some("macro_rules")
            {
                let def = parse_macro_rules(m.mac.tokens.clone())?;
                macros.insert(name.to_string(), def);
                ctx.bump("macro_rules-def");
                return Ok(vec![item]);
            }
        } else {
            // macro invocation in item position
            let name = m
                .mac
                .path
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default();
            if name == "sva" {
                return Err("sva! in item position: expands to an expression, not items".into());
            }
            if let Some(def) = macros.get(&name).cloned().filter(|d| d.has_ratchet) {
                let input: Vec<TokenTree> = m.mac.tokens.clone().into_iter().collect();
                for (pat, body) in &def.arms {
                    if let Some(caps) = match_pattern(pat, &input) {
                        let ts = substitute(body, &caps)?;
                        ctx.bump(&format!("macro_rules-invoke:{name}"));
                        expanded_macros.push(name.clone());
                        let items = parse_items(ts, &format!("{name}!"))?;
                        return process_items(items, macros, ctx);
                    }
                }
                return Err(format!(
                    "macro_rules {name}! invocation matches no arm (supported fragments: ident/literal/tt/path, no repetitions)"
                )
                .into());
            }
            // Unknown macro invocation: keep verbatim (declarative or
            // std macro); sva! inside its tokens is rewritten later.
            ctx.bump("macro-invoke-kept");
            return Ok(vec![item]);
        }
    }

    let attrs_snapshot: Vec<Attribute> = item_attrs_mut(&mut item)
        .map(|a| a.clone())
        .unwrap_or_default();
    check_cfg_attr(&attrs_snapshot)?;

    // Formal attrs above the first cl_* attr: census + strip, in
    // written order, item still carrying all later attributes.
    loop {
        let attrs = match item_attrs_mut(&mut item) {
            Some(a) => a.clone(),
            None => break,
        };
        let first_cl = attrs
            .iter()
            .position(|a| CL_ATTRS.contains(&attr_name(a).unwrap_or_default().as_str()))
            .unwrap_or(attrs.len());
        let formal_pos = attrs[..first_cl]
            .iter()
            .position(|a| FORMAL_ATTRS.contains(&attr_name(a).unwrap_or_default().as_str()));
        let Some(pos) = formal_pos else { break };
        let name = attr_name(&attrs[pos]).unwrap();
        let toks = attr_tokens(&attrs[pos])?;
        ratchet_derive::expand_formal_attr_item(&name, toks, item.to_token_stream())
            .map_err(|e| format!("#[{name}] census failed: {e}"))?;
        item_attrs_mut(&mut item).unwrap().remove(pos);
        ctx.bump(&format!("formal:{name}"));
    }

    // cl_* attribute: expand first one, recurse into output.
    let attrs = item_attrs_mut(&mut item).map(|a| a.clone()).unwrap_or_default();
    if let Some(pos) = attrs
        .iter()
        .position(|a| CL_ATTRS.contains(&attr_name(a).unwrap_or_default().as_str()))
    {
        let name = attr_name(&attrs[pos]).unwrap();
        let toks = attr_tokens(&attrs[pos])?;
        item_attrs_mut(&mut item).unwrap().remove(pos);
        let ts = expand_cl_attr(&name, toks, item.to_token_stream())?;
        ctx.bump(&name);
        let items = parse_items(ts, &name)?;
        return process_items(items, macros, ctx);
    }

    // derive(ClTrace)
    let attrs = item_attrs_mut(&mut item).map(|a| a.clone()).unwrap_or_default();
    for (pos, attr) in attrs.iter().enumerate() {
        if attr_name(attr).as_deref() != Some("derive") {
            continue;
        }
        let toks = attr_tokens(attr)?;
        let paths: syn::punctuated::Punctuated<Path, syn::Token![,]> =
            syn::punctuated::Punctuated::parse_terminated
                .parse2(toks)
                .map_err(|e| format!("derive list parse: {e}"))?;
        if !paths
            .iter()
            .any(|p| p.segments.last().map(|s| s.ident.to_string()).as_deref() == Some("ClTrace"))
        {
            continue;
        }
        let original = item.to_token_stream();
        let kept: Vec<&Path> = paths
            .iter()
            .filter(|p| {
                p.segments.last().map(|s| s.ident.to_string()).as_deref() != Some("ClTrace")
            })
            .collect();
        {
            let item_attrs = item_attrs_mut(&mut item).unwrap();
            if kept.is_empty() {
                item_attrs.remove(pos);
            } else {
                let kept_ts: TokenStream = kept
                    .iter()
                    .map(|p| p.to_token_stream())
                    .collect::<Vec<_>>()
                    .join_comma();
                item_attrs[pos] = syn::parse_quote!(#[derive(#kept_ts)]);
            }
        }
        let ts = ratchet_derive::expand_trace_derive_item(original)
            .map_err(|e| format!("derive(ClTrace) expansion failed: {e}"))?;
        ctx.bump("derive:ClTrace");
        let mut result = process_items(vec![item], macros, ctx)?;
        let extra = parse_items(ts, "ClTrace")?;
        result.extend(process_items(extra, macros, ctx)?);
        return Ok(result);
    }

    // Plain items: recurse into nested item lists; strip contract
    // attrs on plain impl/trait/free-fn methods.
    match &mut item {
        Item::Mod(m) => {
            if let Some((brace, inner)) = m.content.take() {
                let mut inner_macros = macros.clone();
                let processed = process_items(inner, &mut inner_macros, ctx)?;
                m.content = Some((brace, processed));
            }
            Ok(vec![item])
        }
        Item::Impl(imp) => {
            for it in &mut imp.items {
                if let syn::ImplItem::Fn(f) = it {
                    check_cfg_attr(&f.attrs)?;
                    let ts = f.to_token_stream();
                    strip_contract_attrs(&mut f.attrs, ts, ctx)?;
                }
            }
            Ok(vec![item])
        }
        Item::Trait(tr) => {
            for it in &mut tr.items {
                if let syn::TraitItem::Fn(f) = it {
                    check_cfg_attr(&f.attrs)?;
                    let ts = f.to_token_stream();
                    strip_contract_attrs(&mut f.attrs, ts, ctx)?;
                }
            }
            Ok(vec![item])
        }
        Item::Fn(f) => {
            let ts = f.to_token_stream();
            strip_contract_attrs(&mut f.attrs, ts, ctx)?;
            Ok(vec![item])
        }
        _ => Ok(vec![item]),
    }
}

trait JoinComma {
    fn join_comma(&self) -> TokenStream;
}
impl JoinComma for Vec<TokenStream> {
    fn join_comma(&self) -> TokenStream {
        let mut out = TokenStream::new();
        for (i, t) in self.iter().enumerate() {
            if i > 0 {
                out.extend([TokenTree::Punct(Punct::new(',', Spacing::Alone))]);
            }
            out.extend(t.clone());
        }
        out
    }
}

// ---------------- sva! in expressions ----------------

fn path_last_is(path: &Path, name: &str) -> bool {
    path.segments.last().map(|s| s.ident.to_string()).as_deref() == Some(name)
}

/// Rewrite `sva!{..}` / `sva!(..)` / `sva![..]` occurrences inside a
/// token stream (e.g. nested in another macro invocation).
fn rewrite_sva_tokens(ts: TokenStream, ctx: &mut Ctx) -> Res<TokenStream> {
    let toks: Vec<TokenTree> = ts.into_iter().collect();
    let mut out = TokenStream::new();
    let mut i = 0;
    while i < toks.len() {
        let is_sva = matches!(&toks[i], TokenTree::Ident(id) if id == "sva")
            && matches!(toks.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!')
            && matches!(toks.get(i + 2), Some(TokenTree::Group(_)));
        if is_sva {
            let group = match &toks[i + 2] {
                TokenTree::Group(g) => g.clone(),
                _ => unreachable!(),
            };
            let expanded = ratchet_derive::expand_sva(group.stream())
                .map_err(|e| format!("sva! expansion failed: {e}"))?;
            ctx.bump("sva");
            out.extend([TokenTree::Group(Group::new(Delimiter::Parenthesis, expanded))]);
            i += 3;
        } else if let TokenTree::Group(g) = &toks[i] {
            let inner = rewrite_sva_tokens(g.stream(), ctx)?;
            let mut ng = Group::new(g.delimiter(), inner);
            ng.set_span(g.span());
            out.extend([TokenTree::Group(ng)]);
            i += 1;
        } else {
            out.extend([toks[i].clone()]);
            i += 1;
        }
    }
    Ok(out)
}

struct SvaVisitor<'a> {
    ctx: &'a mut Ctx,
    err: Option<String>,
}

impl VisitMut for SvaVisitor<'_> {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        if self.err.is_some() {
            return;
        }
        if let syn::Expr::Macro(m) = expr {
            if path_last_is(&m.mac.path, "sva") {
                match ratchet_derive::expand_sva(m.mac.tokens.clone()) {
                    Ok(ts) => match syn::parse2::<syn::Expr>(ts) {
                        Ok(e) => {
                            self.ctx.bump("sva");
                            *expr = e;
                            return;
                        }
                        Err(e) => self.err = Some(format!("sva! expansion re-parse: {e}")),
                    },
                    Err(e) => self.err = Some(format!("sva! expansion failed: {e}")),
                }
                return;
            }
            // other macro: rewrite sva! nested in its tokens
            match rewrite_sva_tokens(m.mac.tokens.clone(), self.ctx) {
                Ok(ts) => m.mac.tokens = ts,
                Err(e) => self.err = Some(e.to_string()),
            }
            return; // do not descend into macro tokens as exprs
        }
        syn::visit_mut::visit_expr_mut(self, expr);
    }

    fn visit_stmt_mut(&mut self, stmt: &mut syn::Stmt) {
        if self.err.is_some() {
            return;
        }
        if let syn::Stmt::Macro(m) = stmt {
            if path_last_is(&m.mac.path, "sva") {
                match ratchet_derive::expand_sva(m.mac.tokens.clone()) {
                    Ok(ts) => match syn::parse2::<syn::Expr>(ts) {
                        Ok(e) => {
                            self.ctx.bump("sva");
                            *stmt = syn::Stmt::Expr(e, m.semi_token);
                            return;
                        }
                        Err(e) => self.err = Some(format!("sva! expansion re-parse: {e}")),
                    },
                    Err(e) => self.err = Some(format!("sva! expansion failed: {e}")),
                }
                return;
            }
            match rewrite_sva_tokens(m.mac.tokens.clone(), self.ctx) {
                Ok(ts) => m.mac.tokens = ts,
                Err(e) => self.err = Some(e.to_string()),
            }
            return;
        }
        syn::visit_mut::visit_stmt_mut(self, stmt);
    }

    fn visit_item_macro_mut(&mut self, m: &mut syn::ItemMacro) {
        // macro_rules definitions: leave body alone (invocations of
        // ratchet-carrying macros were expanded at item level).
        if m.ident.is_some() {
            return;
        }
        if self.err.is_some() {
            return;
        }
        match rewrite_sva_tokens(m.mac.tokens.clone(), self.ctx) {
            Ok(ts) => m.mac.tokens = ts,
            Err(e) => self.err = Some(e.to_string()),
        }
    }
}

const USAGE: &str = "\
usage: ratchet-expand <in.rs> <out.rs>
       ratchet-expand --out-dir <dir> <in.rs> [<in.rs> ...]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // (input, output) pairs, in argument order.
    let jobs: Vec<(String, String)> = if args.first().map(String::as_str) == Some("--out-dir") {
        if args.len() < 3 {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
        let dir = &args[1];
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut jobs = Vec::new();
        for input in &args[2..] {
            let base = match std::path::Path::new(input).file_name() {
                Some(b) => b.to_string_lossy().into_owned(),
                None => {
                    eprintln!("{input}: ERROR: no file name to preserve under --out-dir");
                    return ExitCode::FAILURE;
                }
            };
            if let Some(prev) = seen.insert(base.clone(), input.clone()) {
                eprintln!(
                    "{input}: ERROR: basename {base} also produced by {prev}; \
                     refusing to overwrite it under --out-dir {dir}"
                );
                return ExitCode::FAILURE;
            }
            let output = std::path::Path::new(dir).join(&base);
            jobs.push((input.clone(), output.to_string_lossy().into_owned()));
        }
        jobs
    } else if args.len() == 2 && !args[0].starts_with('-') {
        vec![(args[0].clone(), args[1].clone())]
    } else if args.len() == 1 && (args[0] == "-h" || args[0] == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    } else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    let mut failed = false;
    for (input, output) in &jobs {
        match run(input, output) {
            Ok(counts) => {
                let summary: Vec<String> =
                    counts.iter().map(|(k, v)| format!("{k}={v}")).collect();
                eprintln!("{input}: {}", summary.join(" "));
            }
            Err(e) => {
                eprintln!("{input}: ERROR: {e}");
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn run(input: &str, output: &str) -> Res<BTreeMap<String, usize>> {
    let src = std::fs::read_to_string(input)
        .map_err(|e| format!("cannot read input: {e}"))?;
    let mut file: syn::File =
        syn::parse_file(&src).map_err(|e| format!("parse failed: {e}"))?;
    check_cfg_attr(&file.attrs)?;
    let mut ctx = Ctx::default();
    let mut macros: HashMap<String, MacroDef> = HashMap::new();
    file.items = process_items(file.items, &mut macros, &mut ctx)?;
    let mut visitor = SvaVisitor {
        ctx: &mut ctx,
        err: None,
    };
    visitor.visit_file_mut(&mut file);
    if let Some(e) = visitor.err {
        return Err(e.into());
    }
    // Ident import is used via type inference in places; keep linter quiet.
    let _ = Ident::new("x", proc_macro2::Span::call_site());
    if let Some(parent) = std::path::Path::new(output).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create output directory {}: {e}", parent.display()))?;
        }
    }
    std::fs::write(output, file.to_token_stream().to_string())
        .map_err(|e| format!("cannot write output {output}: {e}"))?;
    Ok(ctx.counts)
}
