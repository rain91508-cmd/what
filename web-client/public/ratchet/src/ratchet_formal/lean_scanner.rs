//! Tier 3 scanner re-derivation generator: actual Rust
//! scanner derivation (`Encoded::scanner`) -> Lean corpus
//! modules carrying census + abstract method/helper ASTs +
//! binds/actions/witnesses and the actual scanner outputs,
//! with a `decide` theorem that the Lean mirror
//! (`RatchetFormalLean/Scanner.lean::deriveAll`) recomputes
//! summaries, slot vis, DAG edges, and order exactly, plus
//! raw field declarations and raw syn bodies with a
//! `checkRaw` theorem recomputing the census classification,
//! abstract ASTs, rendering predicates, method metadata,
//! helper closure selection, field payload / signature type
//! resolution, hierarchy bind resolution, subcomponent
//! token renaming, body-local / helper type-resolution
//! sites, and each site local-type snapshot (replayed from
//! its dependency-closed binding provenance table) from
//! the raw shapes.
//! Byte-compared against regeneration in the suite
//! (`tests/tier3_scanner.rs`); refused entries are named in
//! the registry, never omitted silently.

use crate::corpus::{encode_corpus_entry, STDLIB_CORPUS};
use crate::encode::{
    BodyInfer, BodyTySite, CensusField, HelperArg, HelperTySite,
    RawAttr, RawConstructStmt, RawEnumDef, RawExpr, RawFieldDecl,
    RawGenericArg, RawHierarchy, RawInterfaceDef, RawMethodBody,
    RawHelperSig, RawRename, RawStructDef, RawToken, RawType,
    ScanAction, ValueTyDeriv, RawPat, LocalOrigin, LocalEvent,
    ScanExprAst, ScanHelper, ScanMethod, ScanStmtAst, ScanSummary,
    ScannerDerivation, TyRes,
};
use std::fmt::Write as _;

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn q(s: &str) -> String {
    format!("\"{}\"", esc(s))
}

fn opt_nat(v: Option<usize>) -> String {
    match v {
        Some(n) => format!("(some {n})"),
        None => "none".into(),
    }
}

fn opt_str(v: &Option<String>) -> String {
    match v {
        Some(s) => format!("(some {})", q(s)),
        None => "none".into(),
    }
}

fn opt_vis(v: &Option<String>) -> String {
    match v.as_deref() {
        Some("bypass") => "(some .bypass)".into(),
        Some("pipe") => "(some .pipe)".into(),
        Some(other) => panic!("vis {other}"),
        None => "none".into(),
    }
}

fn list(items: Vec<String>) -> String {
    format!("[{}]", items.join(", "))
}

fn cons_list(items: Vec<String>) -> String {
    let mut out = ".nil".to_string();
    for item in items.into_iter().rev() {
        out = format!("(.cons {item} {out})");
    }
    out
}

fn opt_expr(v: &Option<Box<ScanExprAst>>) -> String {
    match v {
        Some(e) => format!("(.someE {})", expr(e)),
        None => ".noneE".into(),
    }
}

fn expr(e: &ScanExprAst) -> String {
    use ScanExprAst as A;
    match e {
        A::MethodCall {
            method,
            receiver,
            args,
        } => format!(
            "(.methodCall {} {} {})",
            q(method),
            expr(receiver),
            cons_list(args.iter().map(expr).collect())
        ),
        A::Call { fname, args } => format!(
            "(.call {} {})",
            opt_str(fname),
            cons_list(args.iter().map(expr).collect())
        ),
        A::Field { base, member } => {
            format!("(.field {} {})", expr(base), q(member))
        }
        A::Index { base, index } => {
            format!("(.index {} {})", expr(base), expr(index))
        }
        A::Assign { left, right } => {
            format!("(.assign {} {})", expr(left), expr(right))
        }
        A::Binary {
            compound_assign,
            left,
            right,
        } => format!(
            "(.binary {compound_assign} {} {})",
            expr(left),
            expr(right)
        ),
        A::If {
            cond,
            then_block,
            else_branch,
        } => format!(
            "(.ifE {} {} {})",
            expr(cond),
            block(then_block),
            opt_expr(else_branch)
        ),
        A::Match { scrut, arms } => format!(
            "(.matchE {} {})",
            expr(scrut),
            cons_list(
                arms.iter()
                    .map(|(pat, guard, body)| format!(
                        "(.arm {} {} {})",
                        q(pat),
                        opt_expr(guard),
                        expr(body)
                    ))
                    .collect()
            )
        ),
        A::While { cond, body } => {
            format!("(.whileE {} {})", expr(cond), block(body))
        }
        A::ForLoop { expr: e, body } => {
            format!("(.forLoop {} {})", expr(e), block(body))
        }
        A::Loop(body) => format!("(.loopE {})", block(body)),
        A::Block(body) => format!("(.block {})", block(body)),
        A::Paren(e) => format!("(.paren {})", expr(e)),
        A::Group(e) => format!("(.group {})", expr(e)),
        A::Unary { deref, expr: e } => {
            format!("(.unary {deref} {})", expr(e))
        }
        A::Cast(e) => format!("(.cast {})", expr(e)),
        A::Reference(e) => format!("(.reference {})", expr(e)),
        A::Return(e) => format!("(.returnE {})", opt_expr(e)),
        A::Tuple(elems) => format!(
            "(.tuple {})",
            cons_list(elems.iter().map(expr).collect())
        ),
        A::Array(elems) => format!(
            "(.array {})",
            cons_list(elems.iter().map(expr).collect())
        ),
        A::Repeat { expr: e, len } => {
            format!("(.repeat {} {})", expr(e), expr(len))
        }
        A::Struct { fields, rest } => format!(
            "(.structE {} {})",
            cons_list(fields.iter().map(expr).collect()),
            opt_expr(rest)
        ),
        A::Range { start, end } => format!(
            "(.range {} {})",
            opt_expr(start),
            opt_expr(end)
        ),
        A::Let(e) => format!("(.letE {})", expr(e)),
        A::Macro { name, args } => format!(
            "(.macroE {} {})",
            q(name),
            cons_list(args.iter().map(expr).collect())
        ),
        A::Path { name, single } => {
            format!("(.path {} {single})", q(name))
        }
        A::LitInt(n) => format!("(.litInt {n})"),
        A::Other => ".other".into(),
    }
}

fn stmt(s: &ScanStmtAst) -> String {
    match s {
        ScanStmtAst::Local { init, diverge } => format!(
            "(.stmtLocal {} {})",
            opt_expr(init),
            opt_expr(diverge)
        ),
        ScanStmtAst::Expr(e) => format!("(.stmtExpr {})", expr(e)),
        ScanStmtAst::Macro { name, args } => format!(
            "(.stmtMacro {} {})",
            q(name),
            cons_list(args.iter().map(expr).collect())
        ),
        ScanStmtAst::Other => ".stmtOther".into(),
    }
}

fn block(b: &[ScanStmtAst]) -> String {
    cons_list(b.iter().map(stmt).collect())
}

fn field(f: &CensusField) -> String {
    format!(
        "⟨{}, .{}, {}, {}, {}⟩",
        q(&f.name),
        f.kind,
        opt_vis(&f.vis),
        opt_nat(f.family),
        opt_nat(f.cap)
    )
}

fn method(m: &ScanMethod) -> String {
    format!(
        "⟨{}, .{}, {}, {}, {}, {}, {}, {}⟩",
        q(&m.name),
        m.kind,
        opt_vis(&m.vis),
        m.family,
        opt_str(&m.family_param),
        m.usable,
        match &m.guard {
            Some(g) => format!("(.someE {})", expr(g)),
            None => ".noneE".into(),
        },
        block(&m.block)
    )
}

fn helper(h: &ScanHelper) -> String {
    format!(
        "⟨{}, {}, {}⟩",
        q(&h.name),
        list(h.args.iter().map(|a| q(a)).collect()),
        block(&h.block)
    )
}

fn elem(s: &str) -> String {
    match s {
        "whole" => ".whole".into(),
        "family" => ".family".into(),
        "dynamic" => ".dynamic".into(),
        _ => {
            let n = s.strip_prefix("index:").expect("elem form");
            format!("(.index {n})")
        }
    }
}

fn op(s: &str) -> &'static str {
    match s {
        "set" => ".set",
        "consume" => ".consume",
        "payload-write" => ".payloadWrite",
        "valid-test" => ".validTest",
        "peek" => ".peek",
        "consumed-test" => ".consumedTest",
        "len-test" => ".controlTest",
        "next-write" => ".nextWrite",
        "next-read" => ".nextRead",
        "next-take" => ".nextTake",
        other => panic!("op {other}"),
    }
}

fn summary(s: &ScanSummary) -> String {
    format!(
        "⟨{}, {}, {}⟩",
        list(
            s.touches
                .iter()
                .map(|t| format!(
                    "⟨{}, {}, {}⟩",
                    q(&t.field),
                    elem(&t.elem),
                    op(&t.op)
                ))
                .collect()
        ),
        list(s.state_reads.iter().map(|r| q(r)).collect()),
        list(s.state_writes.iter().map(|r| q(r)).collect())
    )
}

fn action(a: &ScanAction) -> String {
    format!(
        "⟨{}, {}, .{}, {}, {}⟩",
        q(&a.method),
        q(&a.display),
        a.kind,
        opt_nat(a.family_idx),
        a.site
    )
}

fn pairs_str(pairs: &[(String, String)]) -> String {
    list(
        pairs
            .iter()
            .map(|(a, b)| format!("({}, {})", q(a), q(b)))
            .collect(),
    )
}


fn raw_cons(items: Vec<String>) -> String {
    let mut out = ".nil".to_string();
    for item in items.into_iter().rev() {
        out = format!("(.cons {item} {out})");
    }
    out
}

fn raw_opt(v: &Option<Box<RawExpr>>) -> String {
    match v {
        Some(e) => format!("(.someR {})", raw_expr(e)),
        None => ".noneR".into(),
    }
}

fn raw_segs(segs: &[String]) -> String {
    raw_cons(segs.iter().map(|seg| format!("(.seg {})", q(seg))).collect())
}

fn raw_block(b: &[RawExpr]) -> String {
    raw_cons(b.iter().map(raw_expr).collect())
}

fn raw_expr(e: &RawExpr) -> String {
    use RawExpr as R;
    match e {
        R::MethodCall { method, receiver, args } => format!(
            "(.methodCall {} {} {})",
            q(method),
            raw_expr(receiver),
            raw_cons(args.iter().map(raw_expr).collect())
        ),
        R::Call { func, args } => format!(
            "(.call {} {})",
            raw_expr(func),
            raw_cons(args.iter().map(raw_expr).collect())
        ),
        R::Field { base, member, named } => {
            format!("(.field {} {} {named})", raw_expr(base), q(member))
        }
        R::Index { base, index } => {
            format!("(.index {} {})", raw_expr(base), raw_expr(index))
        }
        R::Assign { left, right } => {
            format!("(.assign {} {})", raw_expr(left), raw_expr(right))
        }
        R::Binary { op, left, right } => format!(
            "(.binary {} {} {})",
            q(op),
            raw_expr(left),
            raw_expr(right)
        ),
        R::If { cond, then_block, else_branch } => format!(
            "(.ifE {} {} {})",
            raw_expr(cond),
            raw_block(then_block),
            raw_opt(else_branch)
        ),
        R::Match { scrut, arms } => format!(
            "(.matchE {} {})",
            raw_expr(scrut),
            raw_cons(arms.iter().map(raw_expr).collect())
        ),
        R::Arm { pat, guard, body } => format!(
            "(.arm {} {} {})",
            raw_expr(pat),
            raw_opt(guard),
            raw_expr(body)
        ),
        R::PatIdent(n) => format!("(.patIdent {})", q(n)),
        R::PatPath(segs) => format!("(.patPath {})", raw_segs(segs)),
        R::PatTupleStruct(segs) => {
            format!("(.patTupleStruct {})", raw_segs(segs))
        }
        R::PatStruct(segs) => format!("(.patStruct {})", raw_segs(segs)),
        R::PatWild => ".patWild".into(),
        R::PatOr => ".patOr".into(),
        R::PatOther(k) => format!("(.patOther {})", q(k)),
        R::While { cond, body } => {
            format!("(.whileE {} {})", raw_expr(cond), raw_block(body))
        }
        R::ForLoop { expr, body } => {
            format!("(.forLoop {} {})", raw_expr(expr), raw_block(body))
        }
        R::Loop(body) => format!("(.loopE {})", raw_block(body)),
        R::Block(body) => format!("(.block {})", raw_block(body)),
        R::Paren(e) => format!("(.paren {})", raw_expr(e)),
        R::Group(e) => format!("(.group {})", raw_expr(e)),
        R::Unary { op, expr } => {
            format!("(.unary {} {})", q(op), raw_expr(expr))
        }
        R::Cast(e) => format!("(.cast {})", raw_expr(e)),
        R::Reference(e) => format!("(.reference {})", raw_expr(e)),
        R::Return(e) => format!("(.returnE {})", raw_opt(e)),
        R::Tuple(elems) => format!(
            "(.tuple {})",
            raw_cons(elems.iter().map(raw_expr).collect())
        ),
        R::Array(elems) => format!(
            "(.array {})",
            raw_cons(elems.iter().map(raw_expr).collect())
        ),
        R::Repeat { expr, len } => {
            format!("(.repeat {} {})", raw_expr(expr), raw_expr(len))
        }
        R::Struct { fields, rest } => format!(
            "(.structE {} {})",
            raw_cons(fields.iter().map(raw_expr).collect()),
            raw_opt(rest)
        ),
        R::StructField { name, expr } => format!(
            "(.structField {} {})",
            opt_str(name),
            raw_expr(expr)
        ),
        R::Range { start, end } => {
            format!("(.range {} {})", raw_opt(start), raw_opt(end))
        }
        R::Let(e) => format!("(.letE {})", raw_expr(e)),
        R::Macro { name, outcome } => {
            format!("(.macroE {} {})", q(name), raw_expr(outcome))
        }
        R::MacroSingle(e) => format!("(.macroSingle {})", raw_expr(e)),
        R::MacroList(args) => format!(
            "(.macroList {})",
            raw_cons(args.iter().map(raw_expr).collect())
        ),
        R::MacroNone => ".macroNone".into(),
        R::Path { segments, qself } => {
            format!("(.path {} {qself})", raw_segs(segments))
        }
        R::Lit { kind, text } => {
            format!("(.lit {} {})", q(kind), q(text))
        }
        R::Other(k) => format!("(.other {})", q(k)),
        R::StmtLocal { init, diverge } => format!(
            "(.stmtLocal {} {})",
            raw_opt(init),
            raw_opt(diverge)
        ),
        R::StmtExpr(e) => format!("(.stmtExpr {})", raw_expr(e)),
        R::StmtMacro { name, outcome } => {
            format!("(.stmtMacro {} {})", q(name), raw_expr(outcome))
        }
        R::StmtOther(k) => format!("(.stmtOther {})", q(k)),
    }
}

fn raw_token(t: &RawToken) -> String {
    match t {
        RawToken::Ident(n) => format!("(.ident {})", q(n)),
        RawToken::Punct(c) => {
            let esc = match c {
                '\'' => "\\'".to_string(),
                '\\' => "\\\\".to_string(),
                _ => c.to_string(),
            };
            format!("(.punct '{esc}')")
        }
        RawToken::Literal(text) => format!("(.literal {})", q(text)),
        RawToken::Group(delim, toks) => format!(
            "(.group {} {})",
            q(delim),
            list(toks.iter().map(raw_token).collect())
        ),
    }
}

fn raw_attr(a: &RawAttr) -> String {
    format!(
        "⟨{}, {}, {}, {}⟩",
        list(a.segments.iter().map(|seg| q(seg)).collect()),
        q(&a.meta),
        list(a.tokens.iter().map(raw_token).collect()),
        q(&a.tokens_text)
    )
}

fn raw_type(t: &RawType) -> String {
    match t {
        RawType::Path { segments, args } => format!(
            "(.path {} {})",
            list(segments.iter().map(|seg| q(seg)).collect()),
            list(
                args.iter()
                    .map(|a| match a {
                        RawGenericArg::Type(t) => {
                            format!("(.typeArg {})", raw_type(t))
                        }
                        RawGenericArg::Const(e) => {
                            format!("(.constArg {})", raw_expr(e))
                        }
                        RawGenericArg::Other(k) => {
                            format!("(.otherArg {})", q(k))
                        }
                    })
                    .collect()
            )
        ),
        RawType::Array { elem, len } => {
            format!("(.array {} {})", raw_type(elem), raw_expr(len))
        }
        RawType::Tuple(elems) => format!(
            "(.tuple {})",
            list(elems.iter().map(raw_type).collect())
        ),
        RawType::Reference(e) => format!("(.reference {})", raw_type(e)),
        RawType::Paren(e) => format!("(.paren {})", raw_type(e)),
        RawType::Group(e) => format!("(.group {})", raw_type(e)),
        RawType::Other(k) => format!("(.other {})", q(k)),
    }
}

fn int_pairs(pairs: &[(String, i64)]) -> String {
    list(
        pairs
            .iter()
            .map(|(k, v)| format!("({}, {v})", q(k)))
            .collect(),
    )
}

fn ty_res(t: &TyRes) -> String {
    match t {
        TyRes::Bool => ".bool".into(),
        TyRes::Int { width, signed, bits } => {
            format!("(.int {width} {signed} {bits})")
        }
        TyRes::Unit => ".unit".into(),
        TyRes::Struct(n, fields) => {
            format!("(.struct {} {})", q(n), ty_res(fields))
        }
        TyRes::Field(n, ty) => {
            format!("(.field {} {})", q(n), ty_res(ty))
        }
        TyRes::Tuple(elems) => format!("(.tuple {})", ty_res(elems)),
        TyRes::Array(elem, n) => {
            format!("(.array {} {n})", ty_res(elem))
        }
        TyRes::Option(elem) => format!("(.option {})", ty_res(elem)),
        TyRes::Enum(n, variants) => {
            format!("(.enum {} {})", q(n), ty_res(variants))
        }
        TyRes::Variant(n, elems) => {
            format!("(.variant {} {})", q(n), ty_res(elems))
        }
        TyRes::Cons(h, t) => {
            format!("(.cons {} {})", ty_res(h), ty_res(t))
        }
        TyRes::Nil => ".nil".into(),
    }
}

fn subst_types(pairs: &[(String, TyRes)]) -> String {
    list(
        pairs
            .iter()
            .map(|(k, v)| format!("({}, {})", q(k), ty_res(v)))
            .collect(),
    )
}

fn opt_raw_type(v: &Option<RawType>) -> String {
    match v {
        Some(t) => format!("(some {})", raw_type(t)),
        None => "none".into(),
    }
}

fn raw_field(f: &RawFieldDecl) -> String {
    format!(
        "⟨{}, {}, {}, {}, {}, {}, {}, {}⟩",
        q(&f.name),
        list(f.attrs.iter().map(raw_attr).collect()),
        raw_type(&f.ty),
        q(&f.ty_text),
        f.config_value,
        opt_nat(f.field_len),
        int_pairs(&f.subst_consts),
        subst_types(&f.subst_types)
    )
}

fn raw_method(m: &RawMethodBody) -> String {
    format!(
        "⟨{}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}⟩",
        q(&m.name),
        list(m.attrs.iter().map(raw_attr).collect()),
        list(
            m.sig_args
                .iter()
                .map(|(n, ok)| format!(
                    "({}, {})",
                    q(n),
                    match ok {
                        Some(b) => format!("(some {b})"),
                        None => "none".into(),
                    }
                ))
                .collect()
        ),
        m.ret_resolve_ok,
        match &m.guard {
            Some(g) => format!("(.someR {})", raw_expr(g)),
            None => ".noneR".into(),
        },
        raw_block(&m.block),
        list(m.sig_arg_tys.iter().map(raw_type).collect()),
        opt_raw_type(&m.sig_ret_ty),
        list(m.resolved_args.iter().map(ty_res).collect()),
        ty_res(&m.resolved_ret),
        subst_types(&m.subst_types),
        int_pairs(&m.subst_consts)
    )
}

fn raw_defaults(
    td: &[Option<RawType>],
    cd: &[Option<RawExpr>],
) -> (String, String) {
    (
        list(td.iter().map(opt_raw_type).collect()),
        list(
            cd.iter()
                .map(|d| match d {
                    Some(e) => format!("(some {})", raw_expr(e)),
                    None => "none".into(),
                })
                .collect(),
        ),
    )
}

fn raw_struct_def(d: &RawStructDef) -> String {
    let (td, cd) = raw_defaults(&d.type_defaults, &d.const_defaults);
    format!(
        "⟨{}, {}, {}, {}, {}, {}⟩",
        q(&d.name),
        pairs_str(&d.params),
        list(
            d.fields
                .iter()
                .map(|(n, t)| format!("({}, {})", q(n), raw_type(t)))
                .collect()
        ),
        match &d.tuple_fields {
            Some(ts) => format!(
                "(some {})",
                list(ts.iter().map(raw_type).collect())
            ),
            None => "none".into(),
        },
        td,
        cd
    )
}

fn raw_enum_def(d: &RawEnumDef) -> String {
    let (td, cd) = raw_defaults(&d.type_defaults, &d.const_defaults);
    format!(
        "⟨{}, {}, {}, {}, {}, {}⟩",
        q(&d.name),
        pairs_str(&d.params),
        list(
            d.variants
                .iter()
                .map(|(n, ts)| format!(
                    "({}, {})",
                    q(n),
                    list(ts.iter().map(raw_type).collect())
                ))
                .collect()
        ),
        list(
            d.variant_fields
                .iter()
                .map(|fs| list(fs.iter().map(opt_str).collect()))
                .collect()
        ),
        td,
        cd
    )
}

fn raw_interface_def(d: &RawInterfaceDef) -> String {
    format!(
        "⟨{}, {}, {}⟩",
        q(&d.name),
        list(d.type_params.iter().map(|n| q(n)).collect()),
        list(
            d.methods
                .iter()
                .map(|(n, args, ret)| format!(
                    "({}, {}, {})",
                    q(n),
                    list(args.iter().map(raw_type).collect()),
                    raw_type(ret)
                ))
                .collect()
        )
    )
}

fn raw_construct_stmt(stmt: &RawConstructStmt) -> String {
    match stmt {
        RawConstructStmt::Local { pat, init, init_has_cl_new } => {
            format!(
                "(.local {} {} {init_has_cl_new})",
                opt_str(pat),
                match init {
                    Some(e) => format!("(some {})", raw_expr(e)),
                    None => "none".into(),
                }
            )
        }
        RawConstructStmt::Expr(e) => {
            format!("(.expr {})", raw_expr(e))
        }
        RawConstructStmt::Other(k) => format!("(.other {})", q(k)),
    }
}

fn raw_hierarchy(h: &Option<RawHierarchy>) -> String {
    match h {
        None => "none".into(),
        Some(h) => format!(
            "(some ⟨{}, {}, {}, {}⟩)",
            q(&h.component),
            list(h.top_fields.iter().map(raw_field).collect()),
            list(
                h.instances
                    .iter()
                    .map(|(n, t)| format!("({}, {})", q(n), raw_type(t)))
                    .collect()
            ),
            list(h.construct.iter().map(raw_construct_stmt).collect())
        ),
    }
}


fn pairs_str2(pairs: &[(String, String)]) -> String {
    pairs_str(pairs)
}

fn opt_tokens(v: &Option<Vec<RawToken>>) -> String {
    match v {
        Some(toks) => format!(
            "(some {})",
            list(toks.iter().map(raw_token).collect())
        ),
        None => "none".into(),
    }
}


fn opt_raw_expr(v: &Option<RawExpr>) -> String {
    match v {
        Some(e) => format!("(some {})", raw_expr(e)),
        None => "none".into(),
    }
}

fn deriv(d: &ValueTyDeriv) -> String {
    use ValueTyDeriv as D;
    match d {
        D::Lit { kind, text } => {
            format!("(.lit {} {})", q(kind), q(text))
        }
        D::Path { segments, bits_width } => format!(
            "(.path {} {})",
            list(segments.iter().map(|seg| q(seg)).collect()),
            match bits_width {
                Some(e) => format!("(some {})", raw_expr(e)),
                None => "none".into(),
            }
        ),
        D::Field { base, member, named } => format!(
            "(.field {} {} {named})",
            deriv(base),
            q(member)
        ),
        D::MethodCall { method, receiver, args, turbo } => format!(
            "(.methodCall {} {} {} {})",
            q(method),
            deriv(receiver),
            deriv(args),
            list(turbo.iter().map(raw_expr).collect())
        ),
        D::Call { func, args, turbo } => format!(
            "(.call {} {} {})",
            deriv(func),
            deriv(args),
            list(turbo.iter().map(raw_expr).collect())
        ),
        D::Index { base, index } => {
            format!("(.index {} {})", deriv(base), deriv(index))
        }
        D::Binary { op, left, right } => format!(
            "(.binary {} {} {})",
            q(op),
            deriv(left),
            deriv(right)
        ),
        D::Unary { op, expr } => {
            format!("(.unary {} {})", q(op), deriv(expr))
        }
        D::Cast { expr, ty } => {
            format!("(.cast {} {})", deriv(expr), raw_type(ty))
        }
        D::Reference(e) => format!("(.reference {})", deriv(e)),
        D::Paren(e) => format!("(.paren {})", deriv(e)),
        D::Group(e) => format!("(.group {})", deriv(e)),
        D::Tuple(e) => format!("(.tuple {})", deriv(e)),
        D::Array(e) => format!("(.array {})", deriv(e)),
        D::Repeat { expr, len } => {
            format!("(.repeat {} {})", deriv(expr), raw_expr(len))
        }
        D::Struct { ty, fields, rest } => format!(
            "(.struct {} {} {})",
            raw_type(ty),
            deriv(fields),
            match rest {
                Some(r) => format!("(some {})", deriv(r)),
                None => "none".into(),
            }
        ),
        D::StructField { name, expr } => format!(
            "(.structField {} {})",
            opt_str(name),
            deriv(expr)
        ),
        D::Range { start, end } => format!(
            "(.range {} {})",
            match start {
                Some(e) => format!("(some {})", deriv(e)),
                None => "none".into(),
            },
            match end {
                Some(e) => format!("(some {})", deriv(e)),
                None => "none".into(),
            }
        ),
        D::If { then_block, else_branch } => format!(
            "(.ifE {} {})",
            deriv(then_block),
            match else_branch {
                Some(e) => format!("(some {})", deriv(e)),
                None => "none".into(),
            }
        ),
        D::Match { arms } => format!("(.matchE {})", deriv(arms)),
        D::Arm { body } => format!("(.arm {})", deriv(body)),
        D::Block(e) => format!("(.block {})", deriv(e)),
        D::StmtExpr(e) => format!("(.stmtExpr {})", deriv(e)),
        D::StmtLocal => ".stmtLocal".into(),
        D::StmtMacro { name, outcome } => {
            format!("(.stmtMacro {} {})", q(name), deriv(outcome))
        }
        D::StmtOther(k) => format!("(.stmtOther {})", q(k)),
        D::Macro { name, outcome } => {
            format!("(.macroE {} {})", q(name), deriv(outcome))
        }
        D::MacroSingle(e) => format!("(.macroSingle {})", deriv(e)),
        D::MacroList(e) => format!("(.macroList {})", deriv(e)),
        D::MacroNone => ".macroNone".into(),
        D::Return => ".returnE".into(),
        D::Let(e) => format!("(.letE {})", deriv(e)),
        D::While => ".whileE".into(),
        D::ForLoop => ".forLoop".into(),
        D::Loop => ".loopE".into(),
        D::Assign => ".assign".into(),
        D::Other(k) => format!("(.other {})", q(k)),
        D::Cons(h, t) => format!("(.cons {} {})", deriv(h), deriv(t)),
        D::Nil => ".nil".into(),
    }
}

fn raw_helper_sig(sig: &RawHelperSig) -> String {
    format!(
        "⟨{}, {}, {}, {}, {}⟩",
        q(&sig.name),
        list(sig.type_params.iter().map(|n| q(n)).collect()),
        list(sig.const_params.iter().map(|n| q(n)).collect()),
        list(
            sig.inputs
                .iter()
                .map(|i| format!(
                    "⟨{}, {}, {}⟩",
                    q(&i.kind),
                    opt_str(&i.name),
                    opt_raw_type(&i.ty)
                ))
                .collect()
        ),
        opt_raw_type(&sig.ret)
    )
}

fn raw_rename(r: &RawRename) -> String {
    format!(
        "⟨{}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}⟩",
        q(&r.method),
        pairs_str2(&r.rename),
        list(r.block_pre.iter().map(raw_token).collect()),
        list(r.block_post.iter().map(raw_token).collect()),
        opt_tokens(&r.guard_pre),
        opt_tokens(&r.guard_post),
        opt_tokens(&r.requires_pre),
        opt_tokens(&r.requires_post),
        opt_tokens(&r.ensures_pre),
        opt_tokens(&r.ensures_post),
        raw_block(&r.block_pre_shape),
        raw_block(&r.block_post_shape),
        opt_raw_expr(&r.guard_pre_shape),
        opt_raw_expr(&r.guard_post_shape),
        opt_raw_expr(&r.requires_pre_shape),
        opt_raw_expr(&r.requires_post_shape),
        opt_raw_expr(&r.ensures_pre_shape),
        opt_raw_expr(&r.ensures_post_shape)
    )
}

fn opt_ty_res(v: &Option<TyRes>) -> String {
    match v {
        Some(t) => format!("(some {})", ty_res(t)),
        None => "none".into(),
    }
}

fn body_infer(v: &Option<BodyInfer>) -> String {
    match v {
        None => "none".into(),
        Some(BodyInfer::Struct { name, fields, rest }) => format!(
            "(some (.struct {} {} {}))",
            q(name),
            list(
                fields
                    .iter()
                    .map(|(n, t, d)| format!(
                        "({}, {}, {})",
                        q(n),
                        ty_res(t),
                        deriv(d)
                    ))
                    .collect()
            ),
            match rest {
                Some((t, d)) => {
                    format!("(some ({}, {}))", ty_res(t), deriv(d))
                }
                None => "none".into(),
            }
        ),
        Some(BodyInfer::Enum { variant, qualified, unit }) => {
            format!(
                "(some (.enum {} {} {unit}))",
                q(variant),
                opt_str(qualified)
            )
        }
    }
}

fn raw_pat(p: &RawPat) -> String {
    match p {
        RawPat::Ident(n) => format!("(.ident {})", q(n)),
        RawPat::Wild => ".wild".into(),
        RawPat::Tuple(es) => format!(
            "(.tuple {})",
            list(es.iter().map(raw_pat).collect())
        ),
        RawPat::TupleStruct { segments, elems } => format!(
            "(.tupleStruct {} {})",
            list(segments.iter().map(|seg| q(seg)).collect()),
            list(elems.iter().map(raw_pat).collect())
        ),
        RawPat::Struct { segments, fields } => format!(
            "(.structPat {} {})",
            list(segments.iter().map(|seg| q(seg)).collect()),
            list(
                fields
                    .iter()
                    .map(|(n, f)| format!("({}, {})", q(n), raw_pat(f)))
                    .collect()
            )
        ),
        RawPat::Or(cs) => format!(
            "(.orPat {})",
            list(cs.iter().map(raw_pat).collect())
        ),
        RawPat::Paren(e) => format!("(.paren {})", raw_pat(e)),
        RawPat::Reference(e) => {
            format!("(.reference {})", raw_pat(e))
        }
        RawPat::Type(e) => format!("(.typePat {})", raw_pat(e)),
        RawPat::Other(k) => format!("(.other {})", q(k)),
    }
}

fn local_origin(o: &LocalOrigin) -> String {
    match o {
        LocalOrigin::FixedU64 => ".fixedU64".into(),
        LocalOrigin::Declared {
            ty,
            subst_types: st,
            subst_consts: sc,
        } => format!(
            "(.declared {} {} {})",
            raw_type(ty),
            subst_types(st),
            int_pairs(sc)
        ),
        LocalOrigin::Value {
            deriv: d,
            deriv_prefix,
            subst_types: st,
            subst_consts: sc,
        } => format!(
            "(.value {} {} {} {})",
            deriv(d),
            q(deriv_prefix),
            subst_types(st),
            int_pairs(sc)
        ),
        LocalOrigin::Pattern {
            scrut,
            pat,
            deriv_prefix,
            subst_types: st,
            subst_consts: sc,
        } => format!(
            "(.pattern {} {} {} {} {})",
            deriv(scrut),
            raw_pat(pat),
            q(deriv_prefix),
            subst_types(st),
            int_pairs(sc)
        ),
        LocalOrigin::IterElem {
            deriv: d,
            pat,
            deriv_prefix,
            subst_types: st,
            subst_consts: sc,
        } => format!(
            "(.iterElem {} {} {} {} {})",
            deriv(d),
            raw_pat(pat),
            q(deriv_prefix),
            subst_types(st),
            int_pairs(sc)
        ),
        LocalOrigin::Param {
            arg,
            param,
            coerce,
            deriv_prefix,
            subst_types: st,
            subst_consts: sc,
        } => format!(
            "(.param {} {} {coerce} {} {} {})",
            match arg {
                Some(d) => format!("(some {})", deriv(d)),
                None => "none".into(),
            },
            opt_raw_type(param),
            q(deriv_prefix),
            subst_types(st),
            int_pairs(sc)
        ),
        LocalOrigin::Previous => ".previous".into(),
        LocalOrigin::PreviousKey(k) => {
            format!("(.previousKey {})", q(k))
        }
        LocalOrigin::ArrayUpgrade {
            deriv: d,
            len,
            deriv_prefix,
            subst_types: st,
            subst_consts: sc,
        } => format!(
            "(.arrayUpgrade {} {len} {} {} {})",
            deriv(d),
            q(deriv_prefix),
            subst_types(st),
            int_pairs(sc)
        ),
        LocalOrigin::Recorded => ".recorded".into(),
    }
}

fn local_event(e: &LocalEvent) -> String {
    format!(
        "⟨{}, {}, {}, {}, {}, {}, {}⟩",
        e.seq,
        q(&e.prefix),
        q(&e.name),
        q(&e.key),
        ty_res(&e.ty),
        local_origin(&e.origin),
        opt_str(&e.alias_key)
    )
}

fn provenance(seqs: &[usize]) -> String {
    list(seqs.iter().map(|n| n.to_string()).collect())
}

fn body_site(site: &BodyTySite) -> String {
    format!(
        "⟨{}, {}, {}, {}, {}, {}, {}, {}, {}⟩",
        q(&site.kind),
        raw_type(&site.ty),
        subst_types(&site.subst_types),
        int_pairs(&site.subst_consts),
        opt_ty_res(&site.resolved),
        body_infer(&site.infer),
        subst_types(&site.locals),
        q(&site.locals_prefix),
        provenance(&site.locals_provenance)
    )
}

fn helper_arg(a: &HelperArg) -> String {
    match a {
        HelperArg::FieldAlias(r) => {
            format!("(.fieldAlias {})", opt_ty_res(r))
        }
        HelperArg::LocalAlias => ".localAlias".into(),
        HelperArg::Val(t, d) => format!("(.val {} {})", ty_res(t), deriv(d)),
    }
}

fn helper_site(site: &HelperTySite) -> String {
    format!(
        "⟨{}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}⟩",
        q(&site.name),
        list(site.params.iter().map(raw_type).collect()),
        opt_raw_type(&site.ret),
        list(site.args.iter().map(helper_arg).collect()),
        int_pairs(&site.turbo_consts),
        subst_types(&site.subst_types),
        int_pairs(&site.subst_consts),
        opt_ty_res(&site.ret_resolved),
        list(
            site.coerce_resolved
                .iter()
                .map(|v| match v {
                    Some(inner) => {
                        format!("(some {})", opt_ty_res(inner))
                    }
                    None => "none".into(),
                })
                .collect()
        ),
        subst_types(&site.locals),
        q(&site.locals_prefix),
        provenance(&site.locals_provenance)
    )
}

fn gen_component(name: &str, d: &ScannerDerivation, out: &mut String) {
    let _ = writeln!(
        out,
        "/-! {name}: fields={} methods={} helpers={} actions={} edges={} -/",
        d.fields.len(),
        d.methods.len(),
        d.helpers.len(),
        d.actions.len(),
        d.edges.len()
    );
    let _ = writeln!(
        out,
        "def {name}_fields : List CensusField := {}",
        list(d.fields.iter().map(field).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_methods : List Method := {}",
        list(d.methods.iter().map(method).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_helpers : List Helper := {}",
        list(d.helpers.iter().map(helper).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_binds : List (String × String) := {}",
        pairs_str(&d.binds)
    );
    let _ = writeln!(
        out,
        "def {name}_actions : List ActionInput := {}",
        list(d.actions.iter().map(action).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_orderBefore : List (String × String) := {}",
        pairs_str(&d.order_before)
    );
    let _ = writeln!(
        out,
        "def {name}_expected : Derivation := ⟨{}, {}, {}, {}⟩",
        list(d.actions.iter().map(|a| summary(&a.summary)).collect()),
        list(
            d.slot_vis
                .iter()
                .map(|(f, v)| format!("({}, .{v})", q(f)))
                .collect()
        ),
        list(
            d.edges
                .iter()
                .map(|(a, b)| format!("({a}, {b})"))
                .collect()
        ),
        list(d.order.iter().map(|n| n.to_string()).collect())
    );
    let _ = writeln!(
        out,
        "theorem {name}_derive : deriveAll {name}_fields {name}_methods \
         {name}_helpers {name}_binds {name}_actions {name}_orderBefore \
         = some {name}_expected := by decide"
    );
    let _ = writeln!(
        out,
        "def {name}_rawFields : List RawFieldDecl := {}",
        list(d.raw_fields.iter().map(raw_field).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_constEnv : ConstEnv := ⟨{}, {}, {}⟩",
        int_pairs(&d.cfg_consts),
        list(
            d.cfg_bools
                .iter()
                .map(|(k, v)| format!("({}, {v})", q(k)))
                .collect()
        ),
        list(
            d.world_consts
                .iter()
                .map(|(k, e)| format!("({}, {})", q(k), raw_expr(e)))
                .collect()
        )
    );
    let _ = writeln!(
        out,
        "def {name}_rawBodies : List RawMethodDecl := {}",
        list(d.raw_methods.iter().map(raw_method).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_allHelpers : List (String × List String) := {}",
        list(
            d.all_helpers
                .iter()
                .map(|(n, args)| format!(
                    "({}, {})",
                    q(n),
                    list(args.iter().map(|a| q(a)).collect())
                ))
                .collect()
        )
    );
    let _ = writeln!(
        out,
        "def {name}_rawHelpers : List Raw := {}",
        list(
            d.raw_helpers
                .iter()
                .map(|h| raw_block(&h.block))
                .collect()
        )
    );
    let _ = writeln!(
        out,
        "def {name}_payloads : List (List TyRes) := {}",
        list(
            d.field_payloads
                .iter()
                .map(|ps| list(ps.iter().map(ty_res).collect()))
                .collect()
        )
    );
    let _ = writeln!(
        out,
        "def {name}_typeEnv : TypeEnv := ⟨{}, {}, {}, {}⟩",
        list(
            d.cfg_type_params
                .iter()
                .map(|(n, t)| format!("({}, {})", q(n), opt_raw_type(t)))
                .collect()
        ),
        list(d.world_structs.iter().map(raw_struct_def).collect()),
        list(d.world_enums.iter().map(raw_enum_def).collect()),
        list(
            d.world_interfaces
                .iter()
                .map(raw_interface_def)
                .collect()
        )
    );
    let _ = writeln!(
        out,
        "def {name}_forwarded : List (String × String) := {}",
        pairs_str(&d.forwarded)
    );
    let _ = writeln!(
        out,
        "def {name}_hierarchy : Option RawHierarchy := {}",
        raw_hierarchy(&d.hierarchy)
    );
    let _ = writeln!(
        out,
        "def {name}_renames : List RawRename := {}",
        list(d.renames.iter().map(raw_rename).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_bodySites : List BodyTySite := {}",
        list(d.body_sites.iter().map(body_site).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_helperSites : List HelperTySite := {}",
        list(d.helper_sites.iter().map(helper_site).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_rawHelperSigs : List RawHelperSig := {}",
        list(d.raw_helper_sigs.iter().map(raw_helper_sig).collect())
    );
    let _ = writeln!(
        out,
        "def {name}_localEvents : List LocalEvent := {}",
        list(d.local_events.iter().map(local_event).collect())
    );
    let _ = writeln!(
        out,
        "theorem {name}_census : checkRaw {name}_constEnv \
         {name}_typeEnv {name}_rawFields {name}_fields \
         {name}_payloads {name}_rawBodies {name}_methods \
         {name}_rawHelpers {name}_helpers {name}_allHelpers \
         {name}_hierarchy {name}_binds {name}_forwarded \
         {name}_renames {name}_bodySites {name}_helperSites \
         {name}_rawHelperSigs {name}_localEvents = true := by decide"
    );
}

/// Generate Lean scanner corpus modules: (relative path,
/// content), one per encoded component plus the registry.
pub fn generate_scanner_files() -> Result<Vec<(String, String)>, String> {
    let mut files = Vec::new();
    let mut comps = Vec::new();
    let mut refused = Vec::new();
    for entry in STDLIB_CORPUS {
        match encode_corpus_entry(entry) {
            Ok(enc) => {
                let mut out = String::from(
                    "import RatchetFormalLean.Scanner\n\n\
                     set_option maxHeartbeats 1000000\n\
                     set_option maxRecDepth 10000\n\
                     namespace RatchetFormalLean.ScannerCorpus\n\n\
                     open RatchetFormalLean.Scanner\n\n",
                );
                gen_component(entry.name, &enc.scanner, &mut out);
                out.push_str("\nend RatchetFormalLean.ScannerCorpus\n");
                files.push((
                    format!("RatchetFormalLean/ScannerCorpus/{}.lean", entry.name),
                    out,
                ));
                comps.push(entry.name);
            }
            Err(e) => refused.push(format!("{}: {e}", entry.name)),
        }
    }
    let mut reg = String::new();
    for n in &comps {
        let _ = writeln!(reg, "import RatchetFormalLean.ScannerCorpus.{n}");
    }
    reg.push_str("\nnamespace RatchetFormalLean.ScannerCorpus\n\n");
    let _ = writeln!(
        reg,
        "def components : List String := {}",
        list(comps.iter().map(|n| q(n)).collect())
    );
    for r in &refused {
        let _ = writeln!(reg, "-- refused-named: {r}");
    }
    reg.push_str("\nend RatchetFormalLean.ScannerCorpus\n");
    files.push(("RatchetFormalLean/ScannerCorpus.lean".to_string(), reg));
    Ok(files)
}
