//! Emitter core: specialization, schedule derivation, syn-AST
//! lowering to schedule-versioned procedural SystemVerilog.

use crate::parse::{generic_params, FieldClass, FnDef, MethodDef, MethodKind, StructDef, World};
use crate::ty::{int_literal, logic_decl, resize, slice_msb, Ty};
use crate::{
    err, Dialect, EmitConfig, EmitError, Emitted, LeafClass, PhaseSignal, PortGroup, PortKind,
    PortSlice, VersionSignal,
};
use quote::ToTokens;
use ratchet::sv::{CostReport, DivModOp, DivModSite, SynthClass};
use ratchet::Vis;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use syn::parse::Parser as _;
use syn::{BinOp, Expr, Pat, Stmt, Type, UnOp};

#[derive(Clone, Default)]
pub struct Subst {
    pub types: BTreeMap<String, Ty>,
    pub consts: BTreeMap<String, i64>,
}

pub struct Resolver<'w> {
    pub world: &'w World,
    pub cfg: &'w EmitConfig,
}

fn path_last(p: &syn::Path) -> String {
    p.segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn path_string(p: &syn::Path) -> String {
    p.segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

pub fn parse_int_lit(lit: &syn::LitInt) -> Option<i128> {
    let s = lit.to_string();
    let s = s.replace('_', "");
    // Strip type suffix.
    let mut end = s.len();
    for (i, c) in s.char_indices().rev() {
        if c.is_ascii_alphabetic() {
            end = i;
        } else {
            break;
        }
    }
    // Careful: hex digits are alphabetic; only strip known suffixes.
    let mut core = s.as_str();
    for suf in [
        "usize", "isize", "u128", "i128", "u64", "i64", "u32", "i32", "u16", "i16", "u8", "i8",
    ] {
        if let Some(stripped) = core.strip_suffix(suf) {
            core = stripped;
            break;
        }
    }
    let _ = end;
    let (radix, digits) = if let Some(d) = core.strip_prefix("0x") {
        (16, d)
    } else if let Some(d) = core.strip_prefix("0b") {
        (2, d)
    } else if let Some(d) = core.strip_prefix("0o") {
        (8, d)
    } else {
        (10, core)
    };
    i128::from_str_radix(digits, radix).ok()
}

/// Signed minimum of a `w`-bit integer as an i128 pattern value.
/// `-(1i128 << (w - 1))` panics at w = 128 (the shift already
/// yields i128::MIN); this form is exact for every w <= 128.
/// Associated float constant (`f64::INFINITY`,
/// `std::f64::consts::PI`, `f32::EPSILON`, ...) as
/// (width, packed bits). Width comes from the path's
/// `f32`/`f64` segment, else the expected float width.
/// Per-width constants: f32 EPSILON/MAX/etc. are not the
/// f64 values cast down.
pub fn float_assoc_const(segs: &[String], expected: Option<&Ty>) -> Option<(u32, u64)> {
    let name = segs.last()?.as_str();
    let width = if segs.iter().any(|s| s == "f32") {
        32
    } else if segs.iter().any(|s| s == "f64") {
        64
    } else {
        match expected {
            Some(Ty::Float { w }) => *w,
            _ => return None,
        }
    };
    macro_rules! c64 {
        ($v:expr) => {
            Some((64, ($v as f64).to_bits()))
        };
    }
    macro_rules! c32 {
        ($v:expr) => {
            Some((32, ($v as f32).to_bits() as u64))
        };
    }
    if width == 64 {
        match name {
            "INFINITY" => c64!(f64::INFINITY),
            "NEG_INFINITY" => c64!(f64::NEG_INFINITY),
            "NAN" => c64!(f64::NAN),
            "EPSILON" => c64!(f64::EPSILON),
            "MAX" => c64!(f64::MAX),
            "MIN" => c64!(f64::MIN),
            "MIN_POSITIVE" => c64!(f64::MIN_POSITIVE),
            "PI" => c64!(std::f64::consts::PI),
            "TAU" => c64!(std::f64::consts::TAU),
            "E" => c64!(std::f64::consts::E),
            "FRAC_PI_2" => c64!(std::f64::consts::FRAC_PI_2),
            "FRAC_PI_3" => c64!(std::f64::consts::FRAC_PI_3),
            "FRAC_PI_4" => c64!(std::f64::consts::FRAC_PI_4),
            "FRAC_PI_6" => c64!(std::f64::consts::FRAC_PI_6),
            "FRAC_PI_8" => c64!(std::f64::consts::FRAC_PI_8),
            "FRAC_1_PI" => c64!(std::f64::consts::FRAC_1_PI),
            "FRAC_2_PI" => c64!(std::f64::consts::FRAC_2_PI),
            "FRAC_2_SQRT_PI" => c64!(std::f64::consts::FRAC_2_SQRT_PI),
            "SQRT_2" => c64!(std::f64::consts::SQRT_2),
            "FRAC_1_SQRT_2" => c64!(std::f64::consts::FRAC_1_SQRT_2),
            "LN_2" => c64!(std::f64::consts::LN_2),
            "LN_10" => c64!(std::f64::consts::LN_10),
            "LOG2_E" => c64!(std::f64::consts::LOG2_E),
            "LOG2_10" => c64!(std::f64::consts::LOG2_10),
            "LOG10_E" => c64!(std::f64::consts::LOG10_E),
            "LOG10_2" => c64!(std::f64::consts::LOG10_2),
            _ => None,
        }
    } else {
        match name {
            "INFINITY" => c32!(f32::INFINITY),
            "NEG_INFINITY" => c32!(f32::NEG_INFINITY),
            "NAN" => c32!(f32::NAN),
            "EPSILON" => c32!(f32::EPSILON),
            "MAX" => c32!(f32::MAX),
            "MIN" => c32!(f32::MIN),
            "MIN_POSITIVE" => c32!(f32::MIN_POSITIVE),
            "PI" => c32!(std::f32::consts::PI),
            "TAU" => c32!(std::f32::consts::TAU),
            "E" => c32!(std::f32::consts::E),
            "FRAC_PI_2" => c32!(std::f32::consts::FRAC_PI_2),
            "FRAC_PI_3" => c32!(std::f32::consts::FRAC_PI_3),
            "FRAC_PI_4" => c32!(std::f32::consts::FRAC_PI_4),
            "FRAC_PI_6" => c32!(std::f32::consts::FRAC_PI_6),
            "FRAC_PI_8" => c32!(std::f32::consts::FRAC_PI_8),
            "FRAC_1_PI" => c32!(std::f32::consts::FRAC_1_PI),
            "FRAC_2_PI" => c32!(std::f32::consts::FRAC_2_PI),
            "FRAC_2_SQRT_PI" => c32!(std::f32::consts::FRAC_2_SQRT_PI),
            "SQRT_2" => c32!(std::f32::consts::SQRT_2),
            "FRAC_1_SQRT_2" => c32!(std::f32::consts::FRAC_1_SQRT_2),
            "LN_2" => c32!(std::f32::consts::LN_2),
            "LN_10" => c32!(std::f32::consts::LN_10),
            "LOG2_E" => c32!(std::f32::consts::LOG2_E),
            "LOG2_10" => c32!(std::f32::consts::LOG2_10),
            "LOG10_E" => c32!(std::f32::consts::LOG10_E),
            "LOG10_2" => c32!(std::f32::consts::LOG10_2),
            _ => None,
        }
    }
}

fn one_float_arg<'a>(args: &'a [Expr], method: &str) -> Result<&'a Expr, EmitError> {
    if args.len() == 1 {
        Ok(&args[0])
    } else {
        err(format!("float method {method} needs exactly one argument"))
    }
}

pub fn signed_min(w: u32) -> i128 {
    if w >= 128 {
        i128::MIN
    } else {
        -(1i128 << (w - 1))
    }
}

/// SV literal for the min/max bound of a `w`-bit integer,
/// sign-extended (signed) or zero-extended (unsigned) to
/// `out_w` bits. Needed beyond `int_literal` at w = 128: the
/// unsigned max 2^128-1 does not fit i128, and a negative bound
/// extended past 128 bits loses its sign bits through the u128
/// cast in `int_literal`.
pub fn int_bound_literal(w: u32, signed: bool, is_min: bool, out_w: u32) -> String {
    if out_w <= 128 && w < 128 {
        let v = match (signed, is_min) {
            (true, true) => signed_min(w),
            (true, false) => (1i128 << (w - 1)) - 1,
            (false, true) => 0,
            (false, false) => (1i128 << w) - 1,
        };
        return int_literal(v, out_w);
    }
    // Bit pattern, MSB first: signed min is sign-extended
    // 100..0, signed max is 011..1, unsigned max is w ones
    // zero-extended, unsigned min is zero.
    let mut bits = vec![false; out_w as usize];
    for (i, b) in bits.iter_mut().enumerate() {
        let pos = out_w - 1 - i as u32; // bit index from LSB
        *b = match (signed, is_min) {
            (true, true) => pos >= w - 1,
            (true, false) => pos < w - 1,
            (false, true) => false,
            (false, false) => pos < w,
        };
    }
    // Pad to a whole number of hex digits on the left;
    // chunking the raw MSB-first bits misaligns the low
    // digits when out_w % 4 != 0.
    let pad = (4 - out_w % 4) % 4;
    let mut padded = vec![false; pad as usize];
    padded.extend(bits);
    let mut hex = String::new();
    for chunk in padded.chunks(4) {
        let mut v = 0u32;
        for b in chunk {
            v = (v << 1) | (*b as u32);
        }
        hex.push(char::from_digit(v, 16).unwrap());
    }
    let hex = hex.trim_start_matches('0');
    format!("{out_w}'h{}", if hex.is_empty() { "0" } else { hex })
}

fn int_suffix(lit: &syn::LitInt) -> Option<Ty> {
    match lit.suffix() {
        "u8" => Some(Ty::Int {
            w: 8,
            signed: false,
        }),
        "u16" => Some(Ty::Int {
            w: 16,
            signed: false,
        }),
        "u32" => Some(Ty::Int {
            w: 32,
            signed: false,
        }),
        "u64" => Some(Ty::Int {
            w: 64,
            signed: false,
        }),
        "u128" => Some(Ty::Int {
            w: 128,
            signed: false,
        }),
        "i8" => Some(Ty::Int { w: 8, signed: true }),
        "i16" => Some(Ty::Int {
            w: 16,
            signed: true,
        }),
        "i32" => Some(Ty::Int {
            w: 32,
            signed: true,
        }),
        "i64" => Some(Ty::Int {
            w: 64,
            signed: true,
        }),
        "i128" => Some(Ty::Int {
            w: 128,
            signed: true,
        }),
        "usize" => Some(Ty::Usize),
        "isize" => Some(Ty::Isize),
        _ => None,
    }
}

impl<'w> Resolver<'w> {
    pub fn const_eval(&self, e: &Expr, subst: &Subst) -> Option<i128> {
        match e {
            Expr::Lit(l) => match &l.lit {
                syn::Lit::Int(i) => parse_int_lit(i),
                syn::Lit::Bool(b) => Some(b.value as i128),
                _ => None,
            },
            Expr::Paren(p) => self.const_eval(&p.expr, subst),
            Expr::Group(g) => self.const_eval(&g.expr, subst),
            Expr::Cast(c) => self.const_eval(&c.expr, subst),
            Expr::Unary(u) => {
                let v = self.const_eval(&u.expr, subst)?;
                match u.op {
                    UnOp::Neg(_) => v.checked_neg(),
                    UnOp::Not(_) => Some(!v),
                    _ => None,
                }
            }
            Expr::Binary(b) => {
                let l = self.const_eval(&b.left, subst)?;
                let r = self.const_eval(&b.right, subst)?;
                match b.op {
                    BinOp::Add(_) => l.checked_add(r),
                    BinOp::Sub(_) => l.checked_sub(r),
                    BinOp::Mul(_) => l.checked_mul(r),
                    BinOp::Div(_) => l.checked_div(r),
                    BinOp::Rem(_) => l.checked_rem(r),
                    BinOp::Shl(_) => u32::try_from(r).ok().and_then(|r| l.checked_shl(r)),
                    BinOp::Shr(_) => u32::try_from(r).ok().and_then(|r| l.checked_shr(r)),
                    BinOp::BitAnd(_) => Some(l & r),
                    BinOp::BitOr(_) => Some(l | r),
                    BinOp::BitXor(_) => Some(l ^ r),
                    BinOp::Eq(_) => Some((l == r) as i128),
                    BinOp::Ne(_) => Some((l != r) as i128),
                    BinOp::Lt(_) => Some((l < r) as i128),
                    BinOp::Le(_) => Some((l <= r) as i128),
                    BinOp::Gt(_) => Some((l > r) as i128),
                    BinOp::Ge(_) => Some((l >= r) as i128),
                    _ => None,
                }
            }
            Expr::Macro(m) => {
                // const_lit!(expr) mint (§1 Const<T>): the
                // argument is the elaboration constant.
                if path_last(&m.mac.path) == "const_lit" {
                    if let Ok(inner) = syn::parse2::<Expr>(m.mac.tokens.clone()) {
                        return self.const_eval(&inner, subst);
                    }
                }
                None
            }
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                // Const<T> extraction/casts fold (§1).
                if matches!(method.as_str(), "get" | "as_usize" | "as_u64" | "as_i64")
                    && mc.args.is_empty()
                {
                    return self.const_eval(&mc.receiver, subst);
                }
                // cfg_<field>() const read: config value supplied
                // for the field, else a const parameter of the
                // field name.
                if let Some(field) = method.strip_prefix("cfg_") {
                    if mc.args.is_empty() {
                        if let Some(text) = self.cfg.config_values.get(field) {
                            let text = text.trim();
                            if text == "true" {
                                return Some(1);
                            }
                            if text == "false" {
                                return Some(0);
                            }
                            if let Ok(e) = syn::parse_str::<Expr>(text) {
                                if let Some(v) = self.const_eval(&e, subst) {
                                    return Some(v);
                                }
                            }
                        }
                        if let Some(v) = self.cfg.const_params.get(field) {
                            return Some(*v as i128);
                        }
                    }
                }
                None
            }
            Expr::Path(p) => {
                // Const::TRUE / Const::FALSE (§1).
                let last = path_last(&p.path);
                if (last == "TRUE" || last == "FALSE")
                    && p.path.segments.iter().any(|seg| seg.ident == "Const")
                {
                    return Some((last == "TRUE") as i128);
                }
                // Bits::<W>::ZERO / ONES in constant expressions
                // (`Bits::<W>::ONES >> (W - 1)` state default).
                let last = path_last(&p.path);
                if last == "ZERO" || last == "ONES" {
                    if p.path.segments.iter().any(|seg| seg.ident == "Bits") {
                        return Some(if last == "ZERO" {
                            0
                        } else {
                            match self.bits_width(&p.path, subst) {
                                Some(w) if w < 127 => (1i128 << w) - 1,
                                _ => -1,
                            }
                        });
                    }
                }
                let name = path_last(&p.path);
                if let Some(v) = subst.consts.get(&name) {
                    return Some(*v as i128);
                }
                if let Some(v) = self.cfg.const_params.get(&name) {
                    return Some(*v as i128);
                }
                if let Some((_, ce)) = self.world.consts.get(&name) {
                    // Avoid infinite recursion on self-reference.
                    if let Expr::Path(p2) = ce {
                        if path_last(&p2.path) == name {
                            return None;
                        }
                    }
                    return self.const_eval(ce, subst);
                }
                None
            }
            _ => None,
        }
    }

    /// Width from a `Bits::<W>` turbofish segment in a path, where
    /// W may be a literal, a const expression, or a bare
    /// const-generic ident (which syn parses as a type argument).
    pub fn bits_width(&self, path: &syn::Path, subst: &Subst) -> Option<u32> {
        for seg in &path.segments {
            if seg.ident != "Bits" {
                continue;
            }
            if let syn::PathArguments::AngleBracketed(ab) = &seg.arguments {
                for a in &ab.args {
                    let v = match a {
                        syn::GenericArgument::Const(e) => self.const_eval(e, subst),
                        syn::GenericArgument::Type(Type::Path(p)) if p.path.segments.len() == 1 => {
                            let name = p.path.segments[0].ident.to_string();
                            subst
                                .consts
                                .get(&name)
                                .or_else(|| self.cfg.const_params.get(&name))
                                .map(|v| *v as i128)
                        }
                        _ => None,
                    };
                    if let Some(v) = v {
                        if (1..=512).contains(&v) {
                            return Some(v as u32);
                        }
                    }
                }
            }
        }
        None
    }

    fn generic_args(
        &self,
        seg: &syn::PathSegment,
        subst: &Subst,
    ) -> Result<(Vec<Ty>, Vec<i64>), EmitError> {
        let mut tys = Vec::new();
        let mut consts = Vec::new();
        if let syn::PathArguments::AngleBracketed(ab) = &seg.arguments {
            for arg in &ab.args {
                match arg {
                    syn::GenericArgument::Type(t) => {
                        // syn parses a bare const-generic ident
                        // (`Bits<W>`, `Foo<W>`) as a type argument;
                        // if it names a const in the specialization
                        // (and not a type parameter), it is one.
                        let const_ident = match t {
                            Type::Path(p) if p.path.segments.len() == 1 => {
                                let seg = &p.path.segments[0];
                                let name = seg.ident.to_string();
                                if matches!(seg.arguments, syn::PathArguments::None)
                                    && !subst.types.contains_key(&name)
                                {
                                    subst
                                        .consts
                                        .get(&name)
                                        .or_else(|| self.cfg.const_params.get(&name))
                                        .copied()
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        };
                        match const_ident {
                            Some(v) => consts.push(v),
                            None => tys.push(self.resolve_type(t, subst)?),
                        }
                    }
                    syn::GenericArgument::Const(e) => {
                        let v = self.const_eval(e, subst).ok_or_else(|| {
                            EmitError(format!(
                                "const generic argument `{}` is not an elaboration constant in the supplied specialization",
                                e.to_token_stream()
                            ))
                        })?;
                        consts.push(v as i64);
                    }
                    syn::GenericArgument::Lifetime(_) => {}
                    _ => return err("unsupported generic argument form in synth type"),
                }
            }
        }
        Ok((tys, consts))
    }

    /// Resolve a contract marker type (`QueueIfcEnq<u64>` or
    /// `queue_ifc::Enq<u64>`) to (arg, ret) types via the
    /// `#[cl_interface]` declaration in the world (§3 API/impl).
    /// Named error when the interface is not in the source set.
    pub fn contract_arg_ret(
        &self,
        marker: &Type,
        subst: &Subst,
    ) -> Result<(Ty, Ty), EmitError> {
        let (segs, args) = match marker {
            Type::Path(p) => {
                let segs: Vec<String> =
                    p.path.segments.iter().map(|s| s.ident.to_string()).collect();
                let (_, tys, _) = type_head(marker).unwrap_or_default();
                (segs, tys)
            }
            _ => return err("ContractCaller<Marker> marker must be a type path (§3 API/impl)"),
        };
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
        for (iname, idef) in &self.world.interfaces {
            for (mname, margs, mret) in &idef.methods {
                let flat = format!("{iname}{}", camel(mname));
                let last = segs.last().cloned().unwrap_or_default();
                let module_form = segs.len() >= 2 && last == camel(mname);
                if last != flat && !module_form {
                    continue;
                }
                // Trait params := marker args (resolved in caller subst).
                let (tparams, _) = generic_params(&idef.generics);
                let mut sub = subst.clone();
                for (i, tp) in tparams.iter().enumerate() {
                    if let Some(a) = args.get(i) {
                        sub.types
                            .insert(tp.clone(), self.resolve_type(a, subst)?);
                    }
                }
                let arg = match margs.len() {
                    0 => Ty::Unit,
                    1 => self.resolve_type(&margs[0], &sub)?,
                    _ => Ty::Tuple(
                        margs
                            .iter()
                            .map(|a| self.resolve_type(a, &sub))
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                };
                let ret = self.resolve_type(mret, &sub)?;
                return Ok((arg, ret));
            }
        }
        err(format!(
            "ContractCaller marker `{}` does not resolve to a #[cl_interface] method in the source set (§3 API/impl: include the interface declaration file)",
            segs.join("::")
        ))
    }

    pub fn resolve_type(&self, ty: &Type, subst: &Subst) -> Result<Ty, EmitError> {
        match ty {
            Type::Paren(p) => self.resolve_type(&p.elem, subst),
            Type::Group(g) => self.resolve_type(&g.elem, subst),
            Type::Reference(r) => self.resolve_type(&r.elem, subst),
            Type::Tuple(t) => {
                if t.elems.is_empty() {
                    Ok(Ty::Unit)
                } else {
                    let mut es = Vec::new();
                    for e in &t.elems {
                        es.push(self.resolve_type(e, subst)?);
                    }
                    Ok(Ty::Tuple(es))
                }
            }
            Type::Array(a) => {
                let elem = self.resolve_type(&a.elem, subst)?;
                let len = self.const_eval(&a.len, subst).ok_or_else(|| {
                    EmitError(format!(
                        "array length `{}` is not an elaboration constant",
                        a.len.to_token_stream()
                    ))
                })?;
                if len < 0 {
                    return err("negative array length");
                }
                Ok(Ty::Array(Box::new(elem), len as usize))
            }
            Type::Slice(_) => err(
                "slice type &[T] as a declared type is a named hole outside a let binding (capacity is not in the type; `let s: &[T] = self.batch.as_slice();` is supported, a field/return/callee-parameter slice is not; a pure-helper slice parameter lowers from the argument snapshot)",
            ),
            Type::Never(_) => Ok(Ty::Unit),
            Type::Path(p) => {
                let seg = p.path.segments.last().unwrap();
                let name = seg.ident.to_string();
                match name.as_str() {
                    "bool" => return Ok(Ty::Bool),
                    "u8" => return Ok(Ty::Int { w: 8, signed: false }),
                    "u16" => return Ok(Ty::Int { w: 16, signed: false }),
                    "u32" => return Ok(Ty::Int { w: 32, signed: false }),
                    "u64" => return Ok(Ty::Int { w: 64, signed: false }),
                    "u128" => return Ok(Ty::Int { w: 128, signed: false }),
                    "i8" => return Ok(Ty::Int { w: 8, signed: true }),
                    "i16" => return Ok(Ty::Int { w: 16, signed: true }),
                    "i32" => return Ok(Ty::Int { w: 32, signed: true }),
                    "i64" => return Ok(Ty::Int { w: 64, signed: true }),
                    "i128" => return Ok(Ty::Int { w: 128, signed: true }),
                    "usize" => return Ok(Ty::Usize),
                    "isize" => return Ok(Ty::Isize),
                    "f32" | "f64" => {
                        if self.cfg.latency_sim_model {
                            return Ok(Ty::Float {
                                w: if name == "f32" { 32 } else { 64 },
                            });
                        }
                        return err(format!(
                            "float type {name} is excluded from the synth subset (MVP); carry Bits<32>/Bits<64> plus a blackbox FP unit (D8), substitute an exact-contract stdlib unit through the autosynth registry (FpDivSqrtCL f32 28 / f64 57 cycles multicycle), or opt into the NON-SYNTHESIZABLE float-latency simulation model with EmitConfig::latency_sim_model(true)"
                        ));
                    }
                    "char" | "str" | "String" => {
                        return err(format!(
                            "type {name} is excluded from the synth subset"
                        ))
                    }
                    "CompHandle" => {
                        return err(
                            "hierarchy: CompHandle subcomponent field — single-component emit() cannot lower it; use emit_design() for hierarchy (P2, instances/bind wiring)",
                        )
                    }
                    _ => {}
                }
                if let Some(t) = subst.types.get(&name) {
                    return Ok(t.clone());
                }
                if name == "ContractCaller" {
                    // Contract-typed caller (§3 API/impl) lowers as
                    // Caller<Arg, Ret> of the contract method; the
                    // chosen impl is what emits (Q1).
                    let marker = match &seg.arguments {
                        syn::PathArguments::AngleBracketed(ab) => ab
                            .args
                            .iter()
                            .find_map(|a| match a {
                                syn::GenericArgument::Type(t) => Some(t.clone()),
                                _ => None,
                            })
                            .ok_or_else(|| {
                                EmitError("ContractCaller<Marker> needs a marker type".into())
                            })?,
                        _ => {
                            return err(
                                "ContractCaller<Marker> needs a marker type (§3 API/impl)",
                            )
                        }
                    };
                    let (arg, ret) = self.contract_arg_ret(&marker, subst)?;
                    return Ok(Ty::Caller(Box::new(arg), Box::new(ret)));
                }
                // ProbeVal<f32/f64>: the tag is excluded, so
                // the float inner needs no latency sim model.
                if name == "ProbeVal" {
                    if let syn::PathArguments::AngleBracketed(ab) = &seg.arguments {
                        if let Some(syn::GenericArgument::Type(syn::Type::Path(tp))) =
                            ab.args.first()
                        {
                            if let Some(last) = tp.path.segments.last() {
                                let inner = last.ident.to_string();
                                if inner == "f32" || inner == "f64" {
                                    return Ok(Ty::ProbeVal(Box::new(Ty::Float {
                                        w: if inner == "f32" { 32 } else { 64 },
                                    })));
                                }
                            }
                        }
                    }
                }
                let (args, consts) = self.generic_args(seg, subst)?;
                match name.as_str() {
                    "Bits" => {
                        let n = consts.first().copied().ok_or_else(|| {
                            EmitError("Bits<N> needs a const width".into())
                        })?;
                        if !(1..=512).contains(&n) {
                            return err(format!("Bits<{n}> width out of range 1..=512"));
                        }
                        Ok(Ty::Bits { w: n as u32 })
                    }
                    // Const<T> (§1) lowers as its inner type: the
                    // value is an elaboration constant, folded
                    // wherever config values fold.
                    "Const" => Ok(one_arg(&name, args)?),
                    "Pending" => Ok(Ty::Pending(Box::new(one_arg(&name, args)?))),
                    // ProbeVal<T> (spec §1 probe payload):
                    // zero-width, excluded from the packed
                    // layout. generic_args above already
                    // resolved the inner type (a usize/float
                    // inner resolves to Usize/Float only under
                    // the sim model; the common u64/usize tag
                    // resolves fine and contributes no bits).
                    "ProbeVal" => Ok(Ty::ProbeVal(Box::new(one_arg(&name, args)?))),
                    "Next" => Ok(Ty::Next(Box::new(one_arg(&name, args)?))),
                    "Poison" => Ok(Ty::Poison(Box::new(one_arg(&name, args)?))),
                    "Option" => Ok(Ty::Option(Box::new(one_arg(&name, args)?))),
                    "PendingBatch" | "BatchDrain" => {
                        let cap = consts.first().copied().ok_or_else(|| {
                            EmitError("PendingBatch<T, N> needs a const capacity".into())
                        })?;
                        if cap < 0 {
                            return err("PendingBatch capacity must be >= 0");
                        }
                        let elem = Box::new(one_arg(&name, args)?);
                        if name == "BatchDrain" {
                            Ok(Ty::Drain(elem, cap as usize))
                        } else {
                            Ok(Ty::Batch(elem, cap as usize))
                        }
                    }
                    "Caller" => {
                        if args.len() != 2 {
                            return err("Caller<A, R> needs two type arguments");
                        }
                        let mut it = args.into_iter();
                        Ok(Ty::Caller(
                            Box::new(it.next().unwrap()),
                            Box::new(it.next().unwrap()),
                        ))
                    }
                    "Vec" => err(
                        "Vec<T> outside a frozen pending/caller field shape is not synthesizable storage (fixed-size rule); frozen Vec<Pending<T>> fields need field_lengths in EmitConfig",
                    ),
                    "Box" => err("Box<T> is excluded from the synth subset"),
                    _ => {
                        if let Some(alias) = self.world.aliases.get(&name) {
                            return self.resolve_type(alias, subst);
                        }
                        if let Some(sd) = self.world.structs.get(&name) {
                            if sd.component.is_some() {
                                return err(format!(
                                    "hierarchy: embedded component {name} by value is not lowerable (hold a CompHandle and use emit_design(); named hole)"
                                ));
                            }
                            let sub = self.def_subst(&sd.generics, args, consts, &name, subst)?;
                            let mut fields = Vec::new();
                            for f in &sd.fields {
                                fields.push((
                                    f.name.clone(),
                                    self.resolve_type(&f.ty, &sub)?,
                                ));
                            }
                            return Ok(Ty::Struct { name, fields });
                        }
                        if let Some(ed) = self.world.enums.get(&name) {
                            let sub = self.def_subst(&ed.generics, args, consts, &name, subst)?;
                            let mut variants = Vec::new();
                            for (vn, payload) in &ed.variants {
                                let mut ps = Vec::new();
                                for (_, pt) in payload {
                                    ps.push(self.resolve_type(pt, &sub)?);
                                }
                                variants.push((vn.clone(), ps));
                            }
                            return Ok(Ty::Enum { name, variants });
                        }
                        err(format!(
                            "unknown type `{name}`: supply its definition in the source files or a type_params specialization"
                        ))
                    }
                }
            }
            _ => err(format!(
                "unsupported type form `{}` in synth subset",
                ty.to_token_stream()
            )),
        }
    }

    fn def_subst(
        &self,
        generics: &syn::Generics,
        args: Vec<Ty>,
        consts: Vec<i64>,
        name: &str,
        subst: &Subst,
    ) -> Result<Subst, EmitError> {
        let (tparams, cparams) = generic_params(generics);
        // Declared generic defaults (`PacketBeat<T, P = ()>`):
        // a partially-applied type takes the default for the
        // omitted parameter.
        let type_defaults: std::collections::BTreeMap<String, Type> = generics
            .params
            .iter()
            .filter_map(|gp| match gp {
                syn::GenericParam::Type(t) => t
                    .default
                    .clone()
                    .map(|d| (t.ident.to_string(), d)),
                _ => None,
            })
            .collect();
        let const_defaults: std::collections::BTreeMap<String, Expr> = generics
            .params
            .iter()
            .filter_map(|gp| match gp {
                syn::GenericParam::Const(c) => c
                    .default
                    .clone()
                    .map(|d| (c.ident.to_string(), d)),
                _ => None,
            })
            .collect();
        let mut sub = Subst::default();
        if args.len() != tparams.len() {
            // Allow cfg-supplied specialization for missing params.
            for (i, p) in tparams.iter().enumerate() {
                if let Some(a) = args.get(i) {
                    sub.types.insert(p.clone(), a.clone());
                } else if !args.is_empty() && type_defaults.contains_key(p) {
                    let mut merged = subst.clone();
                    merged.types.extend(sub.types.clone());
                    merged.consts.extend(sub.consts.clone());
                    let t = self.resolve_type(&type_defaults[p], &merged)?;
                    sub.types.insert(p.clone(), t);
                } else if let Some(t) = subst.types.get(p) {
                    // Bare generic struct/enum name inside a
                    // specialized body (`CounterState { .. }`).
                    sub.types.insert(p.clone(), t.clone());
                } else if let Some(text) = self.cfg.type_params.get(p) {
                    let t: Type = syn::parse_str(text)
                        .map_err(|e| EmitError(format!("type_params[{p}] = `{text}`: {e}")))?;
                    sub.types
                        .insert(p.clone(), self.resolve_type(&t, &Subst::default())?);
                } else if let Some(d) = type_defaults.get(p) {
                    let mut merged = subst.clone();
                    merged.types.extend(sub.types.clone());
                    merged.consts.extend(sub.consts.clone());
                    let t = self.resolve_type(d, &merged)?;
                    sub.types.insert(p.clone(), t);
                } else {
                    return err(format!(
                        "type {name}: generic parameter {p} has no specialization (supply type_params)"
                    ));
                }
            }
        } else {
            for (p, a) in tparams.iter().zip(args) {
                sub.types.insert(p.clone(), a);
            }
        }
        for (i, p) in cparams.iter().enumerate() {
            if let Some(c) = consts.get(i) {
                sub.consts.insert(p.clone(), *c);
            } else if let Some(c) = subst.consts.get(p) {
                sub.consts.insert(p.clone(), *c);
            } else if let Some(c) = self.cfg.const_params.get(p) {
                sub.consts.insert(p.clone(), *c);
            } else if let Some(d) = const_defaults.get(p) {
                let mut merged = subst.clone();
                merged.types.extend(sub.types.clone());
                merged.consts.extend(sub.consts.clone());
                let v = self.const_eval(d, &merged).ok_or_else(|| {
                    EmitError(format!(
                        "type {name}: const generic {p} default is not elaboration-constant"
                    ))
                })?;
                sub.consts.insert(p.clone(), v as i64);
            } else {
                return err(format!(
                    "type {name}: const generic {p} has no specialization (supply const_params)"
                ));
            }
        }
        Ok(sub)
    }

    /// Component specialization substitution from EmitConfig.
    pub fn component_subst(&self, sd: &StructDef) -> Result<Subst, EmitError> {
        let (tparams, cparams) = generic_params(&sd.generics);
        let mut sub = Subst::default();
        for p in &tparams {
            let text = self.cfg.type_params.get(p).ok_or_else(|| {
                EmitError(format!(
                    "component {}: generic parameter {p} has no specialization (supply type_params, D6)",
                    sd.name
                ))
            })?;
            let t: Type = syn::parse_str(text)
                .map_err(|e| EmitError(format!("type_params[{p}] = `{text}`: {e}")))?;
            sub.types
                .insert(p.clone(), self.resolve_type(&t, &Subst::default())?);
        }
        for p in &cparams {
            let v = self.cfg.const_params.get(p).ok_or_else(|| {
                EmitError(format!(
                    "component {}: const generic {p} has no specialization (supply const_params, D6)",
                    sd.name
                ))
            })?;
            sub.consts.insert(p.clone(), *v);
        }
        // Extra cfg consts (e.g. lengths named like consts) are
        // visible to const evaluation too.
        for (k, v) in &self.cfg.const_params {
            sub.consts.entry(k.clone()).or_insert(*v);
        }
        Ok(sub)
    }
}

fn one_arg(name: &str, args: Vec<Ty>) -> Result<Ty, EmitError> {
    if args.len() == 1 {
        Ok(args.into_iter().next().unwrap())
    } else {
        err(format!("{name}<T> needs exactly one type argument"))
    }
}

// ============================ component model ============================

#[derive(Clone)]
pub enum Shape {
    State {
        ty: Ty,
        poison: bool,
        uninit: bool,
        default: Option<Expr>,
    },
    Pending {
        elem: Ty,
        len: usize,
        single: bool,
    },
    Batch {
        elem: Ty,
        cap: usize,
        /// Number of batches (`[PendingBatch<T, N>; M]` /
        /// `Vec<PendingBatch<T, N>>` frozen length; 1 if single).
        /// Version vars pack per-element counts/entries exactly as
        /// the pending-slot array packs valid/consumed/payload.
        len: usize,
        single: bool,
    },
    Next {
        elem: Ty,
        paired: Option<String>,
        /// Number of next cells (`[Next<T>; N]` / `Vec<Next<T>>`
        /// frozen length; 1 if single). Valid bits and values pack
        /// per element like a pending-slot array.
        len: usize,
        single: bool,
        /// `Vec<Next<T>>` form: CL pairing is array-only, so a
        /// `_next` Vec with a same-name state field is a mismatch
        /// error, never a pairing.
        vec_form: bool,
    },
    Caller {
        arg: Ty,
        ret: Ty,
        /// Caller-array length (1 for a scalar caller field).
        len: usize,
        single: bool,
    },
    Plain {
        ty: Ty,
        value: String,
    },
    /// Declared probe (probe layers): computed expr over
    /// settled field versions (read probe), `rw` storage
    /// target whose settled payload version is observed
    /// (force/release Q7; force emits no SV input), or
    /// stateful accumulator (`state`, written through
    /// `probe!(..)` in CL sim only). Policy per layer at
    /// emission; a stateful probe always strips — there is
    /// no SV storage to observe.
    Probe {
        ty: Ty,
        layer: String,
        expr: Option<Expr>,
        rw: bool,
        /// (target field, literal index) for `rw`.
        target: Option<(String, Option<usize>)>,
        state: bool,
    },
    /// Tier 2 ghost state: no SV storage, no ports, no
    /// emission of any kind; reads/writes in checked code
    /// refuse by name, `ghost!(..)` statements strip.
    Ghost {
        ty: Ty,
    },
}

#[derive(Clone)]
pub struct Field {
    pub name: String,
    pub class: FieldClass,
    pub vis: Option<Vis>,
    pub shape: Shape,
}

impl Field {
    pub fn is_batch(&self) -> bool {
        matches!(self.shape, Shape::Batch { .. })
    }
    /// Element count for array-shaped pending/batch/next fields.
    pub fn elem_len(&self) -> usize {
        match &self.shape {
            Shape::Pending { len, .. }
            | Shape::Batch { len, .. }
            | Shape::Next { len, .. }
            | Shape::Caller { len, .. } => *len,
            _ => 1,
        }
    }
    pub fn is_single(&self) -> bool {
        match &self.shape {
            Shape::Pending { single, .. }
            | Shape::Batch { single, .. }
            | Shape::Next { single, .. }
            | Shape::Caller { single, .. } => *single,
            _ => true,
        }
    }
}

pub struct CompModel<'w> {
    pub def: &'w StructDef,
    pub fields: Vec<Field>,
    pub callees: Vec<&'w MethodDef>,
    pub onces: Vec<&'w MethodDef>,
    pub commits: Vec<&'w MethodDef>,
    pub plains: Vec<&'w MethodDef>,
    pub subst: Subst,
}

impl<'w> CompModel<'w> {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name == name)
    }
}

/// Syntactic head of a type: last path segment name + generic args.
pub fn type_head(ty: &Type) -> Option<(String, Vec<Type>, Vec<Expr>)> {
    match ty {
        Type::Paren(p) => type_head(&p.elem),
        Type::Group(g) => type_head(&g.elem),
        Type::Path(p) => {
            let seg = p.path.segments.last()?;
            let mut tys = Vec::new();
            let mut consts = Vec::new();
            if let syn::PathArguments::AngleBracketed(ab) = &seg.arguments {
                for arg in &ab.args {
                    match arg {
                        syn::GenericArgument::Type(t) => tys.push(t.clone()),
                        syn::GenericArgument::Const(e) => consts.push(e.clone()),
                        _ => {}
                    }
                }
            }
            Some((seg.ident.to_string(), tys, consts))
        }
        _ => None,
    }
}

fn check_no_usize(ty: &Ty, what: &str) -> Result<(), EmitError> {
    if ty.contains_usize() {
        return err(format!(
            "{what}: usize/isize in storage/payload/ports is banned (D2, no width truth); use a sized integer or Bits<N>"
        ));
    }
    Ok(())
}

/// Parse `PendingBatch<T, N>` (syn puts a bare const ident `N` in
/// the type arguments): element type + capacity.
fn parse_batch_type(
    resolver: &Resolver,
    ty: &Type,
    subst: &Subst,
    field: &str,
) -> Result<Option<(Ty, usize)>, EmitError> {
    let (head, args, consts) = type_head(ty).unwrap_or_default();
    if head != "PendingBatch" {
        return Ok(None);
    }
    if !(args.len() == 1 && consts.len() == 1 || args.len() == 2 && consts.is_empty()) {
        return err(format!(
            "batch field {field}: type must be PendingBatch<T, N>"
        ));
    }
    let elem = resolver.resolve_type(&args[0], subst)?;
    check_no_usize(&elem, &format!("batch field {field}"))?;
    let cap_expr = if consts.len() == 1 {
        consts[0].clone()
    } else {
        match &args[1] {
            Type::Path(p) => Expr::Path(syn::ExprPath {
                attrs: Vec::new(),
                qself: None,
                path: p.path.clone(),
            }),
            _ => return err(format!("batch field {field}: capacity not constant")),
        }
    };
    let cap = resolver.const_eval(&cap_expr, subst).ok_or_else(|| {
        EmitError(format!("batch field {field}: capacity not constant"))
    })?;
    if cap < 0 {
        return err(format!("batch field {field}: capacity must be >= 0"));
    }
    Ok(Some((elem, cap as usize)))
}

/// Container form of a field type: element type, element count,
/// single flag, Vec flag. `[E; N]` and frozen `Vec<E>` (length from
/// `field_lengths`) are the array forms; anything else is single.
fn container_form(
    resolver: &Resolver,
    cfg: &EmitConfig,
    ty: &Type,
    subst: &Subst,
    field: &str,
    class: &str,
) -> Result<(Type, usize, bool, bool), EmitError> {
    if let Type::Array(a) = ty {
        let len = resolver.const_eval(&a.len, subst).ok_or_else(|| {
            EmitError(format!("{class} field {field}: array length not constant"))
        })?;
        if len < 0 {
            return err(format!(
                "{class} field {field}: array length must be >= 0"
            ));
        }
        // Zero-length batch/next (and pending-slot) arrays are
        // degenerate but sound: no registers/ports, whole-array
        // len/is_empty are 0/true, and any element access is a
        // bounds assertion (the CL index panic).
        return Ok(((*a.elem).clone(), len as usize, false, false));
    }
    let (head, args, _) = type_head(ty).unwrap_or_default();
    if head == "Vec" && args.len() == 1 {
        let len = cfg.field_lengths.get(field).copied().ok_or_else(|| {
            EmitError(format!(
                "{class} field {field}: frozen Vec needs field_lengths[\"{field}\"] in EmitConfig (elaboration length)"
            ))
        })?;
        // Frozen Vec length 0: same degenerate handling as a
        // zero-length array (above).
        return Ok((args[0].clone(), len, false, true));
    }
    Ok((ty.clone(), 1, true, false))
}

/// Exact-contract redirect for the simulation-model opt-in:
/// a float div/sqrt latency method whose (op, width, cycles,
/// throughput) matches the stdlib iterative unit exactly
/// (FpDivSqrt32CL 28 / FpDivSqrt64CL 57, multicycle) must go
/// through the autosynth substitution registry, which
/// registers that unit for the contract; the sim model is
/// only the fallback for contracts no stdlib unit meets.
/// The emitter does not fake an instantiation here.
fn check_exact_latency_contract(world: &World, component: &str) -> Result<(), EmitError> {
    for unit in world.latency_units_of(component) {
        if unit.pipelined {
            continue;
        }
        let (args, ret) = unit.arg_ret_types();
        let width = match (&args[..], &ret) {
            ([a, b], Some(r)) if is_float_ty(a, 64) && is_float_ty(b, 64) && is_float_ty(r, 64) => {
                Some(64)
            }
            ([a, b], Some(r)) if is_float_ty(a, 32) && is_float_ty(b, 32) && is_float_ty(r, 32) => {
                Some(32)
            }
            ([a], Some(r)) if is_float_ty(a, 64) && is_float_ty(r, 64) => Some(64),
            ([a], Some(r)) if is_float_ty(a, 32) && is_float_ty(r, 32) => Some(32),
            _ => None,
        };
        let Some(width) = width else { continue };
        let exact_cycles = if width == 64 { 57 } else { 28 };
        if unit.cycles != exact_cycles {
            continue;
        }
        // Body must be the plain div/sqrt of its parameters:
        // `a / b`, `a.sqrt()`, or `f64::sqrt(a)` (a trailing
        // return / parens allowed).
        let params: Vec<String> = unit
            .sig
            .inputs
            .iter()
            .filter_map(|i| match i {
                syn::FnArg::Typed(t) => match &*t.pat {
                    Pat::Ident(id) => Some(id.ident.to_string()),
                    _ => None,
                },
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        let is_param = |e: &Expr, idx: usize| -> bool {
            matches!(e, Expr::Path(p) if p.path.is_ident(&params[idx]))
        };
        let body_expr = match unit.block.stmts.as_slice() {
            [Stmt::Expr(e, _)] => Some(e),
            _ => None,
        };
        let op = body_expr.and_then(|e| {
            let e = match e {
                Expr::Return(r) => r.expr.as_deref()?,
                other => other,
            };
            let e = match e {
                Expr::Paren(p) => &*p.expr,
                Expr::Group(g) => &*g.expr,
                other => other,
            };
            match e {
                Expr::Binary(b)
                    if matches!(b.op, BinOp::Div(_))
                        && params.len() == 2
                        && is_param(&b.left, 0)
                        && is_param(&b.right, 1) =>
                {
                    Some("div")
                }
                Expr::MethodCall(mc)
                    if mc.method == "sqrt"
                        && mc.args.is_empty()
                        && params.len() == 1
                        && is_param(&mc.receiver, 0) =>
                {
                    Some("sqrt")
                }
                Expr::Call(c) if params.len() == 1 && c.args.len() == 1 => {
                    match &*c.func {
                        Expr::Path(p)
                            if p.path.segments.len() >= 2
                                && p.path.segments.last().is_some_and(|s| s.ident == "sqrt")
                                && is_param(&c.args[0], 0) =>
                        {
                            Some("sqrt")
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        });
        if let Some(op) = op {
            let unit_name = if width == 64 {
                "FpDivSqrt64CL"
            } else {
                "FpDivSqrt32CL"
            };
            return err(format!(
                "latency method {}: contract (f{width} {op}, {} cycles, multicycle) matches stdlib {unit_name} exactly; substitute it through the autosynth registry (exact-contract path) instead of EmitConfig::latency_sim_model, which is the NON-SYNTHESIZABLE fallback for contracts no stdlib unit meets",
                unit.name, unit.cycles
            ));
        }
    }
    Ok(())
}

fn is_float_ty(ty: &Type, width: u32) -> bool {
    match ty {
        Type::Path(p) => p
            .path
            .is_ident(if width == 32 { "f32" } else { "f64" }),
        Type::Paren(p) => is_float_ty(&p.elem, width),
        Type::Group(g) => is_float_ty(&g.elem, width),
        Type::Reference(r) => is_float_ty(&r.elem, width),
        _ => false,
    }
}

pub fn build_model<'w>(
    world: &'w World,
    cfg: &'w EmitConfig,
) -> Result<(CompModel<'w>, Resolver<'w>), EmitError> {
    let resolver = Resolver { world, cfg };
    let def = world.structs.get(&cfg.component).ok_or_else(|| {
        EmitError(format!(
            "component `{}` not found in supplied sources",
            cfg.component
        ))
    })?;
    match def.component {
        None => {
            return err(format!(
                "{} is not a #[cl_component] struct",
                cfg.component
            ))
        }
        Some(SynthClass::None) => {
            // Plain component with float #[latency] methods
            // under the simulation-model opt-in: the queue /
            // countdown / handshake emit exactly, the float
            // compute is real arithmetic at accept, and the
            // header flags the module NON-SYNTHESIZABLE. The
            // opt-in does not waive D1 for a plain component
            // without float latency.
            if !(cfg.latency_sim_model && world.has_float_latency(&cfg.component)) {
                let hint = if world.has_float_latency(&cfg.component) {
                    "; it declares float #[latency] methods, which emit a NON-SYNTHESIZABLE simulation model (same cycle contract/function) only under EmitConfig::latency_sim_model(true), or an exact-contract stdlib unit through the autosynth registry"
                } else {
                    ""
                };
                return err(format!(
                    "{} is not marked #[cl_component(synth)] or #[cl_component(blackbox)] (D1 opt-in); refusing to emit{hint}",
                    cfg.component
                ));
            }
        }
        _ => {}
    }
    if cfg.latency_sim_model {
        check_exact_latency_contract(world, &cfg.component)?;
    }
    let subst = resolver.component_subst(def)?;
    let mut fields: Vec<Field> = Vec::new();
    for fd in &def.fields {
        let shape = match fd.class {
            FieldClass::Pending => {
                // Pending<T> | [Pending<T>; N] | Vec<Pending<T>> |
                // PendingBatch<T, N> | [PendingBatch<T, N>; M] |
                // Vec<PendingBatch<T, N>>
                let (elem_ty, len, single, _vec) =
                    container_form(&resolver, cfg, &fd.ty, &subst, &fd.name, "pending")?;
                if let Some((elem, cap)) =
                    parse_batch_type(&resolver, &elem_ty, &subst, &fd.name)?
                {
                    Shape::Batch {
                        elem,
                        cap,
                        len,
                        single,
                    }
                } else {
                    let (head, args, _) = type_head(&elem_ty).unwrap_or_default();
                    if head == "Pending" && args.len() == 1 {
                        let elem = resolver.resolve_type(&args[0], &subst)?;
                        check_no_usize(&elem, &format!("pending field {}", fd.name))?;
                        Shape::Pending { elem, len, single }
                    } else {
                        return err(format!(
                            "pending field {}: type must be Pending<T>, [Pending<T>; N], Vec<Pending<T>>, PendingBatch<T, N>, [PendingBatch<T, N>; M], or Vec<PendingBatch<T, N>>",
                            fd.name
                        ));
                    }
                }
            }
            FieldClass::Next => {
                // Next<T> | [Next<T>; N] | Vec<Next<T>>
                let (elem_ty, len, single, vec_form) =
                    container_form(&resolver, cfg, &fd.ty, &subst, &fd.name, "next")?;
                let (head, args, _) = type_head(&elem_ty).unwrap_or_default();
                if head == "Next" && args.len() == 1 {
                    let elem = resolver.resolve_type(&args[0], &subst)?;
                    check_no_usize(&elem, &format!("next field {}", fd.name))?;
                    Shape::Next {
                        elem,
                        paired: None,
                        len,
                        single,
                        vec_form,
                    }
                } else {
                    return err(format!(
                        "next field {}: type must be Next<T>, [Next<T>; N], or Vec<Next<T>>",
                        fd.name
                    ));
                }
            }
            FieldClass::Caller => {
                // Caller<A, R> | [Caller<A, R>; N] |
                // Vec<Caller<A, R>> (frozen length from config).
                let (elem_ty, len, single) = if let Type::Array(a) = &fd.ty {
                    let len = resolver.const_eval(&a.len, &subst).ok_or_else(|| {
                        EmitError(format!(
                            "caller field {}: array length not constant",
                            fd.name
                        ))
                    })? as usize;
                    ((*a.elem).clone(), len, false)
                } else {
                    let (head, args, _) = type_head(&fd.ty).unwrap_or_default();
                    if head == "Vec" && args.len() == 1 {
                        let len = cfg
                            .field_lengths
                            .get(&fd.name)
                            .copied()
                            .ok_or_else(|| {
                                EmitError(format!(
                                    "caller field {}: frozen Vec<Caller<A, R>> needs field_lengths[\"{}\"] in EmitConfig (elaboration length)",
                                    fd.name, fd.name
                                ))
                            })?;
                        (args[0].clone(), len, false)
                    } else {
                        (fd.ty.clone(), 1, true)
                    }
                };
                let (head, args, _) = type_head(&elem_ty).unwrap_or_default();
                if head == "ContractCaller" && args.len() == 1 {
                    if len == 0 {
                        return err(format!(
                            "caller field {}: caller array length must be >= 1",
                            fd.name
                        ));
                    }
                    let (arg, ret) = resolver.contract_arg_ret(&args[0], &subst)?;
                    check_no_usize(&arg, &format!("caller field {} argument", fd.name))?;
                    check_no_usize(&ret, &format!("caller field {} return", fd.name))?;
                    Shape::Caller {
                        arg,
                        ret,
                        len,
                        single,
                    }
                } else if head == "Caller" && args.len() == 2 {
                    if len == 0 {
                        return err(format!(
                            "caller field {}: caller array length must be >= 1",
                            fd.name
                        ));
                    }
                    let arg = resolver.resolve_type(&args[0], &subst)?;
                    let ret = resolver.resolve_type(&args[1], &subst)?;
                    check_no_usize(&arg, &format!("caller field {} argument", fd.name))?;
                    check_no_usize(&ret, &format!("caller field {} return", fd.name))?;
                    Shape::Caller {
                        arg,
                        ret,
                        len,
                        single,
                    }
                } else {
                    return err(format!(
                        "caller field {}: type must be Caller<A, R>, ContractCaller<Marker>, or an array/Vec of either",
                        fd.name
                    ));
                }
            }
            FieldClass::State => {
                let ty = resolver.resolve_type(&fd.ty, &subst)?;
                check_no_usize(&ty, &format!("state field {}", fd.name))?;
                let poison = matches!(ty, Ty::Poison(_))
                    || matches!(&ty, Ty::Array(e, _) if matches!(**e, Ty::Poison(_)));
                if fd.default.is_none() && !fd.uninit && !poison {
                    return err(format!(
                        "state field {}: #[state] needs a default or uninit (reset value, D9)",
                        fd.name
                    ));
                }
                Shape::State {
                    ty,
                    poison,
                    uninit: fd.uninit || poison,
                    default: fd.default.clone(),
                }
            }
            FieldClass::Probe => {
                let pd = fd.probe.clone().ok_or_else(|| {
                    EmitError(format!(
                        "probe field {}: #[probe] requires layer + expr (or rw + target, or state + default)",
                        fd.name
                    ))
                })?;
                if pd.state && pd.default.is_none() {
                    return err(format!(
                        "probe field {}: #[probe(state, ...)] requires default = expr (stateful probe)",
                        fd.name
                    ));
                }
                let (head, args, _) = type_head(&fd.ty).unwrap_or_default();
                let want = if pd.state { "ProbeState" } else { "Probe" };
                if head != want || args.len() != 1 {
                    return err(format!(
                        "probe field {}: type must be {want}<T>",
                        fd.name
                    ));
                }
                let ty = resolver.resolve_type(&args[0], &subst)?;
                check_no_usize(&ty, &format!("probe field {}", fd.name))?;
                let target = match (&pd.target, pd.rw) {
                    (Some(t), true) => {
                        let (tname, tidx) = probe_target_place(t).ok_or_else(|| {
                            EmitError(format!(
                                "probe field {}: #[probe(rw, ...)] target must be self.<field> or self.<field>[<literal>] (probe force/release Q7)",
                                fd.name
                            ))
                        })?;
                        let tf = def
                            .fields
                            .iter()
                            .find(|g| g.name == tname)
                            .ok_or_else(|| {
                                EmitError(format!(
                                    "probe field {}: rw target `self.{tname}` names no field (probe force/release Q7)",
                                    fd.name
                                ))
                            })?;
                        match tf.class {
                            FieldClass::State
                            | FieldClass::Pending
                            | FieldClass::Next => {}
                            _ => {
                                return err(format!(
                                    "probe field {}: rw target `self.{tname}` is not #[state]/#[pending]/#[next] storage (probe force/release Q7)",
                                    fd.name
                                ))
                            }
                        }
                        Some((tname, tidx))
                    }
                    _ => None,
                };
                Shape::Probe {
                    ty,
                    layer: pd.layer,
                    expr: pd.expr,
                    rw: pd.rw,
                    target,
                    state: pd.state,
                }
            }
            FieldClass::Ghost => {
                let ty = resolver.resolve_type(&fd.ty, &subst)?;
                Shape::Ghost { ty }
            }
            FieldClass::Plain => {
                // Hierarchy check first for a precise P2 message.
                let (head, _, _) = type_head(&fd.ty).unwrap_or_default();
                if head == "CompHandle" {
                    return err(format!(
                        "hierarchy: plain field {} holds a subcomponent handle — single-component emit() cannot lower it; use emit_design() for hierarchy (P2)",
                        fd.name
                    ));
                }
                let ty = resolver.resolve_type(&fd.ty, &subst)?;
                check_no_usize(&ty, &format!("config field {}", fd.name))?;
                let value = cfg.config_values.get(&fd.name).cloned().ok_or_else(|| {
                    EmitError(format!(
                        "config field {}: plain fields are specialized per instance (D6); supply config_values[\"{}\"]",
                        fd.name, fd.name
                    ))
                })?;
                Shape::Plain { ty, value }
            }
        };
        fields.push(Field {
            name: fd.name.clone(),
            class: fd.class,
            vis: fd.vis,
            shape,
        });
    }
    // Next pairing by name and shape (CL §1): `x_next: Next<T>`
    // pairs with state `x: T`; `x_next: [Next<T>; N]` pairs
    // elementwise with state `x: [T; N]`. A same-name state field
    // with a mismatched shape (including a Vec next form, which CL
    // never pairs) is an error, never silent non-pairing.
    for i in 0..fields.len() {
        let (elem, len, single, vec_form) = match &fields[i].shape {
            Shape::Next {
                elem,
                len,
                single,
                vec_form,
                ..
            } => (elem.clone(), *len, *single, *vec_form),
            _ => continue,
        };
        if let Some(base) = fields[i].name.strip_suffix("_next") {
            let want = if single {
                elem.clone()
            } else {
                Ty::Array(Box::new(elem.clone()), len)
            };
            let paired = if vec_form {
                None
            } else {
                fields.iter().find(|f| {
                    f.name == base
                        && matches!(&f.shape, Shape::State { ty, .. } if *ty == want)
                })
            };
            if let Some(p) = paired {
                let pname = p.name.clone();
                if let Shape::Next { paired, .. } = &mut fields[i].shape {
                    *paired = Some(pname);
                }
            } else if fields.iter().any(|f| f.name == base) {
                return err(format!(
                    "next field {}: paired state field {base} exists with mismatched type (elaboration error in CL, never silent non-pairing)",
                    fields[i].name
                ));
            }
        }
    }
    let methods = world.methods_of(&cfg.component);
    let mut callees = Vec::new();
    let mut onces = Vec::new();
    let mut commits = Vec::new();
    let mut plains = Vec::new();
    for m in methods {
        match m.kind {
            MethodKind::Callee { .. } => callees.push(m),
            MethodKind::Once => onces.push(m),
            MethodKind::Commit => commits.push(m),
            MethodKind::Plain => {
                if m.name != "construct" {
                    plains.push(m)
                }
            }
            MethodKind::Latency { .. } => {
                return err(format!(
                    "latency method {} reached lowering unexpanded (internal: World::expand_latency)",
                    m.name
                ))
            }
        }
    }
    Ok((
        CompModel {
            def,
            fields,
            callees,
            onces,
            commits,
            plains,
            subst,
        },
        resolver,
    ))
}

// ============================ summary scan ============================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ops {
    pub set: bool,
    pub consume: bool,
    pub peek: bool,
    pub valid_test: bool,
    pub consumed_test: bool,
    pub payload_write: bool,
    pub push: bool,
    pub drain: bool,
    pub len_test: bool,
    pub entry_read: bool,
    pub next_set: bool,
    pub next_read: bool,
    pub next_take: bool,
    pub state_read: bool,
    pub state_write: bool,
    pub caller_call: bool,
}

impl Ops {
    pub fn merge(&mut self, o: &Ops) {
        self.set |= o.set;
        self.consume |= o.consume;
        self.peek |= o.peek;
        self.valid_test |= o.valid_test;
        self.consumed_test |= o.consumed_test;
        self.payload_write |= o.payload_write;
        self.push |= o.push;
        self.drain |= o.drain;
        self.len_test |= o.len_test;
        self.entry_read |= o.entry_read;
        self.next_set |= o.next_set;
        self.next_read |= o.next_read;
        self.next_take |= o.next_take;
        self.state_read |= o.state_read;
        self.state_write |= o.state_write;
        self.caller_call |= o.caller_call;
    }
    pub fn touches_pending(&self) -> bool {
        self.set
            || self.consume
            || self.peek
            || self.valid_test
            || self.consumed_test
            || self.payload_write
            || self.push
            || self.drain
            || self.len_test
            || self.entry_read
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ElemKind {
    Whole,
    Lit(usize),
    Family,
}

/// One set/push/free operation in scan order, for derived-rdy
/// computation. Mirrors the CL derivation (`ratchet-derive`
/// `op_seq`): `top` marks a top-level statement position (direct
/// statement / let initializer / for-loop header, through
/// parens), which is the dominance approximation §3 uses for
/// consume-before-set and drain-separated batch segments.
/// `group` separates the action body (0) from each inlined
/// `&mut`-helper / plain-method expansion: CL charges a helper's
/// pushes and consume-before-set through its descriptor as an
/// independent conjunct, so a free inside a helper never frees a
/// set in the caller and vice versa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqOp {
    Set,
    Push,
    Drain,
    TryConsume,
    Consume,
}

#[derive(Clone, Debug)]
pub struct SeqEntry {
    pub field: String,
    pub elem: ElemKind,
    pub op: SeqOp,
    pub top: bool,
    pub group: usize,
}

/// Touch kinds for observable-pair ambiguity (§5), mirroring CL
/// `OpKind`: set/push, payload write, consume/drain, and the read
/// kinds. Recorded per element so distinct array elements do not
/// falsely alias (CL SlotKey overlaps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchKind {
    Set,
    Payload,
    Consume,
    ValidTest,
    Peek,
    ConsumedTest,
    ControlTest,
}

#[derive(Clone, Debug, Default)]
pub struct BodySummary {
    pub ops: BTreeMap<String, Ops>,
    /// Set-write elements per field (derived rdy).
    pub set_elems: BTreeMap<String, Vec<ElemKind>>,
    pub op_seq: Vec<SeqEntry>,
    /// `valid()` tests per field/element (guard-implies-valid
    /// consume-before-set, §3).
    pub valid_elems: Vec<(String, ElemKind)>,
    pub touches: Vec<(String, ElemKind, TouchKind)>,
    pub next_group: usize,
}

impl BodySummary {
    fn op(&mut self, field: &str) -> &mut Ops {
        self.ops.entry(field.to_string()).or_default()
    }
    pub fn merge(&mut self, o: &BodySummary) {
        for (f, ops) in &o.ops {
            self.op(f).merge(ops);
        }
        for (f, es) in &o.set_elems {
            self.set_elems
                .entry(f.clone())
                .or_default()
                .extend(es.iter().copied());
        }
        self.op_seq.extend(o.op_seq.iter().cloned());
        self.valid_elems.extend(o.valid_elems.iter().cloned());
        self.touches.extend(o.touches.iter().cloned());
        self.next_group = self.next_group.max(o.next_group);
    }
    /// Merge an inlined helper/plain-method body: its op_seq gets
    /// fresh group ids so derived-rdy treats it as the independent
    /// descriptor conjunct CL computes (see SeqEntry).
    pub fn merge_expansion(&mut self, o: &BodySummary) {
        for (f, ops) in &o.ops {
            self.op(f).merge(ops);
        }
        for (f, es) in &o.set_elems {
            self.set_elems
                .entry(f.clone())
                .or_default()
                .extend(es.iter().copied());
        }
        self.valid_elems.extend(o.valid_elems.iter().cloned());
        self.touches.extend(o.touches.iter().cloned());
        let base = self.next_group + 1;
        for e in &o.op_seq {
            let mut e = e.clone();
            e.group += base;
            self.op_seq.push(e);
        }
        self.next_group = base + o.next_group;
    }
    pub fn record(&mut self, field: &str, elem: ElemKind, op: SeqOp, top: bool) {
        self.op_seq.push(SeqEntry {
            field: field.to_string(),
            elem,
            op,
            top,
            group: 0,
        });
    }
}

/// Field reference at the head of an expression: `self.f`,
/// `self.f[idx]`, or a helper `&mut` parameter alias.
fn field_ref(
    e: &Expr,
    aliases: &HashMap<String, (String, ElemKind)>,
    family_param: Option<&str>,
) -> Option<(String, ElemKind)> {
    match e {
        Expr::Field(f) => {
            if let Expr::Path(p) = &*f.base {
                if p.path.is_ident("self") {
                    if let syn::Member::Named(id) = &f.member {
                        return Some((id.to_string(), ElemKind::Whole));
                    }
                }
            }
            None
        }
        Expr::Index(ix) => {
            // `batches[i][j]`: the element is i, j is the entry.
            if let Expr::Index(_) = &*ix.expr {
                return field_ref(&ix.expr, aliases, family_param);
            }
            let (field, _) = field_ref(&ix.expr, aliases, family_param)?;
            let elem = match &*ix.index {
                Expr::Lit(l) => match &l.lit {
                    syn::Lit::Int(i) => parse_int_lit(i)
                        .map(|v| ElemKind::Lit(v as usize))
                        .unwrap_or(ElemKind::Whole),
                    _ => ElemKind::Whole,
                },
                Expr::Path(p) => {
                    if let Some(fp) = family_param {
                        if p.path.is_ident(fp) {
                            ElemKind::Family
                        } else {
                            ElemKind::Whole
                        }
                    } else {
                        ElemKind::Whole
                    }
                }
                Expr::Binary(b) => {
                    // slots[D - 1] style: widen (conservative).
                    let _ = b;
                    ElemKind::Whole
                }
                _ => ElemKind::Whole,
            };
            Some((field, elem))
        }
        Expr::Path(p) => {
            if p.path.segments.len() == 1 {
                let name = p.path.segments[0].ident.to_string();
                if let Some((field, elem)) = aliases.get(&name) {
                    return Some((field.clone(), *elem));
                }
            }
            None
        }
        Expr::Paren(p) => field_ref(&p.expr, aliases, family_param),
        Expr::Group(g) => field_ref(&g.expr, aliases, family_param),
        Expr::Reference(r) => field_ref(&r.expr, aliases, family_param),
        _ => None,
    }
}

/// Alias map for a helper/plain-method expansion: only a
/// reference parameter aliases the field its argument names.
/// A by-value parameter is a copy, so a helper local/parameter
/// that happens to share a field's name (`q: Bits<Q>` in the
/// quire helpers, with a local `q` written inside) must not
/// inherit the caller's alias map. Non-ident patterns keep
/// their position so later parameters do not shift onto the
/// wrong argument; the `&self` receiver is not an argument.
fn sub_aliases(
    sig: &syn::Signature,
    args: &syn::punctuated::Punctuated<Expr, syn::token::Comma>,
    aliases: &HashMap<String, (String, ElemKind)>,
    family_param: Option<&str>,
) -> HashMap<String, (String, ElemKind)> {
    let mut out: HashMap<String, (String, ElemKind)> = HashMap::new();
    let params: Vec<Option<(String, bool)>> = sig
        .inputs
        .iter()
        .filter_map(|i| match i {
            syn::FnArg::Typed(t) => Some(match &*t.pat {
                Pat::Ident(id) => Some((
                    id.ident.to_string(),
                    matches!(&*t.ty, Type::Reference(_)),
                )),
                _ => None,
            }),
            syn::FnArg::Receiver(_) => None,
        })
        .collect();
    for (param, arg) in params.iter().zip(args.iter()) {
        if let Some((param, true)) = param {
            if let Some((field, elem)) = field_ref(arg, aliases, family_param) {
                out.insert(param.clone(), (field, elem));
            }
        }
    }
    out
}

pub struct Scanner<'w> {
    pub world: &'w World,
    pub comp_name: String,
    pub depth: usize,
}

impl<'w> Scanner<'w> {
    pub fn scan_block(
        &self,
        block: &syn::Block,
        aliases: &HashMap<String, (String, ElemKind)>,
        family_param: Option<&str>,
    ) -> BodySummary {
        self.scan_block_top(block, aliases, family_param, true)
    }

    fn scan_block_top(
        &self,
        block: &syn::Block,
        aliases: &HashMap<String, (String, ElemKind)>,
        family_param: Option<&str>,
        top: bool,
    ) -> BodySummary {
        let mut sum = BodySummary::default();
        for stmt in &block.stmts {
            self.scan_stmt(stmt, aliases, family_param, top, &mut sum);
        }
        sum
    }

    fn scan_stmt(
        &self,
        stmt: &Stmt,
        aliases: &HashMap<String, (String, ElemKind)>,
        family_param: Option<&str>,
        top: bool,
        sum: &mut BodySummary,
    ) {
        match stmt {
            Stmt::Expr(e, _) => self.scan_expr(e, aliases, family_param, top, sum),
            Stmt::Local(l) => {
                if let Some(init) = &l.init {
                    self.scan_expr(&init.expr, aliases, family_param, top, sum);
                    if let Some((_, diverge)) = &init.diverge {
                        self.scan_expr(diverge, aliases, family_param, false, sum);
                    }
                }
            }
            Stmt::Macro(m) => {
                // ghost!/probe! updates are sinks: no schedule
                // touches, RHS reads charge nothing.
                let name = m
                    .mac
                    .path
                    .segments
                    .last()
                    .map(|seg| seg.ident.to_string())
                    .unwrap_or_default();
                if name != "ghost" && name != "probe" {
                    if let Ok(e) = syn::parse2::<Expr>(m.mac.tokens.clone()) {
                        self.scan_expr(&e, aliases, family_param, false, sum);
                    }
                }
            }
            Stmt::Item(_) => {}
        }
    }

    pub fn scan_expr(
        &self,
        e: &Expr,
        aliases: &HashMap<String, (String, ElemKind)>,
        family_param: Option<&str>,
        top: bool,
        sum: &mut BodySummary,
    ) {
        match e {
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                if let Some((field, elem)) = field_ref(&mc.receiver, aliases, family_param) {
                    // Element-only method on a whole batch/next
                    // array field (self.batches.drain()): no
                    // summary charge — lowering rejects it by
                    // name, and charging e.g. a Whole drain
                    // would trip the unique-consumer schedule
                    // check first with the wrong message.
                    let whole_array_elem_method =
                        matches!(&*mc.receiver, Expr::Field(_))
                            && matches!(
                                method.as_str(),
                                "push" | "drain" | "clear" | "set"
                                    | "consume" | "try_consume" | "peek"
                                    | "peek_mut" | "valid" | "consumed"
                                    | "take"
                            )
                            && self
                                .world
                                .structs
                                .get(&self.comp_name)
                                .and_then(|sd| {
                                    sd.fields
                                        .iter()
                                        .find(|fd| fd.name == field)
                                })
                                .is_some_and(|fd| {
                                    matches!(
                                        &fd.ty,
                                        Type::Array(_)
                                    ) || matches!(
                                        &fd.ty,
                                        Type::Path(p)
                                            if p.path
                                                .segments
                                                .last()
                                                .is_some_and(|seg| {
                                                    seg.ident == "Vec"
                                                })
                                    )
                                });
                    if whole_array_elem_method {
                        for a in &mc.args {
                            self.scan_expr(a, aliases, family_param, false, sum);
                        }
                        return;
                    }
                    let ops = sum.op(&field);
                    match method.as_str() {
                        "set" => {
                            // Pending/Next/Poison set; class resolved
                            // by caller against field table.
                            ops.set = true;
                            ops.next_set = true;
                            sum.set_elems.entry(field.clone()).or_default().push(elem);
                            sum.record(&field, elem, SeqOp::Set, top);
                            sum.touches.push((field.clone(), elem, TouchKind::Set));
                        }
                        "consume" => {
                            ops.consume = true;
                            sum.record(&field, elem, SeqOp::Consume, top);
                            sum.touches
                                .push((field.clone(), elem, TouchKind::Consume));
                        }
                        "try_consume" => {
                            ops.consume = true;
                            sum.record(&field, elem, SeqOp::TryConsume, top);
                            sum.touches
                                .push((field.clone(), elem, TouchKind::Consume));
                        }
                        "peek" => {
                            ops.peek = true;
                            ops.next_read = true;
                            sum.touches.push((field.clone(), elem, TouchKind::Peek));
                        }
                        "peek_mut" => {
                            ops.payload_write = true;
                            sum.touches
                                .push((field.clone(), elem, TouchKind::Payload));
                        }
                        "valid" => {
                            ops.valid_test = true;
                            ops.next_read = true;
                            sum.valid_elems.push((field.clone(), elem));
                            sum.touches
                                .push((field.clone(), elem, TouchKind::ValidTest));
                        }
                        "consumed" => {
                            ops.consumed_test = true;
                            sum.touches
                                .push((field.clone(), elem, TouchKind::ConsumedTest));
                        }
                        "push" => {
                            ops.push = true;
                            ops.set = true;
                            sum.set_elems.entry(field.clone()).or_default().push(elem);
                            sum.record(&field, elem, SeqOp::Push, top);
                            sum.touches.push((field.clone(), elem, TouchKind::Set));
                        }
                        "drain" | "clear" => {
                            ops.drain = true;
                            ops.consume = true;
                            sum.record(&field, elem, SeqOp::Drain, top);
                            sum.touches
                                .push((field.clone(), elem, TouchKind::Consume));
                        }
                        "len" | "is_empty" | "is_full" | "capacity" => {
                            ops.len_test = true;
                            sum.touches
                                .push((field.clone(), elem, TouchKind::ControlTest));
                        }
                        // Whole-array batch/next reads charge the
                        // same entry read as an element iter:
                        // first/last/get/into_iter/map snapshot
                        // every element (P5).
                        "as_slice" | "iter" | "into_iter" | "first" | "last"
                        | "get" | "map" => {
                            ops.entry_read = true;
                            ops.peek = true;
                            ops.next_read = true;
                            sum.touches.push((field.clone(), elem, TouchKind::Peek));
                        }
                        "take" => {
                            ops.next_take = true;
                            ops.consume = true;
                        }
                        "is_init" => ops.state_read = true,
                        "call" | "try_call" | "rdy" => ops.caller_call = true,
                        _ => {}
                    }
                    for a in &mc.args {
                        self.scan_expr(a, aliases, family_param, false, sum);
                    }
                    return;
                }
                // self.plain_method(...) expansion.
                if let Expr::Path(p) = &*mc.receiver {
                    if p.path.is_ident("self") && self.depth < 16 {
                        if let Some(m) = self
                            .world
                            .methods_of(&self.comp_name)
                            .into_iter()
                            .find(|m| m.name == method && matches!(m.kind, MethodKind::Plain))
                        {
                            let sub = Scanner {
                                world: self.world,
                                comp_name: self.comp_name.clone(),
                                depth: self.depth + 1,
                            };
                            let sub_aliases =
                                sub_aliases(&m.sig, &mc.args, aliases, family_param);
                            let s = sub.scan_block(&m.block, &sub_aliases, family_param);
                            sum.merge_expansion(&s);
                        }
                    }
                }
                self.scan_expr(&mc.receiver, aliases, family_param, false, sum);
                for a in &mc.args {
                    self.scan_expr(a, aliases, family_param, false, sum);
                }
            }
            Expr::Call(c) => {
                // Helper call: expand with &mut field alias mapping.
                if let Expr::Path(p) = &*c.func {
                    let qual = path_string(&p.path);
                    if self.depth < 16 {
                        if let Some(f) = self.world.find_fn(&qual) {
                            let sub_aliases =
                                sub_aliases(&f.sig, &c.args, aliases, family_param);
                            let sub = Scanner {
                                world: self.world,
                                comp_name: self.comp_name.clone(),
                                depth: self.depth + 1,
                            };
                            let s = sub.scan_block(&f.block, &sub_aliases, None);
                            sum.merge_expansion(&s);
                            for a in &c.args {
                                self.scan_expr(a, aliases, family_param, false, sum);
                            }
                            return;
                        }
                    }
                }
                self.scan_expr(&c.func, aliases, family_param, false, sum);
                for a in &c.args {
                    self.scan_expr(a, aliases, family_param, false, sum);
                }
            }
            Expr::Assign(a) => {
                if let Some((field, elem)) = field_ref(&a.left, aliases, family_param) {
                    let ops = sum.op(&field);
                    ops.set = true;
                    ops.next_set = true;
                    ops.state_write = true;
                    sum.set_elems.entry(field.clone()).or_default().push(elem);
                    sum.record(&field, elem, SeqOp::Set, top);
                    sum.touches.push((field.clone(), elem, TouchKind::Set));
                } else {
                    self.scan_expr(&a.left, aliases, family_param, false, sum);
                }
                self.scan_expr(&a.right, aliases, family_param, false, sum);
            }
            Expr::Binary(b) => {
                // Compound assignment to a field: state write.
                if matches!(
                    b.op,
                    BinOp::AddAssign(_)
                        | BinOp::SubAssign(_)
                        | BinOp::MulAssign(_)
                        | BinOp::DivAssign(_)
                        | BinOp::RemAssign(_)
                        | BinOp::BitAndAssign(_)
                        | BinOp::BitOrAssign(_)
                        | BinOp::BitXorAssign(_)
                        | BinOp::ShlAssign(_)
                        | BinOp::ShrAssign(_)
                ) {
                    if let Some((field, _)) = field_ref(&b.left, aliases, family_param) {
                        let ops = sum.op(&field);
                        ops.state_write = true;
                        ops.state_read = true;
                    }
                }
                self.scan_expr(&b.left, aliases, family_param, false, sum);
                self.scan_expr(&b.right, aliases, family_param, false, sum);
            }
            Expr::Field(f) => {
                if let Some((field, elem)) = field_ref(e, aliases, family_param) {
                    // A bare field value snapshots the whole
                    // field (batch/next array included, P5), so
                    // charge the payload read, not only a state
                    // read; class_filter drops the inapplicable
                    // charges per field class.
                    let ops = sum.op(&field);
                    ops.state_read = true;
                    ops.entry_read = true;
                    ops.peek = true;
                    ops.next_read = true;
                    sum.touches.push((field, elem, TouchKind::Peek));
                } else {
                    self.scan_expr(&f.base, aliases, family_param, false, sum);
                }
            }
            Expr::Index(ix) => {
                if let Some((field, elem)) = field_ref(e, aliases, family_param) {
                    let ops = sum.op(&field);
                    ops.entry_read = true;
                    ops.state_read = true;
                    sum.touches.push((field.clone(), elem, TouchKind::Peek));
                } else {
                    self.scan_expr(&ix.expr, aliases, family_param, false, sum);
                }
                self.scan_expr(&ix.index, aliases, family_param, false, sum);
            }
            Expr::If(i) => {
                self.scan_expr(&i.cond, aliases, family_param, false, sum);
                let s = self.scan_block_top(&i.then_branch, aliases, family_param, false);
                sum.merge(&s);
                if let Some((_, els)) = &i.else_branch {
                    self.scan_expr(els, aliases, family_param, false, sum);
                }
            }
            Expr::Match(m) => {
                self.scan_expr(&m.expr, aliases, family_param, false, sum);
                for arm in &m.arms {
                    if let Some((_, g)) = &arm.guard {
                        self.scan_expr(g, aliases, family_param, false, sum);
                    }
                    self.scan_expr(&arm.body, aliases, family_param, false, sum);
                }
            }
            Expr::Block(b) => {
                let s = self.scan_block_top(&b.block, aliases, family_param, false);
                sum.merge(&s);
            }
            Expr::While(w) => {
                self.scan_expr(&w.cond, aliases, family_param, false, sum);
                let s = self.scan_block_top(&w.body, aliases, family_param, false);
                sum.merge(&s);
            }
            Expr::ForLoop(fl) => {
                self.scan_expr(&fl.expr, aliases, family_param, top, sum);
                let s = self.scan_block_top(&fl.body, aliases, family_param, false);
                sum.merge(&s);
            }
            Expr::Loop(l) => {
                let s = self.scan_block_top(&l.body, aliases, family_param, false);
                sum.merge(&s);
            }
            Expr::Return(r) => {
                if let Some(e) = &r.expr {
                    self.scan_expr(e, aliases, family_param, false, sum);
                }
            }
            Expr::Unary(u) => self.scan_expr(&u.expr, aliases, family_param, false, sum),
            Expr::Cast(c) => self.scan_expr(&c.expr, aliases, family_param, false, sum),
            Expr::Paren(p) => self.scan_expr(&p.expr, aliases, family_param, top, sum),
            Expr::Group(g) => self.scan_expr(&g.expr, aliases, family_param, top, sum),
            Expr::Reference(r) => self.scan_expr(&r.expr, aliases, family_param, false, sum),
            Expr::Tuple(t) => {
                for e in &t.elems {
                    self.scan_expr(e, aliases, family_param, false, sum);
                }
            }
            Expr::Array(a) => {
                for e in &a.elems {
                    self.scan_expr(e, aliases, family_param, false, sum);
                }
            }
            Expr::Repeat(r) => {
                self.scan_expr(&r.expr, aliases, family_param, false, sum);
                self.scan_expr(&r.len, aliases, family_param, false, sum);
            }
            Expr::Struct(s) => {
                for f in &s.fields {
                    self.scan_expr(&f.expr, aliases, family_param, false, sum);
                }
                if let Some(rest) = &s.rest {
                    self.scan_expr(rest, aliases, family_param, false, sum);
                }
            }
            Expr::Macro(m) => {
                // assert!(try_call(..)...) etc: scan first arg expr.
                if let Ok(args) =
                    syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                        .parse2(m.mac.tokens.clone())
                {
                    for a in &args {
                        self.scan_expr(a, aliases, family_param, false, sum);
                    }
                }
            }
            Expr::Try(t) => self.scan_expr(&t.expr, aliases, family_param, false, sum),
            Expr::Let(l) => self.scan_expr(&l.expr, aliases, family_param, false, sum),
            // Iterator-adapter closures are walked like CL walks
            // them: field reads inside a closure charge the
            // summary (adapter lowering rejects field mutation /
            // caller calls inside a closure by name, so no
            // set/push op_seq entry can hide here).
            Expr::Closure(c) => self.scan_expr(&c.body, aliases, family_param, false, sum),
            _ => {}
        }
    }
}


/// Restrict a summary's ops to the field's actual class (the scan
/// charges `set` to pending/next/state alike; class decides).
pub fn class_filter(sum: &mut BodySummary, model: &CompModel) {
    for (name, ops) in sum.ops.iter_mut() {
        match model.field(name).map(|f| f.class) {
            Some(FieldClass::Pending) => {
                ops.next_set = false;
                ops.next_read = false;
                ops.next_take = false;
                ops.state_read = false;
                ops.state_write = false;
                if model.field(name).map(|f| f.is_batch()).unwrap_or(false) {
                    // push already charges set; drain charges consume.
                } else {
                    ops.push = false;
                    ops.drain = false;
                    ops.len_test = false;
                    ops.entry_read = false;
                }
            }
            Some(FieldClass::Next) => {
                let set = ops.set;
                let read = ops.peek || ops.valid_test;
                let take = ops.next_take;
                *ops = Ops {
                    next_set: set,
                    next_read: read,
                    next_take: take,
                    ..Default::default()
                };
            }
            Some(FieldClass::Probe) | Some(FieldClass::Ghost) => {
                // Probe/ghost touches in a body are rejected at
                // lowering by name (ghost!(..) strips);
                // summaries carry nothing for them.
                *ops = Ops::default();
            }
            Some(FieldClass::State) => {
                let read = ops.state_read || ops.peek || ops.valid_test;
                let write = ops.state_write || ops.set;
                *ops = Ops {
                    state_read: read,
                    state_write: write,
                    ..Default::default()
                };
            }
            Some(FieldClass::Caller) => {
                let call = ops.caller_call;
                *ops = Ops {
                    caller_call: call,
                    ..Default::default()
                };
            }
            Some(FieldClass::Plain) => {
                *ops = Ops {
                    state_read: true,
                    ..Default::default()
                };
            }
            None => {
                *ops = Ops::default();
            }
        }
    }
    sum.ops.retain(|_, o| *o != Ops::default());
}

// ============================ emitter state ============================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Once,
    Commit,
    /// The initial COMMIT re-lowered over reset inputs (state
    /// defaults, empty slots/batches, invalid next fields): CL
    /// runs COMMIT before the first ONCE, so the async-reset
    /// values are the commit transform of the defaults, computed
    /// by this third combinational block into `*_rd` wires.
    ResetCommit,
}

#[derive(Clone, Debug)]
pub struct Value {
    pub expr: String,
    pub ty: Ty,
}

impl Value {
    pub fn new(expr: impl Into<String>, ty: Ty) -> Self {
        Value {
            expr: expr.into(),
            ty,
        }
    }
    pub fn width(&self) -> u32 {
        self.ty.width()
    }
    pub fn bool_lit(b: bool) -> Value {
        Value::new(if b { "1'b1" } else { "1'b0" }, Ty::Bool)
    }
}

/// Builder state for an iterator-adapter result snapshot.
pub struct SeqOut {
    pub elem: Ty,
    pub cap: usize,
    pub cw: u32,
    pub count_var: String,
    pub entries_var: Option<String>,
    pub result: Value,
}

/// A prepared iterator-adapter closure: purity-checked, with
/// `move` capture copies materialized once.
pub struct ClosureCtx {
    pub closure: syn::ExprClosure,
    pub has_return: bool,
    pub assigned_roots: Vec<String>,
    pub move_copies: HashMap<String, Local>,
}

pub struct ClosureCheck {
    pub has_return: bool,
    pub assigned_roots: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Local {
    pub sv: String,
    pub ty: Ty,
}

#[derive(Clone, Debug)]
pub enum Alias {
    /// `&mut self.field` (optional element index value).
    Field(String, Option<Value>),
    /// `&mut local`.
    Local(String),
}

#[derive(Clone)]
pub struct Env {
    pub locals: HashMap<String, Local>,
    pub aliases: HashMap<String, Alias>,
    pub const_locals: HashMap<String, i128>,
    /// Names in `const_locals` whose value is sound for
    /// substitution/folding at this program point: bound
    /// unconditionally (cond_depth == 0) from a sound-constant
    /// initializer, or a helper parameter bound to a sound
    /// constant argument. `const_locals` alone also carries
    /// branch-local bindings used only for unroll-bound
    /// derivation, which must never fold a read.
    pub const_sound: HashSet<String>,
    /// Data-dependent guard nesting (if/match branch,
    /// short-circuit RHS, guarded loop iteration, post-return
    /// guard). Constant bindings made under a guard are not
    /// sound after it.
    pub cond_depth: usize,
    /// Saved (const_locals, const_sound) at each conditional
    /// scope entry; merged on exit so branch-local constants
    /// fold inside the branch but never leak past it, and an
    /// outer constant assigned in a branch is invalidated.
    pub const_stack: Vec<(HashMap<String, i128>, HashSet<String>)>,
    /// Upper bounds on locals from early-return guards
    /// (`if i > 64 { return .. }` bounds i <= 64 afterwards),
    /// for while-unroll bound derivation only.
    pub upper_bounds: HashMap<String, i128>,
    pub return_var: Option<(String, Ty)>,
    /// Constant return tracking: None = no return seen,
    /// Some(None) = non-constant/differing return,
    /// Some(Some(v)) = every return so far is sound const v.
    pub return_const: Option<Option<i128>>,
    /// Unique id of the enclosing action/helper invocation.
    pub inline_id: u64,
    pub done_flag: Option<String>,
    /// (break flag, continue flag) per enclosing loop.
    pub loop_flags: Vec<(String, String)>,
    pub body_id: String,
    pub action: String,
    pub family_idx: Option<usize>,
    pub assert_gate: Option<String>,
    pub subst: Subst,
    /// Type context for `Self::Variant` / `Self::helper`.
    pub self_type: Option<String>,
}

impl Env {
    pub fn new(body_id: &str, action: &str, subst: Subst) -> Env {
        static NEXT_INLINE_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let inline_id = NEXT_INLINE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Env {
            locals: HashMap::new(),
            aliases: HashMap::new(),
            const_locals: HashMap::new(),
            const_sound: HashSet::new(),
            cond_depth: 0,
            const_stack: Vec::new(),
            upper_bounds: HashMap::new(),
            return_var: None,
            return_const: None,
            inline_id,
            done_flag: None,
            loop_flags: Vec::new(),
            body_id: body_id.to_string(),
            action: action.to_string(),
            family_idx: None,
            assert_gate: None,
            subst,
            self_type: None,
        }
    }

    pub fn push_const_scope(&mut self) {
        self.cond_depth += 1;
        self.const_stack
            .push((self.const_locals.clone(), self.const_sound.clone()));
    }

    pub fn pop_const_scope(&mut self) {
        self.cond_depth -= 1;
        if let Some((saved_locals, saved_sound)) = self.const_stack.pop() {
            self.const_locals
                .retain(|k, v| saved_locals.get(k) == Some(v));
            self.const_sound.retain(|k| {
                saved_sound.contains(k) && self.const_locals.contains_key(k)
            });
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CallForm {
    Call,
    TryCall,
    Rdy,
}

/// One generated fault assertion (D3/D5): a bool temp named
/// `a_<class>_<action>_<n>`, assigned the (pass) condition at the
/// program point and sampled at the clock edge under
/// `RATCHET_SV_ASSERT`. `class` is the CL fault class
/// (`overflow`, `slot_set`, `poison_init`, ...); the sampling
/// block groups assertions by class and the `$fatal` label
/// carries `[<class>]` so a fired assertion names its class.
#[derive(Clone, Debug)]
pub struct AssertTemp {
    pub name: String,
    pub class: String,
    pub label: String,
}

pub struct CallerSite {
    pub field: String,
    /// One port-group prefix per caller-array element (one entry
    /// for a scalar caller field).
    pub prefixes: Vec<String>,
    /// (valid, arg) version temps per element. Port outputs are
    /// assigned once at the end of the phase from these temps:
    /// default-then-set directly on a port glitches 1->0->1 on
    /// every always_comb re-execution, which oscillates forever
    /// in event-driven simulation once ready/valid paths form a
    /// block-level cycle across hierarchy modules. A single
    /// end-of-phase assignment of an unchanged value is not an
    /// event, so settling terminates; synthesis sees the same
    /// combinational function.
    pub temps: Vec<(String, Option<String>)>,
}

pub struct Emitter<'w> {
    pub world: &'w World,
    pub cfg: &'w EmitConfig,
    pub resolver: Resolver<'w>,
    pub model: CompModel<'w>,
    pub shapes: BTreeSet<String>,
    pub cost: Vec<DivModSite>,
    pub cost_seen: HashSet<String>,
    pub ports: Vec<PortGroup>,
    pub caller_sites: HashMap<String, CallerSite>,
    /// (port, temp, phase) end-of-phase port assignments.
    pub port_assigns: Vec<(String, String, Phase)>,
    pub caller_site_order: Vec<String>,
    /// Expanded caller-instance count per field from the first
    /// emission pass (port naming total); `None` on the first
    /// pass, where naming is forced to the suffixed form so
    /// instance prefixes are unique before the total is known.
    pub caller_totals: Option<HashMap<String, usize>>,
    /// Textual caller sites already lowered once
    /// (`body|line:col`); a second lowering is a repeated
    /// instance (loop unroll / helper / callee-site instance).
    pub caller_textual_seen: HashSet<String>,
    pub decls: Vec<(String, u32)>,
    pub once_defaults: Vec<String>,
    pub commit_defaults: Vec<String>,
    pub reset_defaults: Vec<String>,
    pub assert_temps: Vec<AssertTemp>,
    /// Assertion temps from the reset-commit lowering, sampled
    /// while `rst` is asserted (a fault in the initial COMMIT).
    pub reset_assert_temps: Vec<AssertTemp>,
    /// Whether the reset-commit block is emitted (component has
    /// commit blocks and the mutation is off).
    pub reset_comb: bool,
    /// State fields written by a commit block: their reset value
    /// is the commit-transformed default (`*_rd`), not the
    /// default itself. Fields no commit writes keep the plain
    /// default / no-reset (Poison payload) behavior.
    pub commit_state_writes: BTreeSet<String>,
    /// Pending/batch fields whose payload a commit block writes
    /// (set/push/peek_mut; phase-illegal in CL, lowered anyway):
    /// only then is the payload register reset-loaded, preserving
    /// the D5 no-reset payload semantics for legal shapes.
    pub commit_payload_writes: BTreeSet<String>,
    pub counter: usize,
    pub phase: Phase,
    pub lines: Vec<String>,
    pub indent: usize,
    pub notes: Vec<String>,
    pub inline_stack: Vec<String>,
    /// Leaf-binding table (C3), built from the model before
    /// assembly; drives the `obs_*` ports when exposed.
    pub signals: Vec<VersionSignal>,
    pub probe_ports: Vec<crate::ProbePort>,
    /// done/brk/cont flag temps actually assigned 1 so far in
    /// emission order. A guard on a flag not in this set is
    /// constant-true at its program point (the only assignments
    /// are the default 0 and break/continue/return sites, none
    /// lowered yet — e.g. a const-pruned early return), so the
    /// guard is omitted and constants flow through.
    pub flags_may_set: HashSet<String>,
    /// Pure-helper CSE caches (see inline_fn).
    pub cse_cache: HashMap<String, Value>,
    pub const_cse_cache: HashMap<String, Value>,
    pub local_epoch: HashMap<String, u64>,
    /// A Verilog real-arithmetic float op was emitted (the
    /// latency simulation model): the module header flags
    /// NON-SYNTHESIZABLE. Packed float storage/ports and
    /// bit-level classify/abs/neg do not set it.
    pub latency_sim_used: bool,
}

pub fn is_simple_expr(e: &str) -> bool {
    // Select-safe means a plain identifier: a slice cannot take a
    // further select and a parenthesized expression cannot be
    // selected at all in Verilator/Icarus, so anything else
    // materializes into a temp first.
    let e = e.trim();
    !e.is_empty()
        && !e.chars().next().unwrap().is_ascii_digit()
        && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// All-zero literal at width `w`: SV `'0` fills the assignment
/// context; VPP/Verilog-2001 needs the sized form.
pub(crate) fn zero_lit(dialect: Dialect, w: u32) -> String {
    match dialect {
        Dialect::Sv => "'0".to_string(),
        Dialect::Vpp => format!("{}'b0", w.max(1)),
    }
}

/// All-ones literal at width `w` (SV `'1` fills; Verilog needs
/// a replication -- `w'b1` would be the value 1).
pub(crate) fn ones_lit(dialect: Dialect, w: u32) -> String {
    match dialect {
        Dialect::Sv => "'1".to_string(),
        Dialect::Vpp if w <= 1 => "1'b1".to_string(),
        Dialect::Vpp => format!("{{{w}{{1'b1}}}}"),
    }
}

impl<'w> Emitter<'w> {
    pub fn dialect(&self) -> Dialect {
        self.cfg.dialect
    }
    pub fn is_vpp(&self) -> bool {
        self.cfg.dialect == Dialect::Vpp
    }
    pub fn zero_lit(&self, w: u32) -> String {
        zero_lit(self.cfg.dialect, w)
    }
    pub fn ones_lit(&self, w: u32) -> String {
        ones_lit(self.cfg.dialect, w)
    }
    pub fn shape(&mut self, s: &str) {
        self.shapes.insert(s.to_string());
    }

    pub fn register_port_assign(&mut self, port: &str, temp: &str) {
        if !self.port_assigns.iter().any(|(p, _, _)| p == port) {
            self.port_assigns
                .push((port.to_string(), temp.to_string(), self.phase));
            self.shape("glitch-free-port-assign");
        }
    }

    /// End-of-phase port assignments from version temps (see
    /// CallerSite::temps).
    pub fn emit_port_assigns(&mut self, phase: Phase) {
        let assigns: Vec<(String, String)> = self
            .port_assigns
            .iter()
            .filter(|(_, _, ph)| *ph == phase)
            .map(|(p, t, _)| (p.clone(), t.clone()))
            .collect();
        if !assigns.is_empty() {
            self.comment("port outputs from version temps");
            for (port, temp) in assigns {
                if self.is_vpp() {
                    // PPIO outputs are wires: land the final
                    // value in a shadow reg once at end of phase
                    // (continuous assign to the port in assemble).
                    // Assigning the port wire directly from the
                    // temp would propagate the temp's
                    // default-then-set glitch downstream and
                    // oscillate in event simulation across
                    // ready/valid cycles between modules -- the
                    // same reason SV assigns ports only here.
                    self.line(format!("{port}_w = {temp};"));
                } else {
                    self.line(format!("{port} = {temp};"));
                }
            }
        }
    }

    pub fn fresh(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}_{}", self.counter)
    }

    pub fn line(&mut self, s: impl Into<String>) {
        let pad = "  ".repeat(self.indent);
        self.lines.push(format!("{pad}{}", s.into()));
    }

    pub fn comment(&mut self, s: &str) {
        self.line(format!("// {s}"));
    }

    pub fn decl(&mut self, name: &str, width: u32) {
        if width > 0 && !self.decls.iter().any(|(n, _)| n == name) {
            self.decls.push((name.to_string(), width));
        }
    }

    fn defaults_mut(&mut self) -> &mut Vec<String> {
        match self.phase {
            Phase::Once => &mut self.once_defaults,
            Phase::Commit => &mut self.commit_defaults,
            Phase::ResetCommit => &mut self.reset_defaults,
        }
    }

    /// New combinational temp/local variable with a default
    /// assignment at the start of the current phase block (latch
    /// freedom by construction).
    pub fn new_var(&mut self, hint: &str, ty: &Ty) -> String {
        let name = self.fresh(hint);
        let w = ty.width();
        if w > 0 {
            self.decl(&name, w);
            let d = format!("{name} = {};", int_literal(0, w));
            self.defaults_mut().push(d);
        }
        name
    }

    pub fn temp(&mut self, ty: &Ty, init: Option<&str>) -> Value {
        if ty.width() == 0 {
            return Value::new("1'b0", ty.clone());
        }
        let name = self.new_var("t", ty);
        if let Some(e) = init {
            self.line(format!("{name} = {e};"));
        }
        Value::new(name, ty.clone())
    }

    pub fn flag(&mut self, hint: &str) -> String {
        self.new_var(hint, &Ty::Bool)
    }

    /// Generated assertion (D3/D5): a bool temp assigned the
    /// condition at this program point (default pass), sampled at
    /// the clock edge under `RATCHET_SV_ASSERT`. The temp is
    /// named `a_<class>_<action>_<n>` and the sampling block
    /// groups by class; without the define the sampling block is
    /// absent and the temps are dead combinational logic that
    /// synthesis prunes (the module header documents this).
    pub fn assert_cond_class(&mut self, env: &Env, class: &str, cond: &str, msg: &str) {
        let action: String = env
            .action
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
            .collect();
        let name = self.fresh(&format!("a_{class}_{action}"));
        self.decl(&name, 1);
        self.defaults_mut().push(format!("{name} = 1'b1;"));
        let gated = match &env.assert_gate {
            Some(g) => format!("(!({g}) || ({cond}))"),
            None => format!("({cond})"),
        };
        self.line(format!("{name} = {gated};"));
        let temp = AssertTemp {
            name,
            class: class.to_string(),
            label: msg.to_string(),
        };
        if self.phase == Phase::ResetCommit {
            self.reset_assert_temps.push(temp);
        } else {
            self.assert_temps.push(temp);
        }
        self.shape("generated-assertion");
        self.shape(&format!("fault-assertion-{}", class.replace('_', "-")));
    }

    pub fn materialize(&mut self, v: Value) -> Value {
        if v.width() == 0 || is_simple_expr(&v.expr) {
            v
        } else {
            let e = v.expr.clone();
            self.temp(&v.ty.clone(), Some(&e))
        }
    }


    /// Record a Verilog real-arithmetic float op: shape tag,
    /// header flag, and the NON-SYNTHESIZABLE note (once).
    pub fn mark_latency_sim(&mut self) {
        self.shape("latency-sim-model-float");
        self.latency_sim_used = true;
        let note = "NON-SYNTHESIZABLE simulation model (EmitConfig::latency_sim_model): float compute uses Verilog real arithmetic ($bitstoreal/$realtobits/$sqrt) at accept; queue/countdown/handshake and cycle contract are exact, f64 ports/storage are packed 64-bit IEEE patterns. Exact-contract stdlib units (FpDivSqrtCL f32 28 / f64 57 cycles multicycle) go through the autosynth substitution registry, not this fallback. NaN payload/sign from real arithmetic is simulator-defined.".to_string();
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    fn f32_sim_refusal(&self, what: &str) -> EmitError {
        EmitError(format!(
            "f32 {what} in the float-latency simulation model is a named refusal (Verilog-2001 real is double, so an f32 sim model would double-round or need SV shortreal, which the VPP dialect cannot emit; f32 storage/ports/classify/to_bits/abs/negation carry as packed 32-bit patterns, and f32 div/sqrt at 28 cycles multicycle is the exact FpDivSqrt32CL contract via the autosynth registry)"
        ))
    }

    /// Float binary op under the simulation model. f64
    /// arithmetic/comparison is Verilog real arithmetic on
    /// the packed patterns; `%` and bit/shift ops are named
    /// refusals (Rust float `%` is fmod, which real `%` does
    /// not spell; the autosynth registry likewise names it).
    pub fn float_binary_values(
        &mut self,
        lhs: Value,
        rhs: Value,
        op: BinOp,
    ) -> Result<Value, EmitError> {
        let op_name = match op {
            BinOp::Add(_) => "+",
            BinOp::Sub(_) => "-",
            BinOp::Mul(_) => "*",
            BinOp::Div(_) => "/",
            BinOp::Rem(_) => "%",
            BinOp::Eq(_) => "==",
            BinOp::Ne(_) => "!=",
            BinOp::Lt(_) => "<",
            BinOp::Le(_) => "<=",
            BinOp::Gt(_) => ">",
            BinOp::Ge(_) => ">=",
            _ => "operator",
        };
        if matches!(lhs.ty, Ty::Float { w: 32 }) || matches!(rhs.ty, Ty::Float { w: 32 }) {
            return Err(self.f32_sim_refusal(&format!("operator {op_name}")));
        }
        if lhs.ty != (Ty::Float { w: 64 }) || rhs.ty != (Ty::Float { w: 64 }) {
            return err(format!(
                "float operator {op_name} between {} and {} in the latency simulation model is a named refusal (operands must both be f64; no implicit int/f32 conversion)",
                lhs.ty.describe(),
                rhs.ty.describe()
            ));
        }
        match op {
            BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_) | BinOp::Div(_) => {
                self.mark_latency_sim();
                let ty = Ty::Float { w: 64 };
                let expr = format!(
                    "$realtobits($bitstoreal({}) {op_name} $bitstoreal({}))",
                    lhs.expr, rhs.expr
                );
                Ok(self.temp(&ty, Some(&expr)))
            }
            BinOp::Eq(_)
            | BinOp::Ne(_)
            | BinOp::Lt(_)
            | BinOp::Le(_)
            | BinOp::Gt(_)
            | BinOp::Ge(_) => {
                self.mark_latency_sim();
                Ok(Value::new(
                    format!(
                        "($bitstoreal({}) {op_name} $bitstoreal({}))",
                        lhs.expr, rhs.expr
                    ),
                    Ty::Bool,
                ))
            }
            BinOp::Rem(_) => err(
                "float operator % in the latency simulation model is a named refusal (Rust f64 % is fmod; spell the truncating remainder explicitly or use the autosynth registry path)",
            ),
            _ => err(format!(
                "float operator {op_name} in the latency simulation model is a named refusal"
            )),
        }
    }

    /// Float value method under the simulation model.
    /// Bit-level methods (classify/to_bits/abs/copysign) are
    /// exact packed-pattern ops for both widths and do not
    /// flag the module non-synthesizable; f64 real methods
    /// do. Unsupported methods are named refusals, never a
    /// silent approximation (mul_add would double-round,
    /// transcendentals have no Verilog-2001 real spelling
    /// with Rust semantics).
    pub fn float_method(
        &mut self,
        base: Value,
        method: &str,
        args: &[Expr],
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        let w = match base.ty {
            Ty::Float { w } => w,
            _ => return err("float method on a non-float value"),
        };
        let ty = base.ty.clone();
        match method {
            "to_bits" if args.is_empty() => {
                self.shape("float-packed");
                return Ok(Value::new(base.expr, Ty::Bits { w }));
            }
            "abs" if args.is_empty() => {
                let base = self.materialize(base);
                self.shape("float-packed");
                return Ok(Value::new(
                    format!("{{1'b0, {}[{}:0]}}", base.expr, w - 2),
                    ty,
                ));
            }
            "is_nan" | "is_infinite" | "is_finite" | "is_normal" | "is_sign_positive"
            | "is_sign_negative"
                if args.is_empty() =>
            {
                let base = self.materialize(base);
                let (exp_hi, exp_lo, mant_hi) = if w == 64 {
                    (62, 52, 51)
                } else {
                    (30, 23, 22)
                };
                let exp = format!("{}[{exp_hi}:{exp_lo}]", base.expr);
                let mant = format!("{}[{mant_hi}:0]", base.expr);
                let exp_all = int_literal(-1, exp_hi - exp_lo + 1);
                let exp_zero = int_literal(0, exp_hi - exp_lo + 1);
                let mant_zero = int_literal(0, mant_hi + 1);
                let expr = match method {
                    "is_nan" => format!("(({exp} == {exp_all}) && ({mant} != {mant_zero}))"),
                    "is_infinite" => {
                        format!("(({exp} == {exp_all}) && ({mant} == {mant_zero}))")
                    }
                    "is_finite" => format!("({exp} != {exp_all})"),
                    "is_normal" => {
                        format!("(({exp} != {exp_zero}) && ({exp} != {exp_all}))")
                    }
                    "is_sign_positive" => format!("({}[{}] == 1'b0)", base.expr, w - 1),
                    _ => format!("({}[{}] == 1'b1)", base.expr, w - 1),
                };
                self.shape("float-packed");
                return Ok(Value::new(expr, Ty::Bool));
            }
            "copysign" => {
                let sign = self.lower_expr(one_float_arg(args, method)?, env, Some(&ty))?;
                let sign = self.coerce(sign, &ty)?;
                let base = self.materialize(base);
                let sign = self.materialize(sign);
                self.shape("float-packed");
                return Ok(Value::new(
                    format!("{{{}[{}], {}[{}:0]}}", sign.expr, w - 1, base.expr, w - 2),
                    ty,
                ));
            }
            _ => {}
        }
        if w == 32 {
            return Err(self.f32_sim_refusal(&format!("method {method}()")));
        }
        match method {
            "sqrt" | "floor" | "ceil" | "trunc" | "recip" if args.is_empty() => {
                self.mark_latency_sim();
                let r = format!("$bitstoreal({})", base.expr);
                let real = match method {
                    "sqrt" => format!("$sqrt({r})"),
                    "floor" => format!("$floor({r})"),
                    "ceil" => format!("$ceil({r})"),
                    "trunc" => format!("(({r} >= 0.0) ? $floor({r}) : $ceil({r}))"),
                    _ => format!("(1.0 / {r})"),
                };
                Ok(self.temp(&ty, Some(&format!("$realtobits({real})"))))
            }
            "min" | "max" => {
                let other = self.lower_expr(one_float_arg(args, method)?, env, Some(&ty))?;
                let other = self.coerce(other, &ty)?;
                let a = self.materialize(base);
                let b = self.materialize(other);
                self.mark_latency_sim();
                // Rust min/max: a NaN operand yields the other
                // operand; the zero sign follows the first
                // operand (Rust leaves it unspecified).
                let (ra, rb) = (
                    format!("$bitstoreal({})", a.expr),
                    format!("$bitstoreal({})", b.expr),
                );
                let lt = if method == "min" { "<" } else { ">" };
                let expr = format!(
                    "(({ra} {lt} {rb}) ? {} : (({rb} {lt} {ra}) ? {} : (({ra} == {rb}) ? {} : (( !({ra} == {ra})) ? {} : {}))))",
                    a.expr, b.expr, a.expr, b.expr, a.expr
                );
                Ok(self.temp(&ty, Some(&expr)))
            }
            "signum" if args.is_empty() => {
                let base = self.materialize(base);
                self.shape("float-packed");
                let nan = format!(
                    "(({}[62:52] == {}) && ({}[51:0] != {}))",
                    base.expr,
                    int_literal(-1, 11),
                    base.expr,
                    int_literal(0, 52)
                );
                let expr = format!(
                    "({nan} ? {} : ({}[63] ? {} : {}))",
                    base.expr,
                    base.expr,
                    int_literal((-1.0f64).to_bits() as i128, 64),
                    int_literal(1.0f64.to_bits() as i128, 64)
                );
                Ok(self.temp(&ty, Some(&expr)))
            }
            _ => err(format!(
                "float method {method}() in the latency simulation model is a named refusal (supported: sqrt/abs/min/max/floor/ceil/trunc/recip/signum/copysign, classify, to_bits/from_bits; mul_add would double-round and transcendentals have no Rust-semantics Verilog-2001 real spelling — use the autosynth registry / a blackbox FP unit)"
            )),
        }
    }

    /// Integer -> f64 cast under the simulation model:
    /// exact chunk conversion to real (16-bit chunks are
    /// exact in double; hi*2^32 + lo rounds once, to nearest
    /// even, which is the Rust `as` conversion), sign applied
    /// to the magnitude for signed sources.
    pub fn int_to_f64(&mut self, src: Value) -> Result<Value, EmitError> {
        let (w, signed) = match &src.ty {
            Ty::Int { w, signed } => (*w, *signed),
            Ty::Usize => (32, false),
            Ty::Isize => (32, true),
            _ => {
                return err(format!(
                    "cast from {} to f64 in the latency simulation model is a named refusal",
                    src.ty.describe()
                ))
            }
        };
        if w > 64 {
            return err(
                "128-bit integer cast to f64 in the latency simulation model is a named refusal (narrow first, or use the autosynth registry fcvt path)",
            );
        }
        let src = self.materialize(src);
        let x64 = self.resize_value(&src.expr, w, signed, 64);
        let x = self.temp(
            &Ty::Int {
                w: 64,
                signed: false,
            },
            Some(&x64),
        );
        let mag = if signed {
            let m = self.temp(
                &Ty::Int {
                    w: 64,
                    signed: false,
                },
                Some(&format!(
                    "({}[63] ? (~{} + {}) : {})",
                    x.expr,
                    x.expr,
                    int_literal(1, 64),
                    x.expr
                )),
            );
            m.expr
        } else {
            x.expr.clone()
        };
        let real = format!(
            "((($itor({mag}[63:48]) * 65536.0 + $itor({mag}[47:32])) * 4294967296.0) + ($itor({mag}[31:16]) * 65536.0 + $itor({mag}[15:0])))"
        );
        self.mark_latency_sim();
        let expr = if signed {
            format!("$realtobits({}[63] ? -({real}) : ({real}))", x.expr)
        } else {
            format!("$realtobits({real})")
        };
        Ok(self.temp(&Ty::Float { w: 64 }, Some(&expr)))
    }

    /// Float literal value (packed pattern) under the
    /// simulation model; named refusal without the opt-in.
    pub fn float_lit_value(
        &mut self,
        lit: &syn::LitFloat,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        if !self.cfg.latency_sim_model {
            return err(
                "float literal is excluded from the synth subset (MVP); opt into the NON-SYNTHESIZABLE float-latency simulation model with EmitConfig::latency_sim_model(true) or carry a Bits pattern",
            );
        }
        let width = match lit.suffix() {
            "f32" => 32,
            "f64" => 64,
            "" => match expected {
                Some(Ty::Float { w }) => *w,
                _ => 64,
            },
            other => {
                return err(format!(
                    "float literal suffix {other} is a named refusal in the latency simulation model"
                ))
            }
        };
        let bits: u64 = if width == 32 {
            lit.base10_parse::<f32>()
                .map_err(|e| EmitError(format!("float literal: {e}")))?
                .to_bits() as u64
        } else {
            lit.base10_parse::<f64>()
                .map_err(|e| EmitError(format!("float literal: {e}")))?
                .to_bits()
        };
        self.shape("float-packed");
        Ok(Value::new(
            int_literal(bits as i128, width),
            Ty::Float { w: width },
        ))
    }

    /// Resize/coerce a value to an expected type (int-like and
    /// bool coercions only; packed types must match exactly).
    pub fn coerce(&mut self, v: Value, expected: &Ty) -> Result<Value, EmitError> {
        if &v.ty == expected {
            return Ok(v);
        }
        // Probe payload (spec §1): a ProbeVal<T> value coerces
        // only to the identical ProbeVal<T> (handled above).
        // Coercing it to bool/int/unit (branch, arithmetic) or
        // another ProbeVal<U> would read or launder the tag;
        // name it instead of the generic mismatch / the
        // zero-width-to-zero-width pass below.
        if matches!(v.ty, Ty::ProbeVal(_)) || matches!(expected, Ty::ProbeVal(_)) {
            return err(format!(
                "probe payload (spec \u{a7}1): value of {} used where {} expected; ProbeVal<T> is write/transform-only in design code and zero-width in SV \u{2014} it cannot feed a branch, arithmetic, or another type, and .probe_value() is testbench-only",
                v.ty.describe(),
                expected.describe()
            ));
        }
        if v.width() == 0 && expected.width() == 0 {
            return Ok(Value::new("1'b0", expected.clone()));
        }
        // Packed elementwise coercion: tuple/array elements
        // that are int-like resize/reinterpret individually
        // (`(bool,u64,u64,i32)` into `(bool,u64,u64,u32)`,
        // `(bits<32>,bool)` into `(bits<34>,bool)`).
        match (&v.ty, expected) {
            (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() => {
                let v = self.materialize(v);
                let mut parts: Vec<(String, u32)> = Vec::new();
                for (idx, ety) in b.iter().enumerate() {
                    let (off, aty) = v.ty.tuple_slice(idx).unwrap();
                    let ev = if aty.width() == 0 {
                        Value::new("1'b0", aty)
                    } else {
                        Value::new(
                            slice_msb(&v.expr, v.width(), off, aty.width()),
                            aty,
                        )
                    };
                    let cv = self.coerce(ev, ety)?;
                    parts.push((cv.expr, ety.width()));
                }
                return Ok(Value::new(concat_typed(&parts), expected.clone()));
            }
            (Ty::Array(a, n), Ty::Array(b, m)) if n == m => {
                let (a, b, n) = ((**a).clone(), (**b).clone(), *n);
                let v = self.materialize(v);
                let mut parts: Vec<(String, u32)> = Vec::new();
                // Element 0 at LSB; concat MSB-first.
                for idx in (0..n).rev() {
                    let off = idx as u32 * a.width();
                    let ev = if a.width() == 0 {
                        Value::new("1'b0", a.clone())
                    } else {
                        Value::new(
                            slice_msb(&v.expr, v.width(), off, a.width()),
                            a.clone(),
                        )
                    };
                    let cv = self.coerce(ev, &b)?;
                    parts.push((cv.expr, b.width()));
                }
                return Ok(Value::new(concat_typed(&parts), expected.clone()));
            }
            _ => {}
        }
        let ok = (v.ty.is_int_like() || v.ty == Ty::Bool)
            && (expected.is_int_like() || *expected == Ty::Bool);
        if !ok {
            return err(format!(
                "type mismatch: value of {} used where {} expected (emitter type inference limit; annotate the binding)",
                v.ty.describe(),
                expected.describe()
            ));
        }
        let to = expected.width();
        if to == v.width() {
            return Ok(Value::new(v.expr, expected.clone()));
        }
        let signed = v.ty.is_signed();
        let v = if to < v.width() || signed {
            self.materialize(v)
        } else {
            v
        };
        let e = self.resize_value(&v.expr, v.width(), signed, to);
        Ok(Value::new(e, expected.clone()))
    }

    pub fn bounds_assert(&mut self, env: &Env, idx: &Value, len: usize, what: &str) {
        if let Some(c) = const_of_expr(&idx.expr) {
            if c < 0 || c as usize >= len {
                self.shape("bounds-assertion");
                self.assert_cond_class(
                    env, "bounds",
                    "1'b0",
                    &format!("{what}: index {c} out of bounds (len {len})"),
                );
            }
            return;
        }
        if len == 0 {
            // Every index is out of bounds; spell it as a
            // constant false, not `idx < 0` (an unsigned
            // constant-comparison lint warning).
            self.shape("bounds-assertion");
            self.assert_cond_class(
                env, "bounds",
                "1'b0",
                &format!("{what}: index out of bounds (len 0)"),
            );
            return;
        }
        let w = idx.width().max(1);
        let signed = idx.ty.is_signed();
        // An unsigned index whose type cannot reach `len` is in
        // bounds by construction; asserting `idx < len` in the
        // index width would truncate the literal and false-fire.
        if !signed && w < 128 && (len as u128) > ((1u128 << w) - 1) {
            return;
        }
        self.shape("bounds-assertion");
        // Compare in a width that represents both the index
        // (sign-extended when signed) and `len` itself.
        let len_bits = (usize::BITS - len.leading_zeros()).max(1);
        let cmp_w = if signed {
            w.max(len_bits) + 1
        } else {
            w.max(len_bits)
        };
        let idx_r = self.resize_value(&idx.expr, w, signed, cmp_w);
        let cond = if signed {
            format!(
                "($signed({idx_r}) >= 0) && ($signed({idx_r}) < $signed({}))",
                int_literal(len as i128, cmp_w)
            )
        } else {
            format!("({idx_r} < {})", int_literal(len as i128, cmp_w))
        };
        self.assert_cond_class(
            env, "bounds",
            &cond,
            &format!("{what}: index out of bounds (len {len})"),
        );
    }

    /// Shift-amount fault: plain-integer shift by >= width (or a
    /// negative amount) faults in CL, yields 0 in SV. The amount
    /// is compared at full width (sign-extended when signed), so
    /// a wide amount cannot truncate into range.
    pub fn shift_assert(&mut self, env: &Env, rhs: &Value, w: u32) {
        let rw = rhs.width().max(1);
        let cmp_w = rw.max(32) + 1;
        let rhs_r = self.resize_value(&rhs.expr, rw, rhs.ty.is_signed(), cmp_w);
        self.assert_cond_class(
            env, "shift",
            &format!("({rhs_r} < {})", int_literal(w as i128, cmp_w)),
            "shift amount >= width (plain-integer fault, D3)",
        );
        self.shape("shift-assertion");
    }

    /// Div/mod faults: zero divisor, and signed MIN / -1 (also
    /// MIN % -1). Shared by the binary and compound-assign forms.
    pub fn divmod_asserts(&mut self, env: &Env, lhs: &Value, rhs: &Value) {
        let w = lhs.width().max(1);
        self.assert_cond_class(
            env, "div_zero",
            &format!("(({}) != {})", rhs.expr, int_literal(0, w)),
            "division/modulo by zero (plain-integer fault, D3)",
        );
        if lhs.ty.is_signed() {
            self.assert_cond_class(
                env, "div_overflow",
                &format!(
                    "!((({}) == {}) && (({}) == {}))",
                    lhs.expr,
                    int_literal(signed_min(w), w),
                    rhs.expr,
                    int_literal(-1, w)
                ),
                "MIN / -1 overflow (plain-integer fault, D3)",
            );
        }
    }

    /// Element select from a packed array variable (element 0 at
    /// the least-significant end; indexed part-select).
    pub fn elem_select(&mut self, var: &str, idx: &Value, elem: &Ty, len: usize) -> String {
        let w = elem.width();
        if w == 0 {
            return "1'b0".to_string();
        }
        if len == 0 {
            // Zero-length storage (e.g. SyncFifoCL<_, 0>): the
            // select is on a never-taken guarded path (the CL
            // index would fault); emit a zero literal of element
            // width so the module still elaborates. The poison
            // init-bit form (elem bool) reads 0, so the D5
            // assertion still fires if the path is ever taken.
            return int_literal(0, w);
        }
        if len == 1 {
            return var.to_string();
        }
        if let Some(c) = const_of_expr(&idx.expr) {
            if c >= 0 && (c as usize) < len {
                let hi = (c as u32 + 1) * w - 1;
                let lo = c as u32 * w;
                if hi == lo {
                    return format!("{var}[{hi}]");
                }
                return format!("{var}[{hi}:{lo}]");
            }
        }
        let total = w * len as u32;
        let base_bits = (32 - (total - 1).leading_zeros()).max(1);
        let idx_m = self.materialize(idx.clone());
        let idx_slice = if idx_m.width() > base_bits {
            format!("{}[{}:0]", idx_m.expr, base_bits - 1)
        } else {
            idx_m.expr.clone()
        };
        if w == 1 {
            format!("{var}[{idx_slice}]")
        } else {
            format!(
                "{var}[({idx_slice} * {}) +: {w}]",
                int_literal(w as i128, base_bits)
            )
        }
    }

    pub fn elem_assign(&mut self, var: &str, idx: &Value, elem: &Ty, len: usize, rhs: &str) {
        let w = elem.width();
        if w == 0 || len == 0 {
            // Zero-length storage: never-taken guarded path, as
            // in elem_select; there is no register to assign.
            return;
        }
        if len == 1 {
            self.line(format!("{var} = {rhs};"));
            return;
        }
        let sel = self.elem_select(var, idx, elem, len);
        self.line(format!("{sel} = {rhs};"));
    }

    /// Constant-expression lowering for state defaults and config
    /// values: pure packed concatenation/literals, no temps.

    /// Constant float expression as packed bits at `width`
    /// (state defaults / config values / const items under
    /// the simulation model): literals, associated
    /// constants, negation, `+ - * /` in the target width's
    /// arithmetic, sqrt/abs/min/max, and casts. Host
    /// evaluation is exact for these (same IEEE ops).
    pub fn const_float_eval(&self, e: &Expr, width: u32, subst: &Subst) -> Option<u64> {
        let bits_of = |v: f64| -> u64 {
            if width == 32 {
                (v as f32).to_bits() as u64
            } else {
                v.to_bits()
            }
        };
        let val_of = |bits: u64| -> f64 {
            if width == 32 {
                f32::from_bits(bits as u32) as f64
            } else {
                f64::from_bits(bits)
            }
        };
        match e {
            Expr::Lit(l) => match &l.lit {
                syn::Lit::Float(f) => {
                    if width == 32 {
                        f.base10_parse::<f32>().ok().map(|v| v.to_bits() as u64)
                    } else {
                        f.base10_parse::<f64>().ok().map(|v| v.to_bits())
                    }
                }
                syn::Lit::Int(i) => parse_int_lit(i).map(|v| bits_of(v as f64)),
                _ => None,
            },
            Expr::Paren(p) => self.const_float_eval(&p.expr, width, subst),
            Expr::Group(g) => self.const_float_eval(&g.expr, width, subst),
            Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => {
                let bits = self.const_float_eval(&u.expr, width, subst)?;
                Some(bits ^ (1u64 << (width - 1)))
            }
            Expr::Binary(b) => {
                let l = val_of(self.const_float_eval(&b.left, width, subst)?);
                let r = val_of(self.const_float_eval(&b.right, width, subst)?);
                let v = match b.op {
                    BinOp::Add(_) => l + r,
                    BinOp::Sub(_) => l - r,
                    BinOp::Mul(_) => l * r,
                    BinOp::Div(_) => l / r,
                    _ => return None,
                };
                // f32 arithmetic rounds at f32, not via f64.
                if width == 32 {
                    let (l, r) = (l as f32, r as f32);
                    let v = match b.op {
                        BinOp::Add(_) => l + r,
                        BinOp::Sub(_) => l - r,
                        BinOp::Mul(_) => l * r,
                        BinOp::Div(_) => l / r,
                        _ => return None,
                    };
                    Some(v.to_bits() as u64)
                } else {
                    Some(v.to_bits())
                }
            }
            Expr::Path(p) => {
                let segs: Vec<String> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                if let Some((w, bits)) =
                    float_assoc_const(&segs, Some(&Ty::Float { w: width }))
                {
                    return Some(if w == width {
                        bits
                    } else if w == 32 {
                        (f32::from_bits(bits as u32) as f64).to_bits()
                    } else {
                        (f64::from_bits(bits) as f32).to_bits() as u64
                    });
                }
                if segs.len() == 1 {
                    if let Some((_, ce)) = self.world.consts.get(&segs[0]).cloned() {
                        return self.const_float_eval(&ce, width, subst);
                    }
                    if let Some(v) = subst.consts.get(&segs[0]) {
                        return Some(bits_of(*v as f64));
                    }
                }
                if segs.len() >= 2 {
                    let key = format!(
                        "{}::{}",
                        segs[segs.len() - 2],
                        segs.last().cloned().unwrap_or_default()
                    );
                    if let Some((_, ce)) = self.world.consts.get(&key).cloned() {
                        return self.const_float_eval(&ce, width, subst);
                    }
                }
                None
            }
            Expr::Cast(c) => {
                let target = self.resolver.resolve_type(&c.ty, subst).ok()?;
                match target {
                    Ty::Float { w } => {
                        let bits = self.const_float_eval(&c.expr, w, subst)?;
                        Some(if w == width {
                            bits
                        } else if w == 32 {
                            (f32::from_bits(bits as u32) as f64).to_bits()
                        } else {
                            (f64::from_bits(bits) as f32).to_bits() as u64
                        })
                    }
                    _ => None,
                }
            }
            Expr::MethodCall(mc) => {
                let recv = val_of(self.const_float_eval(&mc.receiver, width, subst)?);
                let v = match mc.method.to_string().as_str() {
                    "sqrt" if mc.args.is_empty() => recv.sqrt(),
                    "abs" if mc.args.is_empty() => recv.abs(),
                    "min" | "max" if mc.args.len() == 1 => {
                        let other =
                            val_of(self.const_float_eval(&mc.args[0], width, subst)?);
                        if mc.method == "min" {
                            recv.min(other)
                        } else {
                            recv.max(other)
                        }
                    }
                    _ => return None,
                };
                Some(bits_of(v))
            }
            _ => None,
        }
    }

    pub fn const_lower(
        &mut self,
        e: &Expr,
        expected: &Ty,
        subst: &Subst,
    ) -> Result<String, EmitError> {
        if let Ty::Float { w } = expected {
            if !self.cfg.latency_sim_model {
                return err(
                    "float constant is excluded from the synth subset (MVP); opt into EmitConfig::latency_sim_model(true) for the NON-SYNTHESIZABLE simulation model",
                );
            }
            if let Some(bits) = self.const_float_eval(e, *w, subst) {
                self.shape("float-packed");
                return Ok(int_literal(bits as i128, *w));
            }
            return err(format!(
                "float constant `{}` is not elaboration-constant in the latency simulation model (named refusal)",
                e.to_token_stream()
            ));
        }
        // ProbeVal<T> constant (spec §1 probe payload): state
        // defaults `ProbeVal::new(0)` / `::default()` /
        // `[ProbeVal::new(0); N]` (the repeat arm recurses
        // here) are zero-width; the stamped value is excluded.
        if matches!(expected, Ty::ProbeVal(_)) {
            self.shape("probe-val");
            return Ok("1'b0".to_string());
        }
        match e {
            Expr::Lit(l) => match &l.lit {
                syn::Lit::Int(i) => {
                    let v = parse_int_lit(i).unwrap_or(0);
                    Ok(int_literal(v, expected.width().max(1)))
                }
                syn::Lit::Bool(b) => Ok(if b.value { "1'b1" } else { "1'b0" }.into()),
                _ => err("unsupported literal in constant position"),
            },
            Expr::Paren(p) => self.const_lower(&p.expr, expected, subst),
            Expr::Group(g) => self.const_lower(&g.expr, expected, subst),
            Expr::Unary(u) => {
                // Negation and bitwise/logical not: const_eval
                // computes on i128 and int_literal truncates to
                // the expected width, which is exactly Rust's
                // `!x` at that width (and `!b` at width 1).
                if matches!(u.op, UnOp::Neg(_) | UnOp::Not(_)) {
                    if let Some(v) = self.resolver.const_eval(e, subst) {
                        return Ok(int_literal(v, expected.width().max(1)));
                    }
                }
                err("unsupported unary op in constant position")
            }
            Expr::Binary(_) | Expr::Cast(_) => {
                if let Some(v) = self.resolver.const_eval(e, subst) {
                    Ok(int_literal(v, expected.width().max(1)))
                } else {
                    err(format!(
                        "constant expression `{}` is not elaboration-constant",
                        e.to_token_stream()
                    ))
                }
            }
            Expr::Path(p) => {
                let segs: Vec<String> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                // Bits::<N>::ZERO / ONES
                if segs.last().map(|s| s.as_str()) == Some("ZERO") {
                    return Ok(int_literal(0, expected.width().max(1)));
                }
                if segs.last().map(|s| s.as_str()) == Some("ONES") {
                    return Ok(int_literal(-1, expected.width().max(1)));
                }
                // Enum unit variant.
                if let Ty::Enum { variants, .. } = expected {
                    let vname = segs.last().cloned().unwrap_or_default();
                    if let Some(pos) = variants.iter().position(|(n, _)| *n == vname) {
                        return Ok(self.enum_const(expected, pos, &[]));
                    }
                }
                if segs.len() == 1 {
                    if let Some((_, ce)) = self.world.consts.get(&segs[0]).cloned() {
                        return self.const_lower(&ce, expected, subst);
                    }
                    if let Some(v) = subst.consts.get(&segs[0]) {
                        return Ok(int_literal(*v as i128, expected.width().max(1)));
                    }
                    if segs[0] == "None" {
                        if let Ty::Option(elem) = expected {
                            if elem.width() == 0 {
                                return Ok("1'b0".to_string());
                            }
                            return Ok(format!(
                                "{{1'b0, {}}}",
                                int_literal(0, elem.width())
                            ));
                        }
                    }
                }
                // Associated const `Type::NAME` / `Self::NAME`.
                if segs.len() >= 2 {
                    let type_name = if segs[segs.len() - 2] == "Self" {
                        match expected {
                            Ty::Struct { name, .. } | Ty::Enum { name, .. } => {
                                name.clone()
                            }
                            _ => String::new(),
                        }
                    } else {
                        segs[segs.len() - 2].clone()
                    };
                    if let Some((_, ce)) = self
                        .world
                        .consts
                        .get(&format!(
                            "{type_name}::{}",
                            segs.last().cloned().unwrap_or_default()
                        ))
                        .cloned()
                    {
                        return self.const_lower(&ce, expected, subst);
                    }
                }
                err(format!(
                    "path `{}` is not a constant value the emitter can specialize",
                    e.to_token_stream()
                ))
            }
            Expr::Call(c) => {
                // Enum tuple variant / Some / tuple struct / Bits::from_*
                if let Expr::Path(p) = &*c.func {
                    let segs: Vec<String> = p
                        .path
                        .segments
                        .iter()
                        .map(|s| s.ident.to_string())
                        .collect();
                    let last = segs.last().cloned().unwrap_or_default();
                    if matches!(expected, Ty::Batch(..) | Ty::Poison(..))
                        && matches!(last.as_str(), "new" | "default" | "uninit")
                    {
                        return Ok(int_literal(0, expected.width().max(1)));
                    }
                    if last == "from_u64" || last == "from_u128" {
                        if let Some(a) = c.args.first() {
                            if let Some(v) = self.resolver.const_eval(a, subst) {
                                return Ok(int_literal(v, expected.width().max(1)));
                            }
                        }
                    }
                    if last == "Some" {
                        if let Ty::Option(elem) = expected {
                            let inner = self.const_lower(c.args.first().unwrap(), elem, subst)?;
                            return Ok(format!("{{1'b1, {inner}}}"));
                        }
                    }
                    if let Ty::Enum { variants, .. } = expected {
                        if let Some(pos) = variants.iter().position(|(n, _)| *n == last) {
                            let payload_tys = variants[pos].1.clone();
                            let mut parts = Vec::new();
                            for (a, pt) in c.args.iter().zip(payload_tys.iter()) {
                                parts.push(self.const_lower(a, pt, subst)?);
                            }
                            return Ok(self.enum_const(expected, pos, &parts));
                        }
                    }
                    if let Ty::Struct { fields, .. } = expected {
                        // Tuple struct construction.
                        let mut parts: Vec<(String, u32)> = Vec::new();
                        for (a, (_, ft)) in c.args.iter().zip(fields.iter()) {
                            parts.push((self.const_lower(a, ft, subst)?, ft.width()));
                        }
                        return Ok(concat_typed(&parts));
                    }
                }
                err(format!(
                    "call `{}` in constant position is not lowerable",
                    e.to_token_stream()
                ))
            }
            Expr::Struct(s) => {
                if let Ty::Struct { fields, .. } = expected {
                    let mut parts: Vec<(String, u32)> = Vec::new();
                    for (fname, fty) in fields {
                        let fv = s
                            .fields
                            .iter()
                            .find(|f| match &f.member {
                                syn::Member::Named(id) => id.to_string() == *fname,
                                _ => false,
                            })
                            .ok_or_else(|| {
                                EmitError(format!("struct constant missing field {fname}"))
                            })?;
                        parts.push((self.const_lower(&fv.expr, fty, subst)?, fty.width()));
                    }
                    return Ok(concat_typed(&parts));
                }
                if let Ty::Enum { variants, .. } = expected {
                    let vname = path_last(&s.path);
                    if let Some(pos) = variants.iter().position(|(n, _)| *n == vname) {
                        // Struct-style variant payload fields in
                        // declaration order (names from enum def).
                        let mut parts = Vec::new();
                        for fv in &s.fields {
                            // Payload ty by position is an
                            // approximation; named payloads are
                            // rare in defaults.
                            let _ = fv;
                        }
                        let payload_tys = variants[pos].1.clone();
                        for (fv, pt) in s.fields.iter().zip(payload_tys.iter()) {
                            parts.push(self.const_lower(&fv.expr, pt, subst)?);
                        }
                        return Ok(self.enum_const(expected, pos, &parts));
                    }
                }
                err("struct constant with non-struct expected type")
            }
            Expr::Tuple(t) => {
                if let Ty::Tuple(es) = expected {
                    let mut parts: Vec<(String, u32)> = Vec::new();
                    for (a, et) in t.elems.iter().zip(es.iter()) {
                        parts.push((self.const_lower(a, et, subst)?, et.width()));
                    }
                    return Ok(concat_typed(&parts));
                }
                err("tuple constant with non-tuple expected type")
            }
            Expr::Array(a) => {
                if let Ty::Array(elem, len) = expected {
                    // Element 0 at LSB: concat in reverse order.
                    let mut parts: Vec<(String, u32)> = Vec::new();
                    for e in &a.elems {
                        parts.push((self.const_lower(e, elem, subst)?, elem.width()));
                    }
                    if parts.len() != *len {
                        return err("array constant length mismatch");
                    }
                    parts.reverse();
                    return Ok(concat_typed(&parts));
                }
                err("array constant with non-array expected type")
            }
            Expr::Repeat(r) => {
                if let Ty::Array(elem, len) = expected {
                    let inner = self.const_lower(&r.expr, elem, subst)?;
                    if *len == 0 {
                        return Ok("1'b0".into());
                    }
                    if elem.width() == 0 {
                        return Ok("1'b0".into());
                    }
                    return Ok(format!("{{{len}{{{inner}}}}}"));
                }
                err("array repeat constant with non-array expected type")
            }
            _ => err(format!(
                "expression `{}` in constant position is not lowerable",
                e.to_token_stream()
            )),
        }
    }

    pub fn enum_const(&self, ty: &Ty, variant: usize, payload_parts: &[String]) -> String {
        let (tag_w, payload_w) = ty.enum_parts().unwrap_or((0, 0));
        // Zero-width payload parts (unit, ProbeVal) pack no
        // bits: drop them before concatenating.
        let payload_parts: Vec<String> = match ty {
            Ty::Enum { variants, .. } => variants[variant]
                .1
                .iter()
                .zip(payload_parts.iter())
                .filter(|(t, _)| t.width() > 0)
                .map(|(_, p)| p.clone())
                .collect(),
            _ => payload_parts.to_vec(),
        };
        let payload_concat = concat_parts(&payload_parts);
        let payload_used: u32 = match ty {
            Ty::Enum { variants, .. } => variants[variant].1.iter().map(|t| t.width()).sum(),
            _ => 0,
        };
        let payload = if payload_w == 0 {
            None
        } else if payload_used == 0 {
            Some(int_literal(0, payload_w))
        } else if payload_used < payload_w {
            // Right-aligned payload: zero-extend on the left.
            Some(format!(
                "{{{}'b0, {payload_concat}}}",
                payload_w - payload_used
            ))
        } else {
            Some(payload_concat)
        };
        let tag = if tag_w == 0 {
            None
        } else {
            Some(int_literal(variant as i128, tag_w))
        };
        match (tag, payload) {
            (Some(t), Some(p)) => format!("{{{t}, {p}}}"),
            (Some(t), None) => t,
            (None, Some(p)) => p,
            (None, None) => "1'b0".to_string(),
        }
    }
}

pub fn concat_parts(parts: &[String]) -> String {
    match parts.len() {
        0 => "1'b0".to_string(),
        1 => parts[0].clone(),
        _ => format!("{{{}}}", parts.join(", ")),
    }
}

/// Concatenate typed parts MSB-first, dropping zero-width
/// parts (tuple packing with a unit element).
pub fn concat_typed(parts: &[(String, u32)]) -> String {
    let parts: Vec<String> = parts
        .iter()
        .filter(|(_, w)| *w > 0)
        .map(|(e, _)| e.clone())
        .collect();
    concat_parts(&parts)
}

/// Root local name of a place expression (`a`, `a[i]`, `a.f`,
/// `*a`), if it is rooted at a plain identifier.
pub fn expr_root_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(p) if p.path.segments.len() == 1 => {
            Some(p.path.segments[0].ident.to_string())
        }
        Expr::Field(f) => expr_root_name(&f.base),
        Expr::Index(ix) => expr_root_name(&ix.expr),
        Expr::Paren(p) => expr_root_name(&p.expr),
        Expr::Group(g) => expr_root_name(&g.expr),
        Expr::Unary(u) if matches!(u.op, UnOp::Deref(_)) => expr_root_name(&u.expr),
        Expr::Reference(r) => expr_root_name(&r.expr),
        _ => None,
    }
}

pub fn is_assign_op(op: &BinOp) -> bool {
    matches!(
        op,
        BinOp::AddAssign(_)
            | BinOp::SubAssign(_)
            | BinOp::MulAssign(_)
            | BinOp::DivAssign(_)
            | BinOp::RemAssign(_)
            | BinOp::BitAndAssign(_)
            | BinOp::BitOrAssign(_)
            | BinOp::BitXorAssign(_)
            | BinOp::ShlAssign(_)
            | BinOp::ShrAssign(_)
    )
}

/// Mutating container methods allowed on a plain local value
/// (mirrors the CL purity whitelist's local-mut set).
pub fn is_local_mut_method(name: &str) -> bool {
    matches!(
        name,
        "push"
            | "pop"
            | "insert"
            | "remove"
            | "clear"
            | "truncate"
            | "extend"
            | "append"
            | "sort"
            | "sort_by_key"
            | "reverse"
            | "swap"
            | "fill"
            | "resize"
            | "retain"
            | "dedup"
            | "set"
            | "drain"
            | "next"
            | "count"
    )
}

pub fn is_unsuffixed_int_lit(e: &Expr) -> bool {
    match e {
        Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => i.suffix().is_empty(),
            _ => false,
        },
        Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => is_unsuffixed_int_lit(&u.expr),
        Expr::Paren(p) => is_unsuffixed_int_lit(&p.expr),
        _ => false,
    }
}

/// Value of a sized SV literal expression, if it is one.
pub fn const_of_expr(e: &str) -> Option<i128> {
    let e = e.trim();
    let (w, rest) = e.split_once('\'')?;
    let _w: u32 = w.parse().ok()?;
    let (radix, digits) = if let Some(d) = rest.strip_prefix('h') {
        (16, d)
    } else if let Some(d) = rest.strip_prefix('d') {
        (10, d)
    } else if let Some(d) = rest.strip_prefix('b') {
        (2, d)
    } else {
        return None;
    };
    i128::from_str_radix(digits, radix).ok()
}

// ============================ field variables ============================

impl<'w> Emitter<'w> {
    /// Resize an SV expression, materializing it into a temp first
    /// when the resize needs a bit-select (narrowing or sign
    /// extension) and the expression is not a simple name.
    pub fn resize_value(&mut self, expr: &str, from: u32, signed: bool, to: u32) -> String {
        let needs_select = to < from || (signed && to > from);
        if needs_select && !is_simple_expr(expr) {
            let ty = Ty::Int {
                w: from.max(1),
                signed,
            };
            let t = self.temp(&ty, Some(expr));
            return resize(&t.expr, from, signed, to);
        }
        resize(expr, from, signed, to)
    }

    pub fn field_clone(&self, name: &str) -> Option<Field> {
        self.model.field(name).cloned()
    }

    /// (valid, consumed, payload) version vars for a pending field
    /// in the current phase.
    pub fn slot_vars(&self, f: &Field) -> (String, String, Option<String>) {
        let suf = match self.phase {
            Phase::Once => "v",
            Phase::Commit => "c",
            Phase::ResetCommit => "rc",
        };
        let payload = match &f.shape {
            Shape::Pending { elem, .. } if elem.width() > 0 => {
                Some(format!("{}_payload_{suf}", f.name))
            }
            _ => None,
        };
        (
            format!("{}_valid_{suf}", f.name),
            format!("{}_consumed_{suf}", f.name),
            payload,
        )
    }

    pub fn batch_vars(&self, f: &Field) -> (String, Option<String>) {
        let suf = match self.phase {
            Phase::Once => "v",
            Phase::Commit => "c",
            Phase::ResetCommit => "rc",
        };
        let entries = match &f.shape {
            Shape::Batch { elem, .. } if elem.width() > 0 => {
                Some(format!("{}_entries_{suf}", f.name))
            }
            _ => None,
        };
        (format!("{}_count_{suf}", f.name), entries)
    }

    pub fn next_vars(&self, f: &Field) -> (String, Option<String>) {
        let suf = match self.phase {
            Phase::Once => "v",
            Phase::Commit => "c",
            Phase::ResetCommit => "rc",
        };
        let value = match &f.shape {
            Shape::Next { elem, .. } if elem.width() > 0 => Some(format!("{}_value_{suf}", f.name)),
            _ => None,
        };
        (format!("{}_valid_{suf}", f.name), value)
    }

    /// State value var: register in ONCE, commit version in COMMIT.
    pub fn state_var(&self, f: &Field) -> String {
        match self.phase {
            Phase::Once => format!("{}_q", f.name),
            Phase::Commit => format!("{}_c", f.name),
            Phase::ResetCommit => format!("{}_rc", f.name),
        }
    }

    pub fn poison_init_var(&self, f: &Field) -> String {
        match self.phase {
            Phase::Once => format!("{}_init_q", f.name),
            Phase::Commit => format!("{}_init_c", f.name),
            Phase::ResetCommit => format!("{}_init_rc", f.name),
        }
    }

    pub fn state_ty(&self, f: &Field) -> Ty {
        match &f.shape {
            Shape::State { ty, .. } => ty.clone(),
            Shape::Plain { ty, .. } => ty.clone(),
            _ => Ty::Unit,
        }
    }

    /// Read a whole state/config field as a value. A whole
    /// scalar Poison read is the get() sugar: it asserts the
    /// init bit (D5) and returns the payload. A whole
    /// `[Poison<T>; N]` read packs each element's init bit with
    /// its payload (`{init, payload}` per element, the local
    /// Poison value packing), so indexing the local copy
    /// asserts `poison_init` against the carried bits.
    pub fn read_state_field(&mut self, f: &Field, env: &Env) -> Value {
        match f.class {
            FieldClass::Plain => {
                let ty = self.state_ty(f);
                match &ty {
                    // Config value is the payload; a config
                    // Poison is initialized by construction.
                    Ty::Poison(e) => {
                        let cfg = format!("cfg_{}", f.name);
                        if e.width() == 0 {
                            Value::new("1'b1", ty)
                        } else {
                            Value::new(format!("{{1'b1, {cfg}}}"), ty)
                        }
                    }
                    Ty::Array(elem, n) if matches!(**elem, Ty::Poison(_)) => {
                        let inner = match &**elem {
                            Ty::Poison(e) => (**e).clone(),
                            _ => unreachable!(),
                        };
                        let (elem, n) = ((**elem).clone(), *n);
                        if n == 0 {
                            return Value::new("1'b0", ty);
                        }
                        let cfg = format!("cfg_{}", f.name);
                        let result = self.temp(&ty, None);
                        for i in 0..n {
                            let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                            let payload = self.elem_select(&cfg, &idx, &inner, n);
                            let packed = if inner.width() == 0 {
                                "1'b1".to_string()
                            } else {
                                format!("{{1'b1, {payload}}}")
                            };
                            self.elem_assign(&result.expr.clone(), &idx, &elem, n, &packed);
                        }
                        result
                    }
                    _ => Value::new(format!("cfg_{}", f.name), ty),
                }
            }
            _ => {
                let ty = self.state_ty(f);
                match &ty {
                    Ty::Poison(e) => {
                        let init_var = self.poison_init_var(f);
                        self.assert_cond_class(
                            env, "poison_init",
                            &init_var,
                            &format!(
                                "read of uninit Poison state {} before any write (D5 init assertion)",
                                f.name
                            ),
                        );
                        self.shape("poison-get");
                        Value::new(self.state_var(f), (**e).clone())
                    }
                    Ty::Array(elem, n) if matches!(**elem, Ty::Poison(_)) => {
                        let inner = match &**elem {
                            Ty::Poison(e) => (**e).clone(),
                            _ => unreachable!(),
                        };
                        let (elem, n) = ((**elem).clone(), *n);
                        if n == 0 {
                            return Value::new("1'b0", ty);
                        }
                        let data_var = self.state_var(f);
                        let init_var = self.poison_init_var(f);
                        let result = self.temp(&ty, None);
                        for i in 0..n {
                            let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                            let init_bit = self.elem_select(&init_var, &idx, &Ty::Bool, n);
                            let payload = self.elem_select(&data_var, &idx, &inner, n);
                            let packed = if inner.width() == 0 {
                                init_bit
                            } else {
                                format!("{{{init_bit}, {payload}}}")
                            };
                            self.elem_assign(&result.expr.clone(), &idx, &elem, n, &packed);
                        }
                        self.shape("poison-value");
                        result
                    }
                    _ => Value::new(self.state_var(f), ty),
                }
            }
        }
    }
}

// ============================ expression lowering ============================

impl<'w> Emitter<'w> {
    pub fn lower_expr(
        &mut self,
        e: &Expr,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        match e {
            Expr::Lit(l) => self.lower_lit(l, expected),
            Expr::Path(p) => self.lower_path(p, env, expected),
            Expr::Paren(p) => self.lower_expr(&p.expr, env, expected),
            Expr::Group(g) => self.lower_expr(&g.expr, env, expected),
            Expr::Field(f) => self.lower_field_expr(f, env),
            Expr::Index(ix) => self.lower_index_expr(ix, env),
            Expr::MethodCall(mc) => self.lower_method_call(mc, env, expected),
            Expr::Call(c) => self.lower_call(c, env, expected),
            Expr::Struct(s) => self.lower_struct_lit(s, env, expected),
            Expr::Tuple(t) => {
                let exp_elems: Vec<Ty> = match expected {
                    Some(Ty::Tuple(es)) => es.clone(),
                    _ => Vec::new(),
                };
                let mut parts: Vec<(String, u32)> = Vec::new();
                let mut tys = Vec::new();
                for (i, e) in t.elems.iter().enumerate() {
                    let v = self.lower_expr(e, env, exp_elems.get(i))?;
                    parts.push((v.expr.clone(), v.width()));
                    tys.push(v.ty.clone());
                }
                self.shape("tuple-value");
                // Zero-width elements (unit, ProbeVal) pack no bits.
                Ok(Value::new(concat_typed(&parts), Ty::Tuple(tys)))
            }
            Expr::Array(a) => {
                let (elem_ty, len) = match expected {
                    Some(Ty::Array(e, n)) => (Some((**e).clone()), Some(*n)),
                    _ => (None, None),
                };
                let mut parts: Vec<(String, u32)> = Vec::new();
                let mut et = elem_ty.clone();
                for e in &a.elems {
                    let v = self.lower_expr(e, env, et.as_ref())?;
                    if et.is_none() {
                        et = Some(v.ty.clone());
                    }
                    parts.push((v.expr.clone(), v.width()));
                }
                let et = et.unwrap_or(Ty::Unit);
                let n = len.unwrap_or(parts.len());
                parts.reverse();
                self.shape("array-literal");
                Ok(Value::new(concat_typed(&parts), Ty::Array(Box::new(et), n)))
            }
            Expr::Repeat(r) => {
                let len = self
                    .resolver
                    .const_eval(&r.len, &env.subst)
                    .ok_or_else(|| {
                        EmitError("array repeat length is not constant".into())
                    })? as usize;
                let elem_exp = match expected {
                    Some(Ty::Array(e, _)) => Some((**e).clone()),
                    _ => None,
                };
                let v = self.lower_expr(&r.expr, env, elem_exp.as_ref())?;
                let v = self.materialize(v);
                self.shape("array-literal");
                if len == 0 || v.width() == 0 {
                    return Ok(Value::new(
                        "1'b0",
                        Ty::Array(Box::new(v.ty.clone()), len),
                    ));
                }
                Ok(Value::new(
                    format!("{{{len}{{{}}}}}", v.expr),
                    Ty::Array(Box::new(v.ty.clone()), len),
                ))
            }
            Expr::Unary(u) => self.lower_unary(u, env, expected),
            Expr::Binary(b) => self.lower_binary(b, env, expected),
            Expr::Cast(c) => self.lower_cast(c, env),
            Expr::If(i) => self.lower_if_expr(i, env, expected),
            Expr::Match(m) => self.lower_match_expr(m, env, expected),
            Expr::Block(b) => {
                let saved = env.locals.clone();
                let saved_c = env.const_locals.clone();
                let v = self.lower_block_value(&b.block, env, expected)?;
                env.locals = saved;
                // Keep only consts unchanged inside the block:
                // an outer const local assigned in a match arm /
                // if branch (`res_reg_en = true`) must not be
                // resurrected as its initializer, or a later
                // `else if res_reg_en` const-prunes away.
                env.const_locals.retain(|k, v| saved_c.get(k) == Some(v));
                Ok(v)
            }
            Expr::Assign(a) => {
                self.lower_assign(&a.left, &a.right, None, env)?;
                Ok(Value::bool_lit(true).with_ty(Ty::Unit))
            }
            Expr::Return(r) => {
                self.lower_return(r.expr.as_deref(), env)?;
                Ok(Value::new("1'b0", Ty::Unit))
            }
            Expr::Break(_) => {
                if let Some((brk, _)) = env.loop_flags.last().cloned() {
                    self.flags_may_set.insert(brk.clone());
                    self.line(format!("{brk} = 1'b1;"));
                } else {
                    return err("break outside a loop in synth action");
                }
                Ok(Value::new("1'b0", Ty::Unit))
            }
            Expr::Continue(_) => {
                if let Some((_, cont)) = env.loop_flags.last().cloned() {
                    self.flags_may_set.insert(cont.clone());
                    self.line(format!("{cont} = 1'b1;"));
                } else {
                    return err("continue outside a loop in synth action");
                }
                Ok(Value::new("1'b0", Ty::Unit))
            }
            Expr::Macro(m) => self.lower_macro_expr(m, env, expected),
            Expr::Try(_) => err(
                "`?` operator is banned in synth actions (D7); spell the match/if-let",
            ),
            Expr::Reference(r) => {
                // Value-position reference: read through (helper
                // &/&mut arguments are handled at the call site).
                // A &mut batch/next field or element in value
                // position would snapshot (P5 bare-element /
                // whole-array values) and silently drop writes
                // through it: name it instead.
                if r.mutability.is_some() {
                    if let Some((field_name, _)) = receiver_field(&r.expr, env) {
                        if let Some(field) = self.field_clone(&field_name) {
                            if field.is_batch()
                                || field.class == FieldClass::Next
                            {
                                return err(format!(
                                    "&mut {} in value position is not lowerable (snapshot would drop writes; spell the element method directly, {}[i].push()/drain()/set(), or pass &mut as a helper argument)",
                                    field.name, field.name
                                ));
                            }
                        }
                    }
                }
                self.lower_expr(&r.expr, env, expected)
            }
            Expr::Let(_) => err("let-expression outside if-let condition"),
            Expr::Closure(_) => err(
                "bare closure value in synth action is a named hole (closures lower only as iterator-adapter arguments)",
            ),
            Expr::Range(_) => err("range value outside a for loop"),
            Expr::While(w) => {
                self.lower_while(w, env)?;
                Ok(Value::new("1'b0", Ty::Unit))
            }
            Expr::ForLoop(fl) => {
                self.lower_for(fl, env)?;
                Ok(Value::new("1'b0", Ty::Unit))
            }
            Expr::Loop(l) => {
                self.lower_loop(l, env)?;
                Ok(Value::new("1'b0", Ty::Unit))
            }
            _ => err(format!(
                "expression form `{}` is a named P1 hole",
                e.to_token_stream()
            )),
        }
    }

    fn lower_lit(&mut self, l: &syn::ExprLit, expected: Option<&Ty>) -> Result<Value, EmitError> {
        match &l.lit {
            syn::Lit::Bool(b) => Ok(Value::bool_lit(b.value)),
            syn::Lit::Int(i) => {
                let v = parse_int_lit(i).unwrap_or(0);
                let ty = int_suffix(i)
                    .or_else(|| match expected {
                        Some(t) if t.is_int_like() => Some(t.clone()),
                        _ => None,
                    })
                    .unwrap_or(Ty::Int {
                        w: 32,
                        signed: true,
                    });
                Ok(Value::new(int_literal(v, ty.width()), ty))
            }
            syn::Lit::Float(f) => self.float_lit_value(f, expected),
            syn::Lit::Char(_) => err("char literal is excluded from the synth subset"),
            syn::Lit::Str(_) => err("string literal in synth action (only assert messages)"),
            _ => err("unsupported literal in synth action"),
        }
    }

    fn lower_path(
        &mut self,
        p: &syn::ExprPath,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let segs: Vec<String> = p
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        if segs.len() == 1 {
            let name = &segs[0];
            if let Some(local) = env.locals.get(name).cloned() {
                // Sound-constant local: substitute the literal.
                // This is what lets bounds assertions, branch
                // conditions, and index selects fold in helper
                // loop unrolls (mask/plru/lru walks).
                if env.const_sound.contains(name) {
                    if let Some(v) = env.const_locals.get(name).copied() {
                        if local.ty == Ty::Bool {
                            return Ok(Value::bool_lit(v != 0));
                        }
                        if local.ty.is_int_like() {
                            return Ok(Value::new(
                                int_literal(v, local.ty.width()),
                                local.ty,
                            ));
                        }
                    }
                }
                return Ok(Value::new(local.sv, local.ty));
            }
            if let Some(alias) = env.aliases.get(name).cloned() {
                return self.read_alias(&alias, env);
            }
            if name == "None" {
                if let Some(Ty::Option(elem)) = expected {
                    self.shape("option-value");
                    if elem.width() == 0 {
                        return Ok(Value::new(
                            "1'b0",
                            Ty::Option(elem.clone()),
                        ));
                    }
                    return Ok(Value::new(
                        format!("{{1'b0, {}}}", int_literal(0, elem.width())),
                        Ty::Option(elem.clone()),
                    ));
                }
                return err("None without an expected Option type (annotate the binding)");
            }
            if name == "self" {
                return err("bare `self` value in synth action");
            }
            // Const item / const generic.
            if let Some(v) = env.subst.consts.get(name).copied() {
                let ty = match expected {
                    Some(t) if t.is_int_like() => t.clone(),
                    _ => Ty::Usize,
                };
                return Ok(Value::new(int_literal(v as i128, ty.width()), ty));
            }
            if self.world.consts.contains_key(name) {
                let ce = self.world.consts[name].1.clone();
                if let Some(exp) = expected {
                    let s = self.const_lower(&ce, exp, &env.subst.clone())?;
                    return Ok(Value::new(s, exp.clone()));
                }
                if let Some(v) = self.resolver.const_eval(&ce, &env.subst) {
                    return Ok(Value::new(int_literal(v, 32), Ty::Usize));
                }
                return err(format!("const {name} is not elaboration-constant"));
            }
        }
        // Bits::<W>::ZERO / ONES: width from the turbofish when
        // no expected type carries it (helper bodies).
        if matches!(segs.last().map(|s| s.as_str()), Some("ZERO") | Some("ONES"))
            && segs.iter().any(|s| s == "Bits")
        {
            let w = match expected {
                Some(Ty::Bits { w }) => Some(*w),
                _ => self.resolver.bits_width(&p.path, &env.subst),
            };
            if let Some(w) = w {
                self.shape("bits-construct");
                let v = if segs.last().map(|s| s.as_str()) == Some("ONES") {
                    -1
                } else {
                    0
                };
                return Ok(Value::new(int_literal(v, w), Ty::Bits { w }));
            }
        }
        // Associated float constant (f64::INFINITY,
        // std::f64::consts::PI, ...): packed pattern under
        // the simulation model, named refusal without it.
        if segs.len() >= 2 {
            if let Some((w, bits)) = float_assoc_const(&segs, expected) {
                if !self.cfg.latency_sim_model {
                    return err(format!(
                        "float constant {} is excluded from the synth subset (MVP); opt into EmitConfig::latency_sim_model(true) for the NON-SYNTHESIZABLE simulation model",
                        segs.join("::")
                    ));
                }
                self.shape("float-packed");
                return Ok(Value::new(
                    int_literal(bits as i128, w),
                    Ty::Float { w },
                ));
            }
        }
        // Enum unit variant / Bits::ZERO / qualified const.
        if let Some(exp) = expected {
            let s = self.const_lower(&Expr::Path(p.clone()), exp, &env.subst.clone())?;
            self.shape("enum-value");
            return Ok(Value::new(s, exp.clone()));
        }
        // Associated const without an expected type: declared
        // type from the impl (`let mut st = FpDivSqrtState::IDLE`).
        if segs.len() >= 2 {
            if let Some(ty) = self.infer_ty(&Expr::Path(p.clone()), env) {
                let s = self.const_lower(&Expr::Path(p.clone()), &ty, &env.subst.clone())?;
                self.shape("assoc-const");
                return Ok(Value::new(s, ty));
            }
        }
        // Search enums for a unit variant with this name.
        let vname = segs.last().cloned().unwrap_or_default();
        let enum_name = if segs.len() >= 2 {
            Some(segs[segs.len() - 2].clone())
        } else {
            None
        };
        let mut found: Vec<Ty> = Vec::new();
        for (ename, ed) in &self.world.enums {
            if let Some(en) = &enum_name {
                if en != ename && en != "Self" {
                    continue;
                }
            }
            if ed
                .variants
                .iter()
                .any(|(n, ps)| *n == vname && ps.is_empty())
            {
                let ty = self
                    .resolver
                    .resolve_type(&syn::parse_str::<Type>(ename).unwrap(), &env.subst)
                    .unwrap_or(Ty::Unit);
                found.push(ty);
            }
        }
        if found.len() == 1 {
            let ty = found.into_iter().next().unwrap();
            let s = self.const_lower(&Expr::Path(p.clone()), &ty, &env.subst.clone())?;
            self.shape("enum-value");
            return Ok(Value::new(s, ty));
        }
        err(format!(
            "path `{}` does not resolve to a local, const, or enum variant in the supplied sources",
            p.to_token_stream()
        ))
    }

    pub fn read_alias(&mut self, alias: &Alias, env: &mut Env) -> Result<Value, EmitError> {
        match alias {
            Alias::Local(name) => {
                let local = env
                    .locals
                    .get(name)
                    .cloned()
                    .ok_or_else(|| EmitError(format!("alias local {name} gone")))?;
                Ok(Value::new(local.sv, local.ty))
            }
            Alias::Field(field, idx) => {
                let f = self
                    .field_clone(field)
                    .ok_or_else(|| EmitError(format!("alias field {field} gone")))?;
                match f.class {
                    FieldClass::State | FieldClass::Plain => Ok(self.read_state_field(&f, env)),
                    FieldClass::Pending => {
                        if f.is_batch() {
                            err("bare PendingBatch value (use len()/index/drain)")
                        } else {
                            self.slot_op(&f, idx.clone(), "peek", &[], env, None)
                        }
                    }
                    FieldClass::Next => self.next_op(&f, idx.clone(), "peek", &[], env),
                    FieldClass::Caller => err("bare caller field value"),
                    FieldClass::Probe => err(format!(
                        "probe field {} read in checked code (probe layers, spec §1): probes are observation only",
                        f.name
                    )),
                    FieldClass::Ghost => err(format!(
                        "ghost field {} read in checked code (Tier 2 ghost state): ghost state is formal-only history and is not in the SV path",
                        f.name
                    )),
                }
            }
        }
    }

    fn lower_field_expr(&mut self, f: &syn::ExprField, env: &mut Env) -> Result<Value, EmitError> {
        // self.field
        if let Expr::Path(p) = &*f.base {
            if p.path.is_ident("self") && !env.locals.contains_key("self") {
                if let syn::Member::Named(id) = &f.member {
                    let name = id.to_string();
                    let field = self
                        .field_clone(&name)
                        .ok_or_else(|| EmitError(format!("component has no field {name}")))?;
                    return match field.class {
                        FieldClass::State | FieldClass::Plain => {
                            self.shape("state-read");
                            Ok(self.read_state_field(&field, env))
                        }
                        FieldClass::Pending => {
                            if field.is_batch() {
                                // Bare batch / batch-array value:
                                // per-element {count, entries}
                                // snapshot (P5). Read uses are
                                // exact; mutation through the
                                // snapshot does not write back
                                // (spell &mut self.field[i] helper
                                // alias for that).
                                self.batch_array_value(&field)
                            } else {
                                self.slot_op(&field, None, "peek", &[], env, None)
                            }
                        }
                        FieldClass::Next => {
                            if field.is_single() {
                                self.next_op(&field, None, "peek", &[], env)
                            } else {
                                // Bare next-array value: array of
                                // per-element {valid, payload}
                                // snapshots (P5).
                                self.next_array_value(&field)
                            }
                        }
                        FieldClass::Caller => {
                            err("bare caller field value (use call/try_call/rdy)")
                        }
                        FieldClass::Probe => err(format!(
                            "probe field {name} read in checked code (probe layers, spec §1): probes are observation only and never feed design logic"
                        )),
                        FieldClass::Ghost => err(format!(
                            "ghost field {name} read in checked code (Tier 2 ghost state): ghost state is formal-only history, readable in contracts/invariants/sva! and the test harness, never in design logic or SV emission"
                        )),
                    };
                }
            }
        }
        let base = self.lower_expr(&f.base, env, None)?;
        let base = self.materialize(base);
        match &f.member {
            syn::Member::Named(id) => {
                let name = id.to_string();
                // Enum struct-variant payload field access is not
                // a thing; struct field only.
                let (off, fty) = base.ty.field_slice(&name).ok_or_else(|| {
                    EmitError(format!("type {} has no field {name}", base.ty.describe()))
                })?;
                self.shape("struct-field");
                Ok(Value::new(
                    slice_msb(&base.expr, base.width(), off, fty.width()),
                    fty,
                ))
            }
            syn::Member::Unnamed(idx) => {
                let i = idx.index as usize;
                let (off, fty) = base.ty.tuple_slice(i).ok_or_else(|| {
                    EmitError(format!("type {} has no element .{i}", base.ty.describe()))
                })?;
                self.shape("tuple-field");
                Ok(Value::new(
                    slice_msb(&base.expr, base.width(), off, fty.width()),
                    fty,
                ))
            }
        }
    }

    /// `batch[j]` / `batches[i][j]` entry read: bounds-asserted
    /// against the element's live count, as CL indexing panics
    /// at/beyond `len()`.
    fn batch_entry_read(
        &mut self,
        field: &Field,
        elem_idx: Value,
        entry_idx: Value,
        env: &Env,
    ) -> Result<Value, EmitError> {
        let (elem, cap) = match &field.shape {
            Shape::Batch { elem, cap, .. } => (elem.clone(), *cap),
            _ => return err(format!("field {} is not a PendingBatch", field.name)),
        };
        let elem_idx = if field.is_single() {
            Value::new(int_literal(0, 32), Ty::Usize)
        } else {
            self.elem_idx(field, Some(elem_idx), env, "index")?
        };
        let count_sel = self.batch_count_sel(field, &elem_idx, cap);
        let cw = Ty::count_width(cap) + 1;
        let count_r = self.resize_value(&count_sel, cw, false, 32);
        self.assert_cond_class(
            env, "batch_index",
            &format!("({count_r} > ({}))", entry_idx.expr),
            &format!("batch {} index at/beyond len()", field.name),
        );
        self.shape("batch-entry-read");
        if !field.is_single() {
            self.shape("pending-batch-array");
        }
        let (_, entries_var) = self.batch_vars(field);
        match entries_var {
            Some(ev) => {
                let flat = self.batch_flat_idx(&elem_idx, cap, &entry_idx);
                let sel = self.elem_select(&ev, &flat, &elem, field.elem_len() * cap);
                Ok(Value::new(sel, elem))
            }
            None => Ok(Value::new("1'b0", elem)),
        }
    }

    fn lower_index_expr(&mut self, ix: &syn::ExprIndex, env: &mut Env) -> Result<Value, EmitError> {
        // `self.batches[i][j]`: entry read of a batch-array element.
        if let Expr::Index(inner) = &*ix.expr {
            if let Some((field_name, _)) = receiver_field(&inner.expr, env) {
                if let Some(field) = self.field_clone(&field_name) {
                    if field.is_batch() && !field.is_single() {
                        let i = self.lower_expr(&inner.index, env, Some(&Ty::Usize))?;
                        let i = self.coerce(i, &Ty::Usize)?;
                        let j = self.lower_expr(&ix.index, env, Some(&Ty::Usize))?;
                        let j = self.coerce(j, &Ty::Usize)?;
                        return self.batch_entry_read(&field, i, j, env);
                    }
                }
            }
        }
        // Helper alias bound to a batch element: `batch[j]`.
        if let Expr::Path(p) = &*ix.expr {
            if p.path.segments.len() == 1 {
                if let Some(Alias::Field(field_name, Some(elem_idx))) = env
                    .aliases
                    .get(&p.path.segments[0].ident.to_string())
                    .cloned()
                {
                    if let Some(field) = self.field_clone(&field_name) {
                        if field.is_batch() {
                            let j = self.lower_expr(&ix.index, env, Some(&Ty::Usize))?;
                            let j = self.coerce(j, &Ty::Usize)?;
                            return self.batch_entry_read(&field, elem_idx, j, env);
                        }
                    }
                }
            }
        }
        // self.field[idx] forms first. Nested state/plain
        // reads (`self.lanes[i][a]`) recurse generically: the
        // field form would apply the outer index to the field.
        let nested_state = if matches!(&*ix.expr, Expr::Index(_)) {
            field_ref(&ix.expr, &alias_field_map(env), None)
                .and_then(|(n, _)| self.field_clone(&n))
                .map(|f| matches!(f.class, FieldClass::State | FieldClass::Plain))
                .unwrap_or(false)
        } else {
            false
        };
        if !nested_state {
        if let Some((field_name, _)) = field_ref(&ix.expr, &alias_field_map(env), None) {
            if let Some(field) = self.field_clone(&field_name) {
                let idx = self.lower_expr(&ix.index, env, Some(&Ty::Usize))?;
                let idx = self.coerce(idx, &Ty::Usize)?;
                return match (&field.class, &field.shape) {
                    (FieldClass::Pending, Shape::Pending { .. }) => {
                        self.slot_op(&field, Some(idx), "peek", &[], env, None)
                    }
                    (FieldClass::Pending, Shape::Batch { elem, cap, .. }) => {
                        if field.is_single() {
                            let zero = Value::new(int_literal(0, 32), Ty::Usize);
                            self.batch_entry_read(&field, zero, idx, env)
                        } else {
                            // Bare batch-array element as a
                            // value: {count, entries} snapshot
                            // of element i (P5), bounds-asserted
                            // like any array index. Read uses
                            // (len/iter/as_slice/index/helper
                            // &arg) are exact; mutation through
                            // the snapshot does not write back.
                            let (elem, cap) = (elem.clone(), *cap);
                            let idx = self.elem_idx(&field, Some(idx), env, "index")?;
                            let ty = Ty::Batch(Box::new(elem.clone()), cap);
                            let v = self.batch_snapshot(&field, &idx, &elem, cap, ty);
                            self.shape("pending-batch-array");
                            self.shape("batch-element-snapshot");
                            Ok(v)
                        }
                    }
                    (FieldClass::Next, Shape::Next { .. }) => {
                        self.next_op(&field, Some(idx), "peek", &[], env)
                    }
                    (FieldClass::State, Shape::State { ty, .. }) => {
                        if let Ty::Array(elem, len) = ty {
                            if let Ty::Poison(inner) = &**elem {
                                let (inner, len) = ((**inner).clone(), *len);
                                self.bounds_assert(env, &idx, len, &field.name);
                                let init_var = self.poison_init_var(&field);
                                let init_bit =
                                    self.elem_select(&init_var, &idx, &Ty::Bool, len);
                                self.assert_cond_class(
                                    env, "poison_init",
                                    &init_bit,
                                    &format!(
                                        "read of uninit Poison state {} before any write (D5 init assertion)",
                                        field.name
                                    ),
                                );
                                self.shape("poison-get");
                                let data_var = self.state_var(&field);
                                let sel = self.elem_select(&data_var, &idx, &inner, len);
                                return Ok(Value::new(sel, inner));
                            }
                        }
                        self.index_value(
                            Value::new(self.state_var(&field), ty.clone()),
                            idx,
                            env,
                            &field.name,
                        )
                    },
                    (FieldClass::Plain, Shape::Plain { ty, .. }) => self.index_value(
                        Value::new(format!("cfg_{}", field.name), ty.clone()),
                        idx,
                        env,
                        &field.name,
                    ),
                    _ => err(format!(
                        "indexing field {} of this class is not lowerable",
                        field.name
                    )),
                };
            }
        }
        }
        let base = self.lower_expr(&ix.expr, env, None)?;
        let idx = self.lower_expr(&ix.index, env, Some(&Ty::Usize))?;
        let idx = self.coerce(idx, &Ty::Usize)?;
        self.index_value(base, idx, env, "array")
    }

    pub fn index_value(
        &mut self,
        base: Value,
        idx: Value,
        env: &Env,
        what: &str,
    ) -> Result<Value, EmitError> {
        match &base.ty {
            Ty::Array(elem, len) => {
                let elem = (**elem).clone();
                let len = *len;
                self.bounds_assert(env, &idx, len, what);
                let base = self.materialize(base);
                let sel = self.elem_select(&base.expr, &idx, &elem, len);
                self.shape("array-index");
                match &elem {
                    // Local [Poison<T>; N]: each element packs
                    // {init, payload}, so the index asserts the
                    // carried init bit (poison_init) and returns
                    // the payload, mirroring the field form
                    // `self.field[i]`. `a[i].get()`/`is_init()`/
                    // `set()` are handled at the method-call
                    // site before this unwrap.
                    Ty::Poison(inner) => {
                        let inner = (**inner).clone();
                        let sel_v = self.materialize(Value::new(sel, elem.clone()));
                        let init_bit = slice_msb(&sel_v.expr, sel_v.width(), 0, 1);
                        self.assert_cond_class(
                            env, "poison_init",
                            &init_bit,
                            "read of uninit Poison value before any write (D5 init assertion)",
                        );
                        self.shape("poison-get");
                        Ok(Value::new(
                            slice_msb(&sel_v.expr, sel_v.width(), 1, inner.width()),
                            inner,
                        ))
                    }
                    _ => Ok(Value::new(sel, elem)),
                }
            }
            // Local PendingBatch / drain / slice / iter snapshot:
            // all pack {count, entries}, so indexing bounds-
            // checks against the live count (batch_index), not
            // the capacity. Drain/iter indexing is an emitter
            // extension of the snapshot form (Rust iterators do
            // not implement Index; `it.as_slice()[i]` is the
            // CL-valid spelling and lowers identically).
            Ty::Batch(elem, cap)
            | Ty::Drain(elem, cap)
            | Ty::Slice(elem, cap)
            | Ty::Iter(elem, cap) => {
                let elem = (**elem).clone();
                let cap = *cap;
                let kind = match &base.ty {
                    Ty::Batch(..) => "local PendingBatch",
                    Ty::Drain(..) => "batch drain",
                    Ty::Slice(..) => "batch slice",
                    _ => "batch iterator",
                };
                let base = self.materialize(base);
                let count = self.view_count(&base, cap);
                let cw = Ty::count_width(cap);
                let count_r = self.resize_value(&count, cw, false, 32);
                self.assert_cond_class(
                    env, "batch_index",
                    &format!("({count_r} > ({}))", idx.expr),
                    &format!("{kind} index at/beyond len()"),
                );
                self.shape("batch-entry-read");
                if matches!(base.ty, Ty::Batch(..)) {
                    self.shape("local-batch");
                }
                let entries = self.view_entries(&base, &elem, cap);
                let sel = match entries {
                    Some(ev) if cap > 0 => self.elem_select(&ev, &idx, &elem, cap),
                    _ => "1'b0".to_string(),
                };
                Ok(Value::new(sel, elem))
            }
            _ => err(format!(
                "indexing a value of type {} is not lowerable",
                base.ty.describe()
            )),
        }
    }

    fn lower_unary(
        &mut self,
        u: &syn::ExprUnary,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        match u.op {
            UnOp::Not(_) => {
                let v = self.lower_expr(&u.expr, env, expected)?;
                if v.ty.contains_probe_val() {
                    return err(format!(
                        "probe payload (spec §1): operator ! over {} reads a ProbeVal<T> tag into design logic; probe payload is write/transform-only and excluded from SV/VPP emission",
                        v.ty.describe()
                    ));
                }
                if v.ty.is_float() {
                    return err(
                        "float operator ! in the latency simulation model is a named refusal",
                    );
                }
                let ty = v.ty.clone();
                // Rust `!` is logical not on bool and bitwise
                // not on Bits/integers (`!x` in pop_count_at_least
                // complements the word); SV `!` would truncate
                // to one bit.
                if ty == Ty::Bool {
                    Ok(Value::new(format!("(!({}))", v.expr), ty))
                } else {
                    self.shape("bitwise");
                    Ok(Value::new(format!("(~({}))", v.expr), ty))
                }
            }
            UnOp::Neg(_) => {
                // Fold negative literals.
                if let Expr::Lit(l) = &*u.expr {
                    if let syn::Lit::Int(i) = &l.lit {
                        let val = -parse_int_lit(i).unwrap_or(0);
                        let ty = int_suffix(i)
                            .or_else(|| match expected {
                                Some(t) if t.is_int_like() => Some(t.clone()),
                                _ => None,
                            })
                            .unwrap_or(Ty::Int {
                                w: 32,
                                signed: true,
                            });
                        return Ok(Value::new(int_literal(val, ty.width()), ty));
                    }
                }
                let v = self.lower_expr(&u.expr, env, expected)?;
                match &v.ty {
                    Ty::Float { w } => {
                        // Sign-bit flip: exact for both widths,
                        // NaN payload preserved (Rust -x).
                        let w = *w;
                        let ty = v.ty.clone();
                        let v = self.materialize(v);
                        self.shape("float-packed");
                        Ok(Value::new(
                            format!("{{~{}[{}], {}[{}:0]}}", v.expr, w - 1, v.expr, w - 2),
                            ty,
                        ))
                    }
                    Ty::Bits { .. } => {
                        let ty = v.ty.clone();
                        Ok(Value::new(
                            format!("({} - ({}))", int_literal(0, v.width()), v.expr),
                            ty,
                        ))
                    }
                    Ty::Int { .. } | Ty::Usize | Ty::Isize => {
                        let w = v.width();
                        let vm = self.materialize(v.clone());
                        if v.ty.is_signed() {
                            self.assert_cond_class(
                                env, "overflow",
                                &format!(
                                    "({} != {})",
                                    vm.expr,
                                    int_literal(signed_min(w), w)
                                ),
                                "negation overflow (plain-integer fault, D3)",
                            );
                        } else {
                            // Unsigned negation faults on any
                            // nonzero operand in CL.
                            self.assert_cond_class(
                                env, "overflow",
                                &format!("({} == {})", vm.expr, int_literal(0, w)),
                                "negation overflow (unsigned -x, plain-integer fault, D3)",
                            );
                        }
                        self.shape("overflow-assertion");
                        let ty = v.ty.clone();
                        Ok(Value::new(
                            format!("({} - ({}))", int_literal(0, w), v.expr),
                            ty,
                        ))
                    }
                    _ => err("negation of a non-integer value"),
                }
            }
            UnOp::Deref(_) => {
                // *alias / *peek_mut() / *local
                if let Expr::Path(p) = &*u.expr {
                    if p.path.segments.len() == 1 {
                        let name = p.path.segments[0].ident.to_string();
                        if let Some(alias) = env.aliases.get(&name).cloned() {
                            return self.read_alias(&alias, env);
                        }
                    }
                }
                self.lower_expr(&u.expr, env, expected)
            }
            _ => err("unsupported unary operator in synth action"),
        }
    }

    fn lower_cast(&mut self, c: &syn::ExprCast, env: &mut Env) -> Result<Value, EmitError> {
        let target = self.resolver.resolve_type(&c.ty, &env.subst)?;
        // Enum -> int discriminant.
        let src = self.lower_expr(&c.expr, env, None)?;
        if src.ty.contains_probe_val() || target.contains_probe_val() {
            return err(format!(
                "probe payload (spec §1): cast from {} to {} would read or launder a ProbeVal<T> tag; probe payload is write/transform-only and excluded from SV/VPP emission",
                src.ty.describe(),
                target.describe()
            ));
        }
        if let Ty::Enum { .. } = &src.ty {
            let (tag_w, payload_w) = src.ty.enum_parts().unwrap();
            let src_m = self.materialize(src);
            let tag = if tag_w == 0 {
                "1'b0".to_string()
            } else {
                slice_msb(&src_m.expr, src_m.width(), 0, tag_w)
            };
            let _ = payload_w;
            let v = Value::new(
                tag,
                Ty::Int {
                    w: tag_w.max(1),
                    signed: false,
                },
            );
            self.shape("enum-discriminant-cast");
            return self.coerce(v, &target);
        }
        if src.ty.is_float() || target.is_float() {
            self.shape("cast");
            return match (&src.ty, &target) {
                (Ty::Float { w: a }, Ty::Float { w: b }) if a == b => Ok(src),
                (Ty::Float { w: 32 }, Ty::Float { w: 64 })
                | (Ty::Float { w: 64 }, Ty::Float { w: 32 }) => {
                    Err(self.f32_sim_refusal("cast to/from f64"))
                }
                (Ty::Float { .. }, _) => err(format!(
                    "float cast to {} in the latency simulation model is a named refusal (Rust float->int saturates with NaN -> 0, which Verilog $rtoi does not spell; use the autosynth registry fcvt path or a blackbox FP unit)",
                    target.describe()
                )),
                (_, Ty::Float { w: 32 }) => Err(self.f32_sim_refusal("cast from integer")),
                (_, Ty::Float { w: 64 }) => self.int_to_f64(src),
                _ => err(format!(
                    "cast to {} is not lowerable in the synth subset",
                    target.describe()
                )),
            };
        }
        if target.is_int_like() || target == Ty::Bool {
            self.shape("cast");
            return self.coerce(src, &target);
        }
        err(format!(
            "cast to {} is not lowerable in the synth subset",
            target.describe()
        ))
    }

    /// Both-operands-constant fold for binary ops. Returns
    /// None when either operand is not a literal or the
    /// operation would fault in CL (plain overflow, div/rem
    /// by zero or MIN/-1, shift amount out of range): the
    /// unfolder path then emits the fault assertion, so a
    /// fold never hides a fault.
    fn fold_const_binary(&self, op: BinOp, lhs: &Value, rhs: &Value) -> Option<Value> {
        let ty = &lhs.ty;
        if !(ty.is_int_like() || *ty == Ty::Bool) {
            return None;
        }
        let w = ty.width().max(1);
        if w >= 127 {
            return None;
        }
        let lc = const_of_expr(&lhs.expr)?;
        let rc = const_of_expr(&rhs.expr)?;
        let signed = ty.is_signed();
        let interp = |v: i128, w: u32, signed: bool| -> i128 {
            if signed && v >= (1i128 << (w - 1)) {
                v - (1i128 << w)
            } else {
                v
            }
        };
        let l = interp(lc, w, signed);
        let (min, max) = if signed {
            (-(1i128 << (w - 1)), (1i128 << (w - 1)) - 1)
        } else {
            (0, (1i128 << w) - 1)
        };
        let lit = |v: i128| Value::new(int_literal(v, w), ty.clone());
        match op {
            BinOp::Eq(_) => Some(Value::bool_lit(lc == rc)),
            BinOp::Ne(_) => Some(Value::bool_lit(lc != rc)),
            BinOp::Lt(_) | BinOp::Le(_) | BinOp::Gt(_) | BinOp::Ge(_) => {
                let r = interp(rc, w, signed);
                Some(Value::bool_lit(match op {
                    BinOp::Lt(_) => l < r,
                    BinOp::Le(_) => l <= r,
                    BinOp::Gt(_) => l > r,
                    _ => l >= r,
                }))
            }
            BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_) => {
                let r = interp(rc, w, signed);
                let v = match op {
                    BinOp::Add(_) => l.checked_add(r)?,
                    BinOp::Sub(_) => l.checked_sub(r)?,
                    _ => l.checked_mul(r)?,
                };
                if matches!(ty, Ty::Bits { .. }) {
                    // Bits arithmetic wraps by definition.
                    Some(lit(v))
                } else if v < min || v > max {
                    None
                } else {
                    Some(lit(v))
                }
            }
            BinOp::Div(_) | BinOp::Rem(_) => {
                let r = interp(rc, w, signed);
                if r == 0 || (l == min && r == -1) {
                    return None;
                }
                Some(lit(if matches!(op, BinOp::Div(_)) {
                    l / r
                } else {
                    l % r
                }))
            }
            BinOp::BitAnd(_) => Some(lit(lc & rc)),
            BinOp::BitOr(_) => Some(lit(lc | rc)),
            BinOp::BitXor(_) => Some(lit(lc ^ rc)),
            BinOp::Shl(_) | BinOp::Shr(_) => {
                // Shift amount is the rhs in its own type.
                let rw = rhs.ty.width().max(1);
                let amt = interp(rc, rw, rhs.ty.is_signed());
                if amt < 0 || amt >= w as i128 {
                    return None;
                }
                let amt = amt as u32;
                if matches!(op, BinOp::Shl(_)) {
                    Some(lit(lc << amt))
                } else if signed {
                    Some(lit(l >> amt))
                } else {
                    Some(lit(lc >> amt))
                }
            }
            _ => None,
        }
    }

    fn lower_binary(
        &mut self,
        b: &syn::ExprBinary,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        match b.op {
            BinOp::And(_) | BinOp::Or(_) => {
                // Short-circuit: RHS side effects gated on LHS.
                let lhs = self.lower_expr(&b.left, env, Some(&Ty::Bool))?;
                let lhs = self.coerce(lhs, &Ty::Bool)?;
                let result = self.temp(&Ty::Bool, Some(&lhs.expr.clone()));
                let cond = if matches!(b.op, BinOp::And(_)) {
                    result.expr.clone()
                } else {
                    format!("(!{})", result.expr)
                };
                self.line(format!("if ({cond}) begin"));
                self.indent += 1;
                env.push_const_scope();
                let rhs = self.lower_expr(&b.right, env, Some(&Ty::Bool))?;
                env.pop_const_scope();
                let rhs = self.coerce(rhs, &Ty::Bool)?;
                self.line(format!("{} = {};", result.expr, rhs.expr));
                self.indent -= 1;
                self.line("end");
                self.shape("short-circuit");
                return Ok(result);
            }
            BinOp::AddAssign(_)
            | BinOp::SubAssign(_)
            | BinOp::MulAssign(_)
            | BinOp::DivAssign(_)
            | BinOp::RemAssign(_)
            | BinOp::BitAndAssign(_)
            | BinOp::BitOrAssign(_)
            | BinOp::BitXorAssign(_)
            | BinOp::ShlAssign(_)
            | BinOp::ShrAssign(_) => {
                let op = match b.op {
                    BinOp::AddAssign(_) => BinOp::Add(Default::default()),
                    BinOp::SubAssign(_) => BinOp::Sub(Default::default()),
                    BinOp::MulAssign(_) => BinOp::Mul(Default::default()),
                    BinOp::DivAssign(_) => BinOp::Div(Default::default()),
                    BinOp::RemAssign(_) => BinOp::Rem(Default::default()),
                    BinOp::BitAndAssign(_) => BinOp::BitAnd(Default::default()),
                    BinOp::BitOrAssign(_) => BinOp::BitOr(Default::default()),
                    BinOp::BitXorAssign(_) => BinOp::BitXor(Default::default()),
                    BinOp::ShlAssign(_) => BinOp::Shl(Default::default()),
                    _ => BinOp::Shr(Default::default()),
                };
                self.lower_assign(&b.left, &b.right, Some(op), env)?;
                return Ok(Value::new("1'b0", Ty::Unit));
            }
            _ => {}
        }
        let is_compare = matches!(
            b.op,
            BinOp::Eq(_) | BinOp::Ne(_) | BinOp::Lt(_) | BinOp::Le(_) | BinOp::Gt(_) | BinOp::Ge(_)
        );
        let is_shift = matches!(b.op, BinOp::Shl(_) | BinOp::Shr(_));
        // Operand type inference: expected for arithmetic, else
        // from whichever side is typed (literal adapts).
        let lhs = self.lower_expr(&b.left, env, if is_compare { None } else { expected })?;
        let rhs_expected = if is_shift {
            None
        } else if lhs.ty.is_int_like() || lhs.ty == Ty::Bool {
            Some(lhs.ty.clone())
        } else {
            Some(lhs.ty.clone())
        };
        let rhs = self.lower_expr(&b.right, env, rhs_expected.as_ref())?;
        // If lhs was a bare literal (i32) and rhs is typed, retype.
        let (lhs, rhs) = if !is_shift
            && lhs.ty != rhs.ty
            && (lhs.ty.is_int_like() || lhs.ty == Ty::Bool)
            && (rhs.ty.is_int_like() || rhs.ty == Ty::Bool)
        {
            // Prefer the wider / non-literal type: coerce lhs to
            // rhs type when lhs is a literal expression.
            if const_of_expr(&lhs.expr).is_some() && const_of_expr(&rhs.expr).is_none() {
                let l = self.coerce(lhs, &rhs.ty.clone())?;
                (l, rhs)
            } else {
                let r = self.coerce(rhs, &lhs.ty.clone())?;
                (lhs, r)
            }
        } else {
            (lhs, rhs)
        };
        // Probe payload (spec §1): no arithmetic, comparison,
        // or bitwise op over a ProbeVal-carrying value — the
        // tag is excluded from SV and must not feed logic
        // (nor silently drop out of a struct comparison).
        if lhs.ty.contains_probe_val() || rhs.ty.contains_probe_val() {
            return err(format!(
                "probe payload (spec §1): operator over {} / {} reads a ProbeVal<T> tag into design logic; probe payload is write/transform-only (ProbeVal::new, propagation, wrapping_add/wrapping_sub) and excluded from SV/VPP emission",
                lhs.ty.describe(),
                rhs.ty.describe()
            ));
        }
        if lhs.ty.is_float() || rhs.ty.is_float() {
            return self.float_binary_values(lhs, rhs, b.op);
        }
        if is_compare && (lhs.ty.contains_float() || rhs.ty.contains_float()) {
            return err(format!(
                "comparison of {} containing a float in the latency simulation model is a named refusal (packed bit equality is not float equality for NaN / signed zero; compare the float fields)",
                lhs.ty.describe()
            ));
        }
        let ty = lhs.ty.clone();
        let w = ty.width().max(1);
        let op_str = match b.op {
            BinOp::Add(_) => "+",
            BinOp::Sub(_) => "-",
            BinOp::Mul(_) => "*",
            BinOp::Div(_) => "/",
            BinOp::Rem(_) => "%",
            BinOp::BitAnd(_) => "&",
            BinOp::BitOr(_) => "|",
            BinOp::BitXor(_) => "^",
            BinOp::Shl(_) => "<<",
            BinOp::Shr(_) => ">>",
            BinOp::Eq(_) => "==",
            BinOp::Ne(_) => "!=",
            BinOp::Lt(_) => "<",
            BinOp::Le(_) => "<=",
            BinOp::Gt(_) => ">",
            BinOp::Ge(_) => ">=",
            _ => return err("unsupported binary operator in synth action"),
        };
        if let Some(v) = self.fold_const_binary(b.op, &lhs, &rhs) {
            if matches!(b.op, BinOp::Div(_) | BinOp::Rem(_)) {
                self.record_divmod(env, b, &lhs, &rhs);
            }
            self.shape(if is_compare {
                "comparison"
            } else if is_shift {
                "shift"
            } else {
                "arithmetic"
            });
            return Ok(v);
        }
        if is_compare {
            if lhs.ty != rhs.ty {
                return err(format!(
                    "comparison between {} and {} (emitter type inference limit)",
                    lhs.ty.describe(),
                    rhs.ty.describe()
                ));
            }
            // Constant-fold unsigned comparisons that are
            // decided by the type range (`level < DEPTH` at
            // DEPTH=0, `x >= 0`): the literal form is a
            // Verilator UNSIGNED warning-as-error, and the
            // folded form is the exact semantics. Both-constant
            // unsigned comparisons fold likewise.
            if !ty.is_signed() && ty.is_int_like() && w < 128 {
                let max: i128 = (1i128 << w) - 1;
                let lc = const_of_expr(&lhs.expr);
                let rc = const_of_expr(&rhs.expr);
                let folded = match (lc, rc) {
                    (Some(l), Some(r)) => Some(match b.op {
                        BinOp::Eq(_) => l == r,
                        BinOp::Ne(_) => l != r,
                        BinOp::Lt(_) => l < r,
                        BinOp::Le(_) => l <= r,
                        BinOp::Gt(_) => l > r,
                        _ => l >= r,
                    }),
                    (None, Some(0)) => match b.op {
                        BinOp::Lt(_) => Some(false),
                        BinOp::Ge(_) => Some(true),
                        _ => None,
                    },
                    (None, Some(r)) if r == max => match b.op {
                        BinOp::Le(_) => Some(true),
                        BinOp::Gt(_) => Some(false),
                        _ => None,
                    },
                    (Some(0), None) => match b.op {
                        BinOp::Le(_) => Some(true),
                        BinOp::Gt(_) => Some(false),
                        _ => None,
                    },
                    (Some(l), None) if l == max => match b.op {
                        BinOp::Ge(_) => Some(true),
                        BinOp::Lt(_) => Some(false),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(v) = folded {
                    self.shape("comparison");
                    return Ok(Value::bool_lit(v));
                }
            }
            let expr = if ty.is_signed() && matches!(ty, Ty::Int { .. } | Ty::Isize) {
                format!("($signed({}) {op_str} $signed({}))", lhs.expr, rhs.expr)
            } else {
                format!("(({}) {op_str} ({}))", lhs.expr, rhs.expr)
            };
            self.shape("comparison");
            return Ok(Value::new(expr, Ty::Bool));
        }
        if is_shift {
            if matches!(ty, Ty::Int { .. } | Ty::Usize | Ty::Isize) {
                self.shift_assert(env, &rhs, w);
            }
            let expr = if ty.is_signed() && matches!(b.op, BinOp::Shr(_)) {
                format!("($signed({}) >>> ({}))", lhs.expr, rhs.expr)
            } else {
                format!("(({}) {op_str} ({}))", lhs.expr, rhs.expr)
            };
            self.shape("shift");
            // Result must be exactly w bits when assigned; wrap in
            // a temp so context width cannot extend it.
            let t = self.temp(&ty, Some(&expr));
            return Ok(t);
        }
        match b.op {
            BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_) => {
                if matches!(ty, Ty::Int { .. } | Ty::Usize | Ty::Isize) {
                    self.overflow_assert(env, &lhs, &rhs, b.op);
                }
                self.shape("arithmetic");
                let expr = format!("(({}) {op_str} ({}))", lhs.expr, rhs.expr);
                let t = self.temp(&ty, Some(&expr));
                Ok(t)
            }
            BinOp::Div(_) | BinOp::Rem(_) => {
                self.record_divmod(env, b, &lhs, &rhs);
                self.divmod_asserts(env, &lhs, &rhs);
                self.shape("divmod");
                let expr = if ty.is_signed() {
                    format!("($signed({}) {op_str} $signed({}))", lhs.expr, rhs.expr)
                } else {
                    format!("(({}) {op_str} ({}))", lhs.expr, rhs.expr)
                };
                let t = self.temp(&ty, Some(&expr));
                Ok(t)
            }
            BinOp::BitAnd(_) | BinOp::BitOr(_) | BinOp::BitXor(_) => {
                if ty == Ty::Bool {
                    // Non-short-circuit bool op.
                    let expr = format!("(({}) {op_str} ({}))", lhs.expr, rhs.expr);
                    return Ok(Value::new(expr, Ty::Bool));
                }
                self.shape("bitwise");
                let expr = format!("(({}) {op_str} ({}))", lhs.expr, rhs.expr);
                let t = self.temp(&ty, Some(&expr));
                Ok(t)
            }
            _ => err("unsupported binary operator in synth action"),
        }
    }

    fn overflow_assert(&mut self, env: &Env, lhs: &Value, rhs: &Value, op: BinOp) {
        let ty = &lhs.ty;
        let w = ty.width();
        let ext_w = if matches!(op, BinOp::Mul(_)) {
            2 * w + 2
        } else {
            w + 2
        };
        let l_ext = self.resize_value(&lhs.expr, w, ty.is_signed(), ext_w);
        let r_ext = self.resize_value(&rhs.expr, w, ty.is_signed(), ext_w);
        let op_str = match op {
            BinOp::Add(_) => "+",
            BinOp::Sub(_) => "-",
            _ => "*",
        };
        let ext_ty = Ty::Int {
            w: ext_w,
            signed: true,
        };
        let ext = self.temp(
            &ext_ty,
            Some(&format!("($signed({l_ext}) {op_str} $signed({r_ext}))")),
        );
        let signed = ty.is_signed();
        // Signed literals via $signed: a bare unsigned literal
        // would make the comparison unsigned (and constant).
        let cond = if !signed {
            // Lower bound too: unsigned subtraction underflow
            // is negative in the extended width.
            format!(
                "($signed({}) >= $signed({})) && ($signed({}) <= $signed({}))",
                ext.expr,
                int_bound_literal(w, false, true, ext_w),
                ext.expr,
                int_bound_literal(w, false, false, ext_w)
            )
        } else {
            format!(
                "($signed({}) >= $signed({})) && ($signed({}) <= $signed({}))",
                ext.expr,
                int_bound_literal(w, true, true, ext_w),
                ext.expr,
                int_bound_literal(w, true, false, ext_w)
            )
        };
        self.assert_cond_class(
            env, "overflow",
            &cond,
            "plain-integer overflow (fault in CL, wraps in SV; D3 assertion)",
        );
        self.shape("overflow-assertion");
    }

    fn record_divmod(&mut self, env: &Env, b: &syn::ExprBinary, lhs: &Value, rhs: &Value) {
        let source = format!(
            "{} {} {}",
            b.left.to_token_stream(),
            if matches!(b.op, BinOp::Div(_)) {
                "/"
            } else {
                "%"
            },
            b.right.to_token_stream()
        );
        self.record_divmod_source(
            env,
            matches!(b.op, BinOp::Div(_)),
            lhs.width(),
            const_of_expr(&rhs.expr).is_some(),
            source,
        );
    }

    /// D4 cost recording for div/mod forms without an
    /// `ExprBinary` (compound assign, wrapping_/checked_ methods):
    /// every divider site belongs in the mandatory cost report.
    fn record_divmod_source(
        &mut self,
        env: &Env,
        is_div: bool,
        operand_width: u32,
        divisor_const: bool,
        source: String,
    ) {
        let key = format!("{}|{source}", env.action);
        if self.cost_seen.insert(key) {
            self.cost.push(DivModSite {
                component: self.model.def.name.clone(),
                action: env.action.clone(),
                op: if is_div { DivModOp::Div } else { DivModOp::Mod },
                operand_width: Some(operand_width),
                divisor_const: Some(divisor_const),
                source,
            });
        }
    }

    /// Assign an if/match/block result temp, guarded by the
    /// enclosing helper's done flag: an early `return` inside a
    /// branch/arm sets done and the return var, and the branch's
    /// trailing value must not overwrite it (fp_divsqrt_setup
    /// special-case phase 2 was clobbered by the arm's IDLE
    /// trailing state).
    fn assign_result(&mut self, result: &str, value: &str, env: &Env) {
        match &env.done_flag {
            Some(done) if self.flags_may_set.contains(done) => {
                self.line(format!("if (!{done}) {result} = {value};"))
            }
            _ => self.line(format!("{result} = {value};")),
        }
    }

    fn lower_if_expr(
        &mut self,
        i: &syn::ExprIf,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        // if let Pat = expr { .. } else { .. }
        if let Expr::Let(let_e) = &*i.cond {
            let scrut = self.lower_expr(&let_e.expr, env, None)?;
            let scrut = self.materialize(scrut);
            let cond = self.pattern_cond(&let_e.pat, &scrut, env)?;
            let result_ty = expected.cloned().unwrap_or(Ty::Unit);
            let result = self.temp(&result_ty, None);
            self.line(format!("if ({cond}) begin"));
            self.indent += 1;
            env.push_const_scope();
            let saved = env.locals.clone();
            self.bind_pattern(&let_e.pat, &scrut, env)?;
            let v = self.lower_block_value(&i.then_branch, env, expected)?;
            env.pop_const_scope();
            if result_ty.width() > 0 {
                let v = self.coerce(v, &result_ty)?;
                self.assign_result(&result.expr.clone(), &v.expr.clone(), env);
            }
            env.locals = saved;
            self.indent -= 1;
            if let Some((_, els)) = &i.else_branch {
                self.line("end else begin");
                self.indent += 1;
                env.push_const_scope();
                let v = self.lower_expr(els, env, expected)?;
                env.pop_const_scope();
                if result_ty.width() > 0 {
                    let v = self.coerce(v, &result_ty)?;
                    self.assign_result(&result.expr.clone(), &v.expr.clone(), env);
                }
                self.indent -= 1;
            }
            self.line("end");
            self.shape("if-let");
            return Ok(result);
        }
        // Elaboration-constant condition (const generic flag /
        // width comparison): lower only the taken branch, so a
        // dead branch's unlowerable loop/helper never blocks
        // emission (`if DADDA { dadda_target(..) } else { .. }`).
        if let Some(cv) = self.eval_const_sound(&i.cond, env) {
            self.shape("if-expr");
            if cv != 0 {
                return self.lower_block_value(&i.then_branch, env, expected);
            }
            return match &i.else_branch {
                Some((_, els)) => self.lower_expr(els, env, expected),
                None => Ok(Value::new("1'b0", Ty::Unit)),
            };
        }
        let cond = self.lower_expr(&i.cond, env, Some(&Ty::Bool))?;
        let cond = self.coerce(cond, &Ty::Bool)?;
        let result_ty = match expected {
            Some(t) => t.clone(),
            None => {
                // Join branch types: `(0, 0)` vs `(e, m: u128)`
                // must not take the literal branch's i32s.
                let then_ty = self.infer_block_ty(&i.then_branch, env);
                let else_ty = i
                    .else_branch
                    .as_ref()
                    .and_then(|(_, e)| self.infer_ty(e, env));
                match (then_ty, else_ty) {
                    (Some(a), Some(b)) => join_ty(&a, &b),
                    (a, b) => a.or(b).unwrap_or(Ty::Unit),
                }
            }
        };
        let branch_expected = if expected.is_some() || result_ty != Ty::Unit {
            Some(result_ty.clone())
        } else {
            None
        };
        let result = self.temp(&result_ty, None);
        self.line(format!("if ({}) begin", cond.expr));
        self.indent += 1;
        env.push_const_scope();
        let saved = env.locals.clone();
        let v = self.lower_block_value(&i.then_branch, env, branch_expected.as_ref())?;
        env.pop_const_scope();
        if result_ty.width() > 0 {
            let v = self.coerce(v, &result_ty)?;
            self.line(format!("{} = {};", result.expr, v.expr));
        }
        env.locals = saved;
        self.indent -= 1;
        if let Some((_, els)) = &i.else_branch {
            self.line("end else begin");
            self.indent += 1;
            env.push_const_scope();
            let v = self.lower_expr(els, env, branch_expected.as_ref())?;
            env.pop_const_scope();
            if result_ty.width() > 0 {
                let v = self.coerce(v, &result_ty)?;
                self.assign_result(&result.expr.clone(), &v.expr.clone(), env);
            }
            self.indent -= 1;
        }
        self.line("end");
        self.shape("if-expr");
        Ok(result)
    }

    fn lower_match_expr(
        &mut self,
        m: &syn::ExprMatch,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let scrut = self.lower_expr(&m.expr, env, None)?;
        let scrut = self.materialize(scrut);
        let result_ty = match expected {
            Some(t) => t.clone(),
            None => m
                .arms
                .iter()
                .filter_map(|a| self.infer_ty(&a.body, env))
                .reduce(|a, b| join_ty(&a, &b))
                .unwrap_or(Ty::Unit),
        };
        let arm_expected = if expected.is_some() || result_ty != Ty::Unit {
            Some(result_ty.clone())
        } else {
            None
        };
        let result = self.temp(&result_ty, None);
        let mut first = true;
        for arm in &m.arms {
            if arm.guard.is_some() {
                return err(
                    "match guard in synth action is excluded by the subset (rewrite as nested if)",
                );
            }
            let cond = self.pattern_cond(&arm.pat, &scrut, env)?;
            if first {
                self.line(format!("if ({cond}) begin"));
                first = false;
            } else {
                self.line(format!("end else if ({cond}) begin"));
            }
            self.indent += 1;
            env.push_const_scope();
            let saved = env.locals.clone();
            self.bind_pattern(&arm.pat, &scrut, env)?;
            let v = self.lower_expr(&arm.body, env, arm_expected.as_ref())?;
            env.pop_const_scope();
            if result_ty.width() > 0 {
                let v = self.coerce(v, &result_ty)?;
                self.assign_result(&result.expr.clone(), &v.expr.clone(), env);
            }
            env.locals = saved;
            self.indent -= 1;
        }
        if !first {
            self.line("end else begin");
            self.indent += 1;
            // Exhaustiveness is rustc-checked; unreachable arm is
            // an assertion, not silent fallthrough.
            self.assert_cond_class(
                env, "match_fallthrough",
                "1'b0",
                "match fell through (non-exhaustive in SV lowering)",
            );
            self.indent -= 1;
            self.line("end");
        }
        self.shape("match");
        Ok(result)
    }

    /// Pure condition expression for a pattern against a
    /// materialized scrutinee value.
    pub fn pattern_cond(
        &mut self,
        pat: &Pat,
        scrut: &Value,
        env: &mut Env,
    ) -> Result<String, EmitError> {
        match pat {
            Pat::Wild(_) | Pat::Ident(_) => Ok("1'b1".into()),
            Pat::Paren(p) => self.pattern_cond(&p.pat, scrut, env),
            Pat::Reference(r) => self.pattern_cond(&r.pat, scrut, env),
            Pat::Lit(l) => {
                let v = self.lower_expr(
                    &Expr::Lit(syn::ExprLit {
                        attrs: vec![],
                        lit: l.lit.clone(),
                    }),
                    env,
                    Some(&scrut.ty),
                )?;
                Ok(format!("(({}) == ({}))", scrut.expr, v.expr))
            }
            Pat::Path(p) => {
                let name = path_last(&p.path);
                if name == "None" {
                    if let Ty::Option(_) = scrut.ty {
                        let valid = slice_msb(&scrut.expr, scrut.width(), 0, 1);
                        return Ok(format!("(!{valid})"));
                    }
                }
                // Enum unit variant.
                if let Ty::Enum { variants, .. } = &scrut.ty {
                    if let Some(pos) = variants.iter().position(|(n, _)| *n == name) {
                        let (tag_w, _) = scrut.ty.enum_parts().unwrap();
                        if tag_w == 0 {
                            return Ok("1'b1".into());
                        }
                        let tag = slice_msb(&scrut.expr, scrut.width(), 0, tag_w);
                        return Ok(format!("({tag} == {})", int_literal(pos as i128, tag_w)));
                    }
                }
                err(format!(
                    "pattern path `{}` does not match scrutinee type {}",
                    p.to_token_stream(),
                    scrut.ty.describe()
                ))
            }
            Pat::TupleStruct(ts) => {
                let name = path_last(&ts.path);
                if name == "Some" {
                    if let Ty::Option(elem) = &scrut.ty {
                        let valid = slice_msb(&scrut.expr, scrut.width(), 0, 1);
                        let inner = Value::new(
                            slice_msb(&scrut.expr, scrut.width(), 1, elem.width()),
                            (**elem).clone(),
                        );
                        if let Some(p0) = ts.elems.first() {
                            let c = self.pattern_cond(p0, &inner, env)?;
                            return Ok(format!("({valid} && {c})"));
                        }
                        return Ok(valid);
                    }
                }
                if let Ty::Enum { variants, .. } = &scrut.ty {
                    if let Some(pos) = variants.iter().position(|(n, _)| *n == name) {
                        let (tag_w, payload_w) = scrut.ty.enum_parts().unwrap();
                        let mut conds = Vec::new();
                        if tag_w > 0 {
                            let tag = slice_msb(&scrut.expr, scrut.width(), 0, tag_w);
                            conds.push(format!("({tag} == {})", int_literal(pos as i128, tag_w)));
                        }
                        // Payload fields right-aligned: field i at
                        // offset tag_w + (payload_w - used) + prefix.
                        let payload_tys = variants[pos].1.clone();
                        let used: u32 = payload_tys.iter().map(|t| t.width()).sum();
                        let mut off = tag_w + (payload_w - used);
                        for (p, pt) in ts.elems.iter().zip(payload_tys.iter()) {
                            let fv = Value::new(
                                slice_msb(&scrut.expr, scrut.width(), off, pt.width()),
                                pt.clone(),
                            );
                            conds.push(self.pattern_cond(p, &fv, env)?);
                            off += pt.width();
                        }
                        return Ok(format!("({})", conds.join(" && ")));
                    }
                }
                if let Ty::Struct { fields, .. } = &scrut.ty {
                    // Tuple struct pattern.
                    let mut conds = Vec::new();
                    let mut off = 0;
                    for (p, (_, ft)) in ts.elems.iter().zip(fields.iter()) {
                        let fv = Value::new(
                            slice_msb(&scrut.expr, scrut.width(), off, ft.width()),
                            ft.clone(),
                        );
                        conds.push(self.pattern_cond(p, &fv, env)?);
                        off += ft.width();
                    }
                    return Ok(format!("({})", conds.join(" && ")));
                }
                err(format!(
                    "tuple-struct pattern `{}` against {} is not lowerable",
                    ts.to_token_stream(),
                    scrut.ty.describe()
                ))
            }
            Pat::Struct(s) => {
                let name = path_last(&s.path);
                if let Ty::Enum { variants, .. } = &scrut.ty {
                    if let Some(pos) = variants.iter().position(|(n, _)| *n == name) {
                        let (tag_w, _) = scrut.ty.enum_parts().unwrap();
                        if tag_w == 0 {
                            return Ok("1'b1".into());
                        }
                        let tag = slice_msb(&scrut.expr, scrut.width(), 0, tag_w);
                        return Ok(format!("({tag} == {})", int_literal(pos as i128, tag_w)));
                    }
                }
                Ok("1'b1".into())
            }
            Pat::Tuple(t) => {
                let mut conds = Vec::new();
                if let Ty::Tuple(es) = &scrut.ty {
                    let mut off = 0;
                    for (p, et) in t.elems.iter().zip(es.iter()) {
                        let fv = Value::new(
                            slice_msb(&scrut.expr, scrut.width(), off, et.width()),
                            et.clone(),
                        );
                        conds.push(self.pattern_cond(p, &fv, env)?);
                        off += et.width();
                    }
                    return Ok(format!("({})", conds.join(" && ")));
                }
                err("tuple pattern against non-tuple scrutinee")
            }
            Pat::Or(o) => {
                let mut conds = Vec::new();
                for p in &o.cases {
                    conds.push(self.pattern_cond(p, scrut, env)?);
                }
                Ok(format!("({})", conds.join(" || ")))
            }
            Pat::Range(_) => err("range pattern in synth action is a named P1 hole"),
            Pat::Slice(_) => err("slice pattern in synth action is a named P1 hole"),
            _ => err(format!(
                "pattern form `{}` is a named P1 hole",
                pat.to_token_stream()
            )),
        }
    }

    /// Bind pattern variables from a materialized scrutinee.
    pub fn bind_pattern(
        &mut self,
        pat: &Pat,
        scrut: &Value,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        match pat {
            Pat::Wild(_) | Pat::Lit(_) | Pat::Path(_) => Ok(()),
            Pat::Ident(id) => {
                let name = id.ident.to_string();
                *self.local_epoch.entry(name.clone()).or_insert(0) += 1;
                if name != "_" {
                    let sv = self.new_var(&name, &scrut.ty);
                    if scrut.width() > 0 {
                        self.line(format!("{sv} = {};", scrut.expr));
                    }
                    env.const_locals.remove(&name);
                    env.const_sound.remove(&name);
                    env.upper_bounds.remove(&name);
                    env.locals.insert(
                        name,
                        Local {
                            sv,
                            ty: scrut.ty.clone(),
                        },
                    );
                }
                if let Some((_, sub)) = &id.subpat {
                    self.bind_pattern(sub, scrut, env)?;
                }
                Ok(())
            }
            Pat::Paren(p) => self.bind_pattern(&p.pat, scrut, env),
            Pat::Reference(r) => self.bind_pattern(&r.pat, scrut, env),
            Pat::TupleStruct(ts) => {
                let name = path_last(&ts.path);
                if name == "Some" {
                    if let Ty::Option(elem) = &scrut.ty {
                        let inner = Value::new(
                            slice_msb(&scrut.expr, scrut.width(), 1, elem.width()),
                            (**elem).clone(),
                        );
                        if let Some(p0) = ts.elems.first() {
                            return self.bind_pattern(p0, &inner, env);
                        }
                        return Ok(());
                    }
                }
                if let Ty::Enum { variants, .. } = &scrut.ty {
                    if let Some(pos) = variants.iter().position(|(n, _)| *n == name) {
                        let (tag_w, payload_w) = scrut.ty.enum_parts().unwrap();
                        let payload_tys = variants[pos].1.clone();
                        let used: u32 = payload_tys.iter().map(|t| t.width()).sum();
                        let mut off = tag_w + (payload_w - used);
                        for (p, pt) in ts.elems.iter().zip(payload_tys.iter()) {
                            let fv = Value::new(
                                slice_msb(&scrut.expr, scrut.width(), off, pt.width()),
                                pt.clone(),
                            );
                            self.bind_pattern(p, &fv, env)?;
                            off += pt.width();
                        }
                        return Ok(());
                    }
                }
                if let Ty::Struct { fields, .. } = &scrut.ty {
                    let mut off = 0;
                    for (p, (_, ft)) in ts.elems.iter().zip(fields.iter()) {
                        let fv = Value::new(
                            slice_msb(&scrut.expr, scrut.width(), off, ft.width()),
                            ft.clone(),
                        );
                        self.bind_pattern(p, &fv, env)?;
                        off += ft.width();
                    }
                    return Ok(());
                }
                err("tuple-struct pattern binding against incompatible type")
            }
            Pat::Struct(s) => {
                // Struct pattern: fields by name. Enum struct
                // variant: payload fields by declaration order.
                if let Ty::Struct { .. } = &scrut.ty {
                    for fp in &s.fields {
                        if let syn::Member::Named(id) = &fp.member {
                            let fname = id.to_string();
                            if let Some((off, fty)) = scrut.ty.field_slice(&fname) {
                                let fv = Value::new(
                                    slice_msb(&scrut.expr, scrut.width(), off, fty.width()),
                                    fty,
                                );
                                self.bind_pattern(&fp.pat, &fv, env)?;
                            }
                        }
                    }
                    return Ok(());
                }
                if let Ty::Enum { variants, .. } = &scrut.ty {
                    let name = path_last(&s.path);
                    if let Some(pos) = variants.iter().position(|(n, _)| *n == name) {
                        let (tag_w, payload_w) = scrut.ty.enum_parts().unwrap();
                        let payload_tys = variants[pos].1.clone();
                        let used: u32 = payload_tys.iter().map(|t| t.width()).sum();
                        let off = tag_w + (payload_w - used);
                        // Map pattern fields to payload positions by
                        // enum-def field names when available.
                        let def_names: Vec<Option<String>> = self
                            .world
                            .enums
                            .values()
                            .find(|ed| ed.variants.iter().any(|(n, _)| *n == name))
                            .map(|ed| ed.variants[pos].1.iter().map(|(n, _)| n.clone()).collect())
                            .unwrap_or_default();
                        for fp in &s.fields {
                            if let syn::Member::Named(id) = &fp.member {
                                let fname = id.to_string();
                                let idx = def_names
                                    .iter()
                                    .position(|n| n.as_deref() == Some(&fname))
                                    .unwrap_or(0);
                                let mut o = off;
                                for pt in payload_tys.iter().take(idx) {
                                    o += pt.width();
                                }
                                if let Some(pt) = payload_tys.get(idx) {
                                    let fv = Value::new(
                                        slice_msb(&scrut.expr, scrut.width(), o, pt.width()),
                                        pt.clone(),
                                    );
                                    self.bind_pattern(&fp.pat, &fv, env)?;
                                }
                            }
                        }
                        let _ = off;
                        return Ok(());
                    }
                }
                err("struct pattern binding against incompatible type")
            }
            Pat::Tuple(t) => {
                if let Ty::Tuple(es) = &scrut.ty {
                    let mut off = 0;
                    for (p, et) in t.elems.iter().zip(es.iter()) {
                        let fv = Value::new(
                            slice_msb(&scrut.expr, scrut.width(), off, et.width()),
                            et.clone(),
                        );
                        self.bind_pattern(p, &fv, env)?;
                        off += et.width();
                    }
                    return Ok(());
                }
                err("tuple pattern binding against non-tuple")
            }
            Pat::Or(o) => {
                // Bindings in or-patterns: bind from first case
                // (rustc guarantees same bindings).
                if let Some(first) = o.cases.first() {
                    self.bind_pattern(first, scrut, env)?;
                }
                Ok(())
            }
            _ => err(format!(
                "pattern binding form `{}` is a named P1 hole",
                pat.to_token_stream()
            )),
        }
    }

    fn lower_macro_expr(
        &mut self,
        m: &syn::ExprMacro,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let name = path_last(&m.mac.path);
        match name.as_str() {
            // Tier 2 ghost / stateful probe update: stripped
            // from SV emission (byte-identical output
            // with/without ghost/stateful-probe fields); no
            // shape is recorded.
            "ghost" | "probe" => Ok(Value::new("1'b0", Ty::Unit)),
            // const_lit!(expr) (§1 Const<T>): transparent; the
            // argument is a literal/const-generic expression and
            // folds like any elaboration constant.
            "const_lit" => {
                let inner: Expr = syn::parse2(m.mac.tokens.clone())
                    .map_err(|e| EmitError(format!("const_lit! parse: {e}")))?;
                self.shape("const-lit");
                self.lower_expr(&inner, env, expected)
            }
            "assert" => {
                let args: syn::punctuated::Punctuated<Expr, syn::Token![,]> =
                    syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                        .parse2(m.mac.tokens.clone())
                        .map_err(|e| EmitError(format!("assert! parse: {e}")))?;
                let mut it = args.iter();
                let cond_e = it.next().ok_or_else(|| EmitError("assert!()".into()))?;
                let cond = self.lower_expr(cond_e, env, Some(&Ty::Bool))?;
                let cond = self.coerce(cond, &Ty::Bool)?;
                let msg = match it.next() {
                    Some(Expr::Lit(l)) => match &l.lit {
                        syn::Lit::Str(s) => s.value(),
                        _ => "assert! failed".to_string(),
                    },
                    _ => "assert! failed".to_string(),
                };
                self.assert_cond_class(env, "assert_macro", &cond.expr, &msg);
                self.shape("assert-macro");
                Ok(Value::new("1'b0", Ty::Unit))
            }
            "assert_eq" | "assert_ne" => {
                let args: syn::punctuated::Punctuated<Expr, syn::Token![,]> =
                    syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                        .parse2(m.mac.tokens.clone())
                        .map_err(|e| EmitError(format!("{name}! parse: {e}")))?;
                let mut it = args.iter();
                let lhs_e = it
                    .next()
                    .ok_or_else(|| EmitError(format!("{name}!()")))?;
                let rhs_e = it
                    .next()
                    .ok_or_else(|| EmitError(format!("{name}! needs two operands")))?;
                // Evaluation order matches the macro: lhs, rhs.
                let lhs = self.lower_expr(lhs_e, env, None)?;
                let rhs = self.lower_expr(rhs_e, env, Some(&lhs.ty.clone()))?;
                let rhs = self.coerce(rhs, &lhs.ty.clone())?;
                let msg = match it.next() {
                    Some(Expr::Lit(l)) => match &l.lit {
                        syn::Lit::Str(st) => st.value(),
                        _ => format!("{name}! failed"),
                    },
                    _ => format!("{name}! failed"),
                };
                let op = if name == "assert_eq" { "==" } else { "!=" };
                self.assert_cond_class(
                    env, "assert_macro",
                    &format!("(({}) {op} ({}))", lhs.expr, rhs.expr),
                    &msg,
                );
                self.shape("assert-macro");
                Ok(Value::new("1'b0", Ty::Unit))
            }
            "panic" | "unreachable" | "todo" => {
                self.assert_cond_class(env, "panic_macro", "1'b0", &format!("{name}! reached in synth action"));
                Ok(Value::new("1'b0", Ty::Unit))
            }
            "matches" => {
                // matches!(expr, Pat)
                let tokens = m.mac.tokens.clone();
                let parts = crate::parse::parse_expr_list(tokens)?;
                if parts.len() == 1 {
                    return err("matches! needs a pattern");
                }
                let _ = expected;
                err("matches! in synth action is a named P1 hole (spell match/if-let)")
            }
            _ => err(format!("macro {name}! in synth action is a named P1 hole")),
        }
    }

    pub fn lower_return(&mut self, expr: Option<&Expr>, env: &mut Env) -> Result<(), EmitError> {
        let rc = expr.and_then(|e| self.eval_const_sound(e, env));
        env.return_const = Some(match (env.return_const, rc) {
            (None, v) => v,
            (Some(Some(a)), Some(b)) if a == b => Some(a),
            _ => None,
        });
        if let Some((var, ty)) = env.return_var.clone() {
            if ty.width() > 0 {
                if let Some(e) = expr {
                    let v = self.lower_expr(e, env, Some(&ty))?;
                    let v = self.coerce(v, &ty)?;
                    self.line(format!("{var} = {};", v.expr));
                }
            } else if let Some(e) = expr {
                let _ = self.lower_expr(e, env, None)?;
            }
        } else if let Some(e) = expr {
            let _ = self.lower_expr(e, env, None)?;
        }
        if let Some(done) = env.done_flag.clone() {
            self.flags_may_set.insert(done.clone());
            self.line(format!("{done} = 1'b1;"));
        }
        self.shape("early-return");
        Ok(())
    }
}

impl Value {
    pub fn with_ty(mut self, ty: Ty) -> Value {
        self.ty = ty;
        self
    }
}

pub fn alias_field_map(env: &Env) -> HashMap<String, (String, ElemKind)> {
    let mut m = HashMap::new();
    for (k, v) in &env.aliases {
        if let Alias::Field(f, idx) = v {
            let elem = match idx {
                Some(v) => const_of_expr(&v.expr)
                    .map(|c| ElemKind::Lit(c as usize))
                    .unwrap_or(ElemKind::Whole),
                None => ElemKind::Whole,
            };
            m.insert(k.clone(), (f.clone(), elem));
        }
    }
    m
}

// ============================ mechanism ops ============================

impl<'w> Emitter<'w> {
    fn idx_value(&mut self, idx: Option<Value>, len: usize, env: &Env, what: &str) -> Value {
        let idx = idx.unwrap_or_else(|| Value::new(int_literal(0, 32), Ty::Usize));
        // Even at len 1: a dynamic index into a one-element slot /
        // Poison array faults in CL and would otherwise alias
        // element 0. The implicit index 0 is const, so the scalar
        // form generates no assertion.
        self.bounds_assert(env, &idx, len, what);
        idx
    }

    pub fn slot_op(
        &mut self,
        f: &Field,
        idx: Option<Value>,
        method: &str,
        args: &[Expr],
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let (elem, len) = match &f.shape {
            Shape::Pending { elem, len, .. } => (elem.clone(), *len),
            _ => return err(format!("field {} is not a pending slot", f.name)),
        };
        // Whole-array shape reads: `self.slots.len()` counts
        // slots (zero-length array: 0 / true).
        if !f.is_single() && idx.is_none() {
            match method {
                "len" => {
                    self.shape("pending-array-len");
                    return Ok(Value::new(int_literal(len as i128, 32), Ty::Usize));
                }
                "is_empty" => {
                    self.shape("pending-array-len");
                    return Ok(Value::bool_lit(len == 0));
                }
                _ => {}
            }
        }
        let (valid_var, consumed_var, payload_var) = self.slot_vars(f);
        let idx = self.idx_value(idx, len, env, &format!("slot {}", f.name));
        let valid_bit = self.elem_select(&valid_var, &idx, &Ty::Bool, len);
        let consumed_bit = self.elem_select(&consumed_var, &idx, &Ty::Bool, len);
        let payload_sel = match &payload_var {
            Some(pv) => self.elem_select(pv, &idx, &elem, len),
            None => "1'b0".to_string(),
        };
        match method {
            "valid" => {
                self.shape("slot-valid-test");
                Ok(Value::new(valid_bit, Ty::Bool))
            }
            "consumed" => {
                self.shape("slot-consumed-test");
                Ok(Value::new(consumed_bit, Ty::Bool))
            }
            "peek" | "peek_mut" => {
                self.assert_cond_class(
                    env, "slot_peek",
                    &valid_bit,
                    &format!("peek() on invalid Pending slot {}", f.name),
                );
                if method == "peek_mut" {
                    self.assert_cond_class(
                        env, "slot_peek_mut",
                        &format!("(!{consumed_bit})"),
                        &format!("peek_mut() on consumed Pending slot {}", f.name),
                    );
                    self.shape("slot-peek-mut");
                } else {
                    self.shape("slot-peek");
                }
                Ok(Value::new(payload_sel, elem))
            }
            "consume" => {
                self.assert_cond_class(
                    env, "slot_consume",
                    &format!("({valid_bit} && !{consumed_bit})"),
                    &format!(
                        "consume() on invalid or already-consumed Pending slot {}",
                        f.name
                    ),
                );
                self.elem_assign(&consumed_var, &idx, &Ty::Bool, len, "1'b1");
                self.shape("slot-consume");
                Ok(Value::new(payload_sel, elem))
            }
            "try_consume" => {
                let result_ty = Ty::Option(Box::new(elem.clone()));
                let result = self.temp(&result_ty, None);
                self.line(format!("if ({valid_bit}) begin"));
                self.indent += 1;
                self.assert_cond_class(
                    env, "slot_try_consume",
                    &format!("(!{consumed_bit})"),
                    &format!("try_consume() on already-consumed Pending slot {}", f.name),
                );
                self.elem_assign(&consumed_var, &idx, &Ty::Bool, len, "1'b1");
                if elem.width() > 0 {
                    self.line(format!("{} = {{1'b1, {payload_sel}}};", result.expr));
                } else {
                    self.line(format!("{} = 1'b1;", result.expr));
                }
                self.indent -= 1;
                self.line("end");
                self.shape("slot-try-consume");
                Ok(result)
            }
            "set" => {
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError("slot set() needs a value".into()))?;
                let v = self.lower_expr(arg, env, Some(&elem))?;
                let v = self.coerce(v, &elem)?;
                self.assert_cond_class(
                    env, "slot_set",
                    &format!("(!{valid_bit} || {consumed_bit})"),
                    &format!(
                        "set() on valid unconsumed Pending slot {} (lost request)",
                        f.name
                    ),
                );
                if self.phase != Phase::Once {
                    self.commit_payload_writes.insert(f.name.clone());
                }
                if let Some(pv) = &payload_var {
                    let pv = pv.clone();
                    self.elem_assign(&pv, &idx, &elem, len, &v.expr.clone());
                }
                self.elem_assign(&valid_var, &idx, &Ty::Bool, len, "1'b1");
                self.elem_assign(&consumed_var, &idx, &Ty::Bool, len, "1'b0");
                self.shape("slot-set");
                let _ = expected;
                Ok(Value::new("1'b0", Ty::Unit))
            }
            _ => err(format!(
                "Pending method {method} on {} is a named P1 hole",
                f.name
            )),
        }
    }

    /// Validate element addressing for batch/next fields: a
    /// single field takes no index, an array field requires one
    /// (except whole-array `len`/`is_empty`, handled by callers).
    fn elem_idx(
        &mut self,
        f: &Field,
        idx: Option<Value>,
        env: &Env,
        method: &str,
    ) -> Result<Value, EmitError> {
        if f.is_single() {
            if idx.is_some() {
                return err(format!(
                    "indexing single {} field {} then calling {method}() is not lowerable (entry access is {}[i] with no method)",
                    f.class_name(),
                    f.name,
                    f.name
                ));
            }
            Ok(Value::new(int_literal(0, 32), Ty::Usize))
        } else {
            match idx {
                Some(v) => {
                    self.bounds_assert(env, &v, f.elem_len(), &format!("field {}", f.name));
                    Ok(v)
                }
                None => err(format!(
                    "{method}() on array {} field {} needs an element index ({}[i].{method}())",
                    f.class_name(),
                    f.name,
                    f.name
                )),
            }
        }
    }

    /// Count select for one batch element (width count_width+1).
    fn batch_count_sel(&mut self, f: &Field, idx: &Value, cap: usize) -> String {
        let (count_var, _) = self.batch_vars(f);
        let cw = Ty::count_width(cap) + 1;
        self.elem_select(
            &count_var,
            idx,
            &Ty::Int {
                w: cw,
                signed: false,
            },
            f.elem_len(),
        )
    }

    fn batch_count_assign(&mut self, f: &Field, idx: &Value, cap: usize, rhs: &str) {
        let (count_var, _) = self.batch_vars(f);
        let cw = Ty::count_width(cap) + 1;
        let rhs = rhs.to_string();
        self.elem_assign(
            &count_var,
            idx,
            &Ty::Int {
                w: cw,
                signed: false,
            },
            f.elem_len(),
            &rhs,
        );
    }

    /// Flat entry index `elem * cap + entry` as a materialized
    /// value (entries pack element-major, entry 0 at the LSB end
    /// of each element block).
    fn batch_flat_idx(&mut self, idx: &Value, cap: usize, entry: &Value) -> Value {
        if cap == 1 {
            return idx.clone();
        }
        let t = self.temp(&Ty::Usize, None);
        let idx_r = self.resize_value(&idx.expr, idx.width(), false, 32);
        let entry_r = self.resize_value(&entry.expr, entry.width(), false, 32);
        self.line(format!(
            "{} = (({idx_r} * {}) + {entry_r});",
            t.expr,
            int_literal(cap as i128, 32)
        ));
        t
    }

    /// Snapshot `{count, entries}` of one batch element as a
    /// Drain/Slice/Iter value.
    fn batch_snapshot(
        &mut self,
        f: &Field,
        idx: &Value,
        elem: &Ty,
        cap: usize,
        ty: Ty,
    ) -> Value {
        let count_sel = self.batch_count_sel(f, idx, cap);
        let cw = Ty::count_width(cap);
        let count_r = self.resize_value(&count_sel, cw + 1, false, cw);
        let (_, entries_var) = self.batch_vars(f);
        let result = self.temp(&ty, None);
        match entries_var {
            Some(ev) if elem.width() > 0 && cap > 0 => {
                let block_ty = Ty::Array(Box::new(elem.clone()), cap);
                let block = self.elem_select(&ev, idx, &block_ty, f.elem_len());
                self.line(format!("{} = {{{count_r}, {block}}};", result.expr));
            }
            _ => {
                self.line(format!("{} = {count_r};", result.expr));
            }
        }
        result
    }

    /// Snapshot `{valid, payload}` of one next element.
    fn next_snapshot(&mut self, f: &Field, idx: &Value, elem: &Ty) -> Value {
        let (valid_var, value_var) = self.next_vars(f);
        let len = f.elem_len();
        let valid_bit = self.elem_select(&valid_var, idx, &Ty::Bool, len);
        let ty = Ty::Next(Box::new(elem.clone()));
        let result = self.temp(&ty, None);
        match &value_var {
            Some(vv) if elem.width() > 0 => {
                let sel = self.elem_select(vv, idx, elem, len);
                self.line(format!("{} = {{{valid_bit}, {sel}}};", result.expr));
            }
            _ => {
                self.line(format!("{} = {valid_bit};", result.expr));
            }
        }
        result
    }

    /// Pack per-element snapshot values into an array value
    /// (element 0 at the LSB end, the array packing).
    fn pack_array_value(&mut self, elem_ty: Ty, items: Vec<Value>) -> Value {
        let len = items.len();
        let ty = Ty::Array(Box::new(elem_ty.clone()), len);
        if elem_ty.width() == 0 || len == 0 {
            return Value::new("1'b0", ty);
        }
        let entries = self.new_var("elem_snaps", &ty);
        for (k, item) in items.into_iter().enumerate() {
            let item = self.materialize(item);
            let idx = Value::new(int_literal(k as i128, 32), Ty::Usize);
            self.elem_assign(&entries, &idx, &elem_ty, len, &item.expr.clone());
        }
        Value::new(entries, ty)
    }

    /// Bare batch field / batch-array value: one snapshot, or
    /// an array of per-element snapshots (P5).
    fn batch_array_value(&mut self, f: &Field) -> Result<Value, EmitError> {
        let (elem, cap) = match &f.shape {
            Shape::Batch { elem, cap, .. } => (elem.clone(), *cap),
            _ => return err(format!("field {} is not a PendingBatch", f.name)),
        };
        let batch_ty = Ty::Batch(Box::new(elem.clone()), cap);
        if f.is_single() {
            let zero = Value::new(int_literal(0, 32), Ty::Usize);
            let v = self.batch_snapshot(f, &zero, &elem, cap, batch_ty);
            self.shape("batch-element-snapshot");
            return Ok(v);
        }
        let mut items = Vec::new();
        for k in 0..f.elem_len() {
            let idx = Value::new(int_literal(k as i128, 32), Ty::Usize);
            items.push(self.batch_snapshot(f, &idx, &elem, cap, batch_ty.clone()));
        }
        self.shape("pending-batch-array");
        self.shape("batch-array-snapshot");
        Ok(self.pack_array_value(batch_ty, items))
    }

    /// Bare next-array value: array of per-element snapshots.
    fn next_array_value(&mut self, f: &Field) -> Result<Value, EmitError> {
        let elem = match &f.shape {
            Shape::Next { elem, .. } => elem.clone(),
            _ => return err(format!("field {} is not a Next field", f.name)),
        };
        let next_ty = Ty::Next(Box::new(elem.clone()));
        let mut items = Vec::new();
        for k in 0..f.elem_len() {
            let idx = Value::new(int_literal(k as i128, 32), Ty::Usize);
            items.push(self.next_snapshot(f, &idx, &elem));
        }
        self.shape("next-array");
        self.shape("next-array-snapshot");
        Ok(self.pack_array_value(next_ty, items))
    }

    /// Whole-array iter/as_slice snapshot: Iter/Slice of
    /// per-element snapshot values, count = element count.
    fn whole_array_seq(
        &mut self,
        elem_ty: Ty,
        items: Vec<Value>,
        slice: bool,
    ) -> Value {
        let len = items.len();
        let out = self.seq_out_new(elem_ty.clone(), len);
        for item in items {
            let item = self.materialize(item);
            self.seq_out_append(&out, &item);
        }
        let v = self.seq_out_finish(out);
        let ty = if slice {
            Ty::Slice(Box::new(elem_ty), len)
        } else {
            Ty::Iter(Box::new(elem_ty), len)
        };
        Value::new(v.expr, ty)
    }

    /// `Option<snapshot>` for whole-array first/last/get: the
    /// snapshot is taken unconditionally (a combinational
    /// select), the valid bit carries presence.
    fn option_snapshot(
        &mut self,
        snap: Value,
        present: Option<String>,
    ) -> Value {
        let ty = Ty::Option(Box::new(snap.ty.clone()));
        let result = self.temp(&ty, None);
        let assign = if snap.width() > 0 {
            format!("{} = {{1'b1, {}}};", result.expr, snap.expr)
        } else {
            format!("{} = 1'b1;", result.expr)
        };
        match present {
            Some(cond) => {
                self.guard(&cond);
                self.line(assign);
                self.end_guard();
            }
            None => self.line(assign),
        }
        result
    }

    pub fn batch_op(
        &mut self,
        f: &Field,
        idx: Option<Value>,
        method: &str,
        args: &[Expr],
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        let (elem, cap) = match &f.shape {
            Shape::Batch { elem, cap, .. } => (elem.clone(), *cap),
            _ => return err(format!("field {} is not a PendingBatch", f.name)),
        };
        // Whole-array shape reads: `self.batches.len()` counts
        // batches, not entries. iter/as_slice/first/last/get
        // snapshot per element (P5): Iter/Slice/Option of
        // {count, entries} batch values, so adapters, for, and
        // element len/iter/entry reads compose over them.
        if !f.is_single() && idx.is_none() {
            let batch_ty = Ty::Batch(Box::new(elem.clone()), cap);
            let snap_at = |em: &mut Self, k: usize| {
                let idx = Value::new(int_literal(k as i128, 32), Ty::Usize);
                em.batch_snapshot(f, &idx, &elem, cap, batch_ty.clone())
            };
            match method {
                "len" => {
                    self.shape("batch-array-len");
                    return Ok(Value::new(int_literal(f.elem_len() as i128, 32), Ty::Usize));
                }
                "is_empty" => {
                    self.shape("batch-array-len");
                    return Ok(Value::bool_lit(f.elem_len() == 0));
                }
                "iter" | "into_iter" | "as_slice" => {
                    let mut items = Vec::new();
                    for k in 0..f.elem_len() {
                        items.push(snap_at(self, k));
                    }
                    self.shape("pending-batch-array");
                    self.shape(if method == "as_slice" {
                        "batch-array-as-slice"
                    } else {
                        "batch-array-iter"
                    });
                    return Ok(self.whole_array_seq(
                        batch_ty,
                        items,
                        method == "as_slice",
                    ));
                }
                "first" | "last" => {
                    self.shape("pending-batch-array");
                    self.shape("batch-array-first-last");
                    if f.elem_len() == 0 {
                        let ty = Ty::Option(Box::new(batch_ty));
                        return Ok(Value::new(
                            int_literal(0, ty.width().max(1)),
                            ty,
                        ));
                    }
                    let k = if method == "first" {
                        0
                    } else {
                        f.elem_len() - 1
                    };
                    let snap = snap_at(self, k);
                    return Ok(self.option_snapshot(snap, None));
                }
                "get" => {
                    let arg = args.first().ok_or_else(|| {
                        EmitError("batch-array get() needs an index".into())
                    })?;
                    let i = self.lower_expr(arg, env, Some(&Ty::Usize))?;
                    let i = self.coerce(i, &Ty::Usize)?;
                    let i = self.materialize(i);
                    let snap = self.batch_snapshot(f, &i, &elem, cap, batch_ty);
                    self.shape("pending-batch-array");
                    self.shape("batch-array-get");
                    let cond = if f.elem_len() == 0 {
                        "1'b0".to_string()
                    } else {
                        format!(
                            "({} < {})",
                            i.expr,
                            int_literal(f.elem_len() as i128, 32)
                        )
                    };
                    return Ok(self.option_snapshot(snap, Some(cond)));
                }
                _ => {
                    return err(format!(
                        "{method}() on array batch field {} without an element index is not lowerable (the array has no {method}() in CL; index an element: {}[i].{method}() — whole-array len/is_empty/iter/as_slice/first/last/get lower as per-element snapshots)",
                        f.name, f.name
                    ));
                }
            }
        }
        let idx = self.elem_idx(f, idx, env, method)?;
        let cw = Ty::count_width(cap) + 1;
        let count_sel = self.batch_count_sel(f, &idx, cap);
        match method {
            "len" => {
                self.shape("batch-len");
                Ok(Value::new(
                    self.resize_value(&count_sel, cw, false, 32),
                    Ty::Usize,
                ))
            }
            "is_empty" => {
                self.shape("batch-len");
                Ok(Value::new(
                    format!("({count_sel} == {})", int_literal(0, cw)),
                    Ty::Bool,
                ))
            }
            "is_full" => {
                self.shape("batch-len");
                if cap == 0 {
                    return Ok(Value::bool_lit(true));
                }
                Ok(Value::new(
                    format!("({count_sel} >= {})", int_literal(cap as i128, cw)),
                    Ty::Bool,
                ))
            }
            "capacity" => Ok(Value::new(int_literal(cap as i128, 32), Ty::Usize)),
            "push" => {
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError("batch push() needs a value".into()))?;
                let v = self.lower_expr(arg, env, Some(&elem))?;
                let v = self.coerce(v, &elem)?;
                let room = if cap == 0 {
                    "1'b0".to_string()
                } else {
                    format!("({count_sel} < {})", int_literal(cap as i128, cw))
                };
                self.assert_cond_class(
                    env, "batch_push",
                    &room,
                    &format!("push() on full PendingBatch {} (cap {cap})", f.name),
                );
                if self.phase != Phase::Once {
                    self.commit_payload_writes.insert(f.name.clone());
                }
                let (_, entries_var) = self.batch_vars(f);
                if let Some(ev) = entries_var {
                    let entry = Value::new(count_sel.clone(), Ty::Int { w: cw, signed: false });
                    let flat = self.batch_flat_idx(&idx, cap, &entry);
                    self.elem_assign(&ev, &flat, &elem, f.elem_len() * cap, &v.expr.clone());
                }
                let inc = format!("({count_sel} + {})", int_literal(1, cw));
                self.batch_count_assign(f, &idx, cap, &inc);
                self.shape("batch-push");
                if !f.is_single() {
                    self.shape("pending-batch-array");
                }
                Ok(Value::new("1'b0", Ty::Unit))
            }
            "clear" => {
                self.batch_count_assign(f, &idx, cap, &int_literal(0, cw));
                self.shape("batch-clear");
                Ok(Value::new("1'b0", Ty::Unit))
            }
            "drain" => {
                let ty = Ty::Drain(Box::new(elem.clone()), cap);
                let v = self.batch_snapshot(f, &idx, &elem, cap, ty);
                self.batch_count_assign(f, &idx, cap, &int_literal(0, cw));
                self.shape("batch-drain");
                self.shape("batch-drain-value");
                Ok(v)
            }
            "as_slice" => {
                let ty = Ty::Slice(Box::new(elem.clone()), cap);
                let v = self.batch_snapshot(f, &idx, &elem, cap, ty);
                self.shape("batch-slice-value");
                self.shape("batch-entry-read");
                Ok(v)
            }
            "iter" => {
                let ty = Ty::Iter(Box::new(elem.clone()), cap);
                let v = self.batch_snapshot(f, &idx, &elem, cap, ty);
                self.shape("batch-iter-value");
                self.shape("batch-entry-read");
                Ok(v)
            }
            _ => err(format!(
                "PendingBatch method {method} on {} is a named P1 hole",
                f.name
            )),
        }
    }

    pub fn next_op(
        &mut self,
        f: &Field,
        idx: Option<Value>,
        method: &str,
        args: &[Expr],
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        let elem = match &f.shape {
            Shape::Next { elem, .. } => elem.clone(),
            _ => return err(format!("field {} is not a Next field", f.name)),
        };
        // Whole-array reads snapshot per element (P5), as for
        // batch arrays: Iter/Slice/Option of {valid, payload}
        // next values.
        if !f.is_single() && idx.is_none() {
            let next_ty = Ty::Next(Box::new(elem.clone()));
            match method {
                "len" => {
                    self.shape("next-array-len");
                    return Ok(Value::new(int_literal(f.elem_len() as i128, 32), Ty::Usize));
                }
                "is_empty" => {
                    self.shape("next-array-len");
                    return Ok(Value::bool_lit(f.elem_len() == 0));
                }
                "iter" | "into_iter" | "as_slice" => {
                    let mut items = Vec::new();
                    for k in 0..f.elem_len() {
                        let k_idx =
                            Value::new(int_literal(k as i128, 32), Ty::Usize);
                        items.push(self.next_snapshot(f, &k_idx, &elem));
                    }
                    self.shape("next-array");
                    self.shape(if method == "as_slice" {
                        "next-array-as-slice"
                    } else {
                        "next-array-iter"
                    });
                    return Ok(self.whole_array_seq(
                        next_ty,
                        items,
                        method == "as_slice",
                    ));
                }
                "first" | "last" => {
                    self.shape("next-array");
                    self.shape("next-array-first-last");
                    if f.elem_len() == 0 {
                        let ty = Ty::Option(Box::new(next_ty));
                        return Ok(Value::new(
                            int_literal(0, ty.width().max(1)),
                            ty,
                        ));
                    }
                    let k = if method == "first" {
                        0
                    } else {
                        f.elem_len() - 1
                    };
                    let k_idx =
                        Value::new(int_literal(k as i128, 32), Ty::Usize);
                    let snap = self.next_snapshot(f, &k_idx, &elem);
                    return Ok(self.option_snapshot(snap, None));
                }
                "get" => {
                    let arg = args.first().ok_or_else(|| {
                        EmitError("next-array get() needs an index".into())
                    })?;
                    let i = self.lower_expr(arg, env, Some(&Ty::Usize))?;
                    let i = self.coerce(i, &Ty::Usize)?;
                    let i = self.materialize(i);
                    let snap = self.next_snapshot(f, &i, &elem);
                    self.shape("next-array");
                    self.shape("next-array-get");
                    let cond = if f.elem_len() == 0 {
                        "1'b0".to_string()
                    } else {
                        format!(
                            "({} < {})",
                            i.expr,
                            int_literal(f.elem_len() as i128, 32)
                        )
                    };
                    return Ok(self.option_snapshot(snap, Some(cond)));
                }
                _ => {
                    return err(format!(
                        "{method}() on array next field {} without an element index is not lowerable (the array has no {method}() in CL; index an element: {}[i].{method}() — whole-array len/is_empty/iter/as_slice/first/last/get lower as per-element snapshots)",
                        f.name, f.name
                    ));
                }
            }
        }
        let idx = self.elem_idx(f, idx, env, method)?;
        let (valid_var, value_var) = self.next_vars(f);
        let len = f.elem_len();
        let valid_bit = self.elem_select(&valid_var, &idx, &Ty::Bool, len);
        let value_sel = match &value_var {
            Some(vv) => self.elem_select(vv, &idx, &elem, len),
            None => "1'b0".to_string(),
        };
        match method {
            "valid" => {
                self.shape("next-valid-test");
                Ok(Value::new(valid_bit, Ty::Bool))
            }
            "peek" => {
                self.assert_cond_class(
                    env, "next_peek",
                    &valid_bit,
                    &format!("peek() on invalid Next field {}", f.name),
                );
                self.shape("next-peek");
                Ok(Value::new(value_sel, elem))
            }
            "take" => {
                self.assert_cond_class(
                    env, "next_take",
                    &valid_bit,
                    &format!("take() on invalid Next field {}", f.name),
                );
                self.elem_assign(&valid_var, &idx, &Ty::Bool, len, "1'b0");
                self.shape("next-take");
                Ok(Value::new(value_sel, elem))
            }
            "set" => {
                if self.phase != Phase::Once {
                    return err(format!(
                        "Next field {} written in #[commit] (phase rule: next written in ONCE only)",
                        f.name
                    ));
                }
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError("next set() needs a value".into()))?;
                let v = self.lower_expr(arg, env, Some(&elem))?;
                let v = self.coerce(v, &elem)?;
                if let Some(vv) = &value_var {
                    let vv = vv.clone();
                    self.elem_assign(&vv, &idx, &elem, len, &v.expr.clone());
                }
                self.elem_assign(&valid_var, &idx, &Ty::Bool, len, "1'b1");
                self.shape("next-set");
                if !f.is_single() {
                    self.shape("next-array");
                }
                Ok(Value::new("1'b0", Ty::Unit))
            }
            _ => err(format!(
                "Next method {method} on {} is a named P1 hole",
                f.name
            )),
        }
    }

    pub fn poison_op(
        &mut self,
        f: &Field,
        idx: Option<Value>,
        method: &str,
        args: &[Expr],
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        let ty = self.state_ty(f);
        let (elem, len) = match &ty {
            Ty::Poison(e) => ((**e).clone(), 1usize),
            Ty::Array(e, n) => match &**e {
                Ty::Poison(inner) => ((**inner).clone(), *n),
                _ => return err(format!("field {} is not Poison storage", f.name)),
            },
            _ => return err(format!("field {} is not Poison storage", f.name)),
        };
        let idx = self.idx_value(idx, len, env, &format!("poison {}", f.name));
        let data_var = self.state_var(f);
        let init_var = self.poison_init_var(f);
        let init_bit = self.elem_select(&init_var, &idx, &Ty::Bool, len);
        match method {
            "get" => {
                self.assert_cond_class(
                    env, "poison_init",
                    &init_bit,
                    &format!(
                        "read of uninit Poison state {} before any write (D5 init assertion)",
                        f.name
                    ),
                );
                self.shape("poison-get");
                let sel = self.elem_select(&data_var, &idx, &elem, len);
                Ok(Value::new(sel, elem))
            }
            "is_init" => Ok(Value::new(init_bit, Ty::Bool)),
            "set" => {
                if self.phase == Phase::Once {
                    return err(format!(
                        "Poison state {} written outside #[commit] (phase rule)",
                        f.name
                    ));
                }
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError("poison set() needs a value".into()))?;
                let v = self.lower_expr(arg, env, Some(&elem))?;
                let v = self.coerce(v, &elem)?;
                self.commit_state_writes.insert(f.name.clone());
                self.elem_assign(&data_var, &idx, &elem, len, &v.expr.clone());
                self.elem_assign(&init_var, &idx, &Ty::Bool, len, "1'b1");
                self.shape("poison-set");
                Ok(Value::new("1'b0", Ty::Unit))
            }
            _ => err(format!("Poison method {method} is a named P1 hole")),
        }
    }

    pub fn caller_op(
        &mut self,
        f: &Field,
        form: CallForm,
        arg_expr: Option<&Expr>,
        idx: Option<Value>,
        span_key: &str,
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        if self.phase != Phase::Once {
            // CL phase rule: #[commit] has no caller interfaces to
            // call. Without this the reset-commit lowering would
            // also drive the caller port group from a second comb
            // block, so name it rather than emit multi-driven ports.
            return err(format!(
                "caller field {} used in #[commit] (phase rule: commit has no caller interfaces to call)",
                f.name
            ));
        }
        let (arg_ty, ret_ty, len, single) = match &f.shape {
            Shape::Caller {
                arg,
                ret,
                len,
                single,
            } => (arg.clone(), ret.clone(), *len, *single),
            _ => return err(format!("field {} is not a caller field", f.name)),
        };
        if single && idx.is_some() {
            return err(format!(
                "caller field {} is scalar; indexing it is not lowerable",
                f.name
            ));
        }
        if !single && idx.is_none() {
            return err(format!(
                "caller array {} must be indexed at the call site ({}[i].try_call(..))",
                f.name, f.name
            ));
        }
        if !single {
            self.shape("caller-array");
        }
        // Every lowering of a caller site is one static instance
        // (bounded loop unroll, helper inline instance, callee
        // family/site instance, guard instance) and gets its own
        // port group, chained in lowering (schedule + program)
        // order inside the bound callee. All repetition in synth
        // lowering is statically bounded — loops unroll to a
        // derivable bound, helpers inline acyclically, callee
        // sites are config-counted — so no exclusivity assertion
        // remains here; the only unbounded repetition is a
        // blackbox external body, whose shell keeps textual
        // groups with a named mutual-exclusion obligation.
        let textual_key = format!("{}|{span_key}", env.body_id);
        if !self.caller_textual_seen.insert(textual_key) {
            self.shape("caller-site-repeated");
            let note = format!(
                "caller site on {} lowered more than once (loop/helper/callee-site instance); each instance has its own port group, chained in program order",
                f.name
            );
            if !self.notes.contains(&note) {
                self.notes.push(note);
            }
        }
        let key = format!(
            "{}|{span_key}|{}",
            env.body_id,
            self.caller_site_order.len()
        );
        {
            let total = self.caller_site_count(&f.name);
            let site_idx = self
                .caller_sites
                .values()
                .filter(|s| s.field == f.name)
                .count();
            let mut prefixes = Vec::new();
            for elem in 0..len {
                let prefix = match (single, total <= 1) {
                    (true, true) => f.name.clone(),
                    (true, false) => format!("{}_s{site_idx}", f.name),
                    (false, true) => format!("{}_{elem}", f.name),
                    (false, false) => format!("{}_{elem}_s{site_idx}", f.name),
                };
                self.ports.push(PortGroup {
                    prefix: prefix.clone(),
                    kind: PortKind::Caller,
                    name: f.name.clone(),
                    family_index: None,
                    caller_index: if single { None } else { Some(elem) },
                    site_index: if total <= 1 { None } else { Some(site_idx) },
                    arg_width: arg_ty.width(),
                    ret_width: ret_ty.width(),
                    arg_type: arg_ty.describe(),
                    ret_type: ret_ty.describe(),
                    rdy_only: form == CallForm::Rdy,
                    arg_slices: port_slices(&arg_ty, self.cfg.expose_versions),
                    ret_slices: port_slices(&ret_ty, self.cfg.expose_versions),
                });
                prefixes.push(prefix);
            }
            let mut temps: Vec<(String, Option<String>)> = Vec::new();
            if form != CallForm::Rdy {
                for prefix in &prefixes {
                    let valid_temp = self.new_var("cvalid", &Ty::Bool);
                    let arg_temp = if arg_ty.width() > 0 {
                        Some(self.new_var("carg", &arg_ty))
                    } else {
                        None
                    };
                    self.register_port_assign(&format!("{prefix}_valid"), &valid_temp);
                    if let Some(at) = &arg_temp {
                        self.register_port_assign(&format!("{prefix}_arg"), at);
                    }
                    temps.push((valid_temp, arg_temp));
                }
            }
            self.caller_sites.insert(
                key.clone(),
                CallerSite {
                    field: f.name.clone(),
                    prefixes,
                    temps,
                },
            );
            self.caller_site_order.push(key.clone());
        }
        let prefixes = self.caller_sites.get(&key).unwrap().prefixes.clone();
        let temps = self.caller_sites.get(&key).unwrap().temps.clone();
        // Dynamic index: bounds-assert and materialize once.
        let idx_expr = match &idx {
            Some(v) => {
                self.bounds_assert(env, v, len, &format!("caller array {}", f.name));
                Some(self.materialize(v.clone()).expr)
            }
            None => None,
        };
        let mux = |suffix: &str| -> String {
            if single {
                return format!("{}_{suffix}", prefixes[0]);
            }
            let idx_e = idx_expr.as_deref().unwrap();
            let mut e = format!("{}_{suffix}", prefixes[len - 1]);
            for elem in (0..len - 1).rev() {
                e = format!(
                    "(({idx_e} == {}) ? {}_{suffix} : {e})",
                    int_literal(elem as i128, 32),
                    prefixes[elem]
                );
            }
            e
        };
        let ready_in = mux("ready");
        match form {
            CallForm::Rdy => {
                self.shape("caller-rdy-site");
                Ok(Value::new(ready_in, Ty::Bool))
            }
            CallForm::Call | CallForm::TryCall => {
                // Evaluate the argument at this instance, assert
                // its valid. A caller array asserts valid only on
                // the indexed element; arg is broadcast
                // (meaningful only under valid).
                let arg_val = match arg_expr {
                    Some(e) if arg_ty.width() > 0 => {
                        let v = self.lower_expr(e, env, Some(&arg_ty))?;
                        Some(self.coerce(v, &arg_ty)?)
                    }
                    Some(e) => {
                        let _ = self.lower_expr(e, env, Some(&arg_ty))?;
                        None
                    }
                    None => None,
                };
                if single {
                    let (valid_temp, arg_temp) = &temps[0];
                    self.line(format!("{valid_temp} = 1'b1;"));
                    if let (Some(v), Some(at)) = (&arg_val, arg_temp) {
                        self.line(format!("{at} = {};", v.expr));
                    }
                } else {
                    let idx_e = idx_expr.as_deref().unwrap();
                    for (elem, (valid_temp, arg_temp)) in temps.iter().enumerate() {
                        self.line(format!(
                            "if ({idx_e} == {}) {valid_temp} = 1'b1;",
                            int_literal(elem as i128, 32)
                        ));
                        if let (Some(v), Some(at)) = (&arg_val, arg_temp) {
                            self.line(format!("{at} = {};", v.expr));
                        }
                    }
                }
                let ret_in = mux("ret");
                if form == CallForm::Call {
                    self.assert_cond_class(
                        env, "call_not_ready",
                        &ready_in,
                        &format!(
                            "call() through {} with rdy() == false (guard violation)",
                            f.name
                        ),
                    );
                    self.shape("caller-call-site");
                    if ret_ty.width() > 0 {
                        Ok(Value::new(ret_in, ret_ty))
                    } else {
                        Ok(Value::new("1'b0", Ty::Unit))
                    }
                } else {
                    self.shape("caller-try-call-site");
                    let result_ty = Ty::Option(Box::new(ret_ty.clone()));
                    if ret_ty.width() > 0 {
                        Ok(Value::new(
                            format!(
                                "({ready_in} ? {{1'b1, {ret_in}}} : {})",
                                int_literal(0, result_ty.width())
                            ),
                            result_ty,
                        ))
                    } else {
                        Ok(Value::new(ready_in, result_ty))
                    }
                }
            }
        }
    }

    /// Port-naming total for one caller field: the expanded
    /// instance count when it exceeds the textual site count
    /// (repeated instances), else the textual count, so naming
    /// is unchanged for non-repeated fields. On the first
    /// emission pass the total is not yet known and naming is
    /// forced suffixed (unique per instance).
    pub fn caller_site_count(&self, field: &str) -> usize {
        let textual = caller_sites_in(self.world, &self.model.def.name, field);
        match &self.caller_totals {
            Some(totals) => textual.max(totals.get(field).copied().unwrap_or(0)).max(1),
            None => textual.max(2),
        }
    }
}

/// Textual `call`/`try_call`/`rdy` site count for one caller field
/// of one component (0 = forwarded/external interface, no site in
/// the component's own actions). This is the blackbox-shell group
/// count and the forwarded-interface test; synth hierarchy sizing
/// uses the expanded instance count from emission (repeated
/// instances each get a group), not this textual count.
pub fn caller_sites_in(world: &World, component: &str, field: &str) -> usize {
    let mut count = 0;
    for m in world.methods_of(component) {
        if m.name != "construct" {
            count += count_caller_sites_block(&m.block, field);
            // A caller site in a callee guard is lowered at the
            // callee's schedule point, before the body; it is a
            // site like any other for port naming / hierarchy
            // method_sites sizing.
            if let MethodKind::Callee { guard: Some(g), .. } = &m.kind {
                count += count_caller_sites_expr(g, field);
            }
        }
    }
    for f in &world.fns {
        count += count_caller_sites_block(&f.block, field);
    }
    count
}

/// One textual caller site of a blackbox component, in the order
/// the CL schedule evaluates it (see `blackbox_caller_sites`).
pub struct BlackboxSite {
    pub field: String,
    pub form: CallForm,
    /// Action (callee/once method) whose schedule point evaluates
    /// the site; a site inside a plain helper is charged to the
    /// calling action, matching synth inlining.
    pub action: String,
}

/// Caller sites of a blackbox component in CL evaluation order:
/// derived schedule order of actions, program order within an
/// action, plain helpers expanded at the call point, callee guard
/// before the body. This is the order synth lowering assigns site
/// indices in, so a blackbox shell's per-site groups chain inside
/// a bound callee exactly as a synth caller's do. A site reached
/// from several actions (helper called twice, family callee
/// instances) is one textual site: first occurrence wins.
/// Unlike synth lowering — where every repeated instance is
/// statically bounded and gets its own group — a blackbox
/// body's instance count is not statically known (the body is
/// external), so the shell keeps one group per textual site and
/// the external body owes mutual exclusion of repeated
/// evaluations of one textual site in a cycle. Sites in
/// `#[commit]` are the phase-rule
/// error synth emission raises.
///
/// Schedule derivation is only needed when some caller field has
/// more than one site (ordering is otherwise unobservable); with
/// at most one site per field this falls back to source order and
/// cannot fail, preserving shells for bodies whose schedule the
/// emitter cannot re-derive.
pub fn blackbox_caller_sites(
    world: &World,
    cfg: &EmitConfig,
    model: &CompModel,
) -> Result<Vec<BlackboxSite>, EmitError> {
    // Phase rule first, independent of ordering.
    for m in &model.commits {
        for field in &model.fields {
            if field.class == FieldClass::Caller
                && count_caller_sites_block(&m.block, &field.name) > 0
            {
                return err(format!(
                    "caller field {} used in #[commit] (phase rule: commit has no caller interfaces to call)",
                    field.name
                ));
            }
        }
    }
    let multi = model.fields.iter().any(|f| {
        f.class == FieldClass::Caller && caller_sites_in(world, &model.def.name, &f.name) > 1
    });
    let mut scan = SiteScan {
        world,
        model,
        sites: Vec::new(),
        seen: HashSet::new(),
        depth: 0,
    };
    if multi {
        let resolver = Resolver { world, cfg };
        let scanner = Scanner {
            world,
            comp_name: model.def.name.clone(),
            depth: 0,
        };
        let mut commit_summaries: Vec<(String, BodySummary)> = Vec::new();
        for m in &model.commits {
            let mut sum = scanner.scan_block(&m.block, &HashMap::new(), None);
            class_filter(&mut sum, model);
            commit_summaries.push((m.name.clone(), sum));
        }
        let nodes = build_nodes(world, cfg, model, &resolver).map_err(|e| {
            EmitError(format!(
                "blackbox {}: cannot order caller sites ({}); supply order_before witnesses or reduce to one site per caller field",
                model.def.name, e.0
            ))
        })?;
        let order = derive_schedule(cfg, model, &nodes, &commit_summaries).map_err(|e| {
            EmitError(format!(
                "blackbox {}: cannot order caller sites ({}); supply order_before witnesses or reduce to one site per caller field",
                model.def.name, e.0
            ))
        })?;
        for &idx in &order {
            let node = &nodes[idx];
            if let MethodKind::Callee { guard: Some(g), .. } = &node.method.kind {
                scan.expr(g, &node.method.name);
            }
            scan.block(&node.method.block, &node.method.name);
        }
    } else {
        for m in world.methods_of(&model.def.name) {
            if m.name == "construct" || matches!(m.kind, MethodKind::Commit) {
                continue;
            }
            if let MethodKind::Callee { guard: Some(g), .. } = &m.kind {
                scan.expr(g, &m.name);
            }
            scan.block(&m.block, &m.name);
        }
    }
    // Sites the action scan did not reach (a plain helper no
    // action calls, or one reached only from #[commit]) still
    // count textually for hierarchy sizing, so they still get a
    // group, appended in source order; span dedupe keeps reached
    // sites at their schedule position.
    for m in &model.plains {
        scan.block(&m.block, &m.name);
    }
    Ok(scan.sites)
}

struct SiteScan<'w> {
    world: &'w World,
    model: &'w CompModel<'w>,
    sites: Vec<BlackboxSite>,
    /// (body, line, column) of sites already recorded.
    seen: HashSet<(String, usize, usize)>,
    depth: usize,
}

impl SiteScan<'_> {
    fn block(&mut self, block: &syn::Block, action: &str) {
        for stmt in &block.stmts {
            self.stmt(stmt, action);
        }
    }

    fn stmt(&mut self, stmt: &Stmt, action: &str) {
        match stmt {
            Stmt::Expr(e, _) => self.expr(e, action),
            Stmt::Local(l) => {
                if let Some(init) = &l.init {
                    self.expr(&init.expr, action);
                    if let Some((_, diverge)) = &init.diverge {
                        self.expr(diverge, action);
                    }
                }
            }
            Stmt::Macro(m) => {
                let name = m
                    .mac
                    .path
                    .segments
                    .last()
                    .map(|seg| seg.ident.to_string())
                    .unwrap_or_default();
                if name != "ghost" && name != "probe" {
                    if let Ok(args) =
                        syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                            .parse2(m.mac.tokens.clone())
                    {
                        for a in &args {
                            self.expr(a, action);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn expr(&mut self, e: &Expr, action: &str) {
        match e {
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                // Caller site on self.<field> (optionally indexed)?
                let recv = match &*mc.receiver {
                    Expr::Index(ix) => &*ix.expr,
                    other => other,
                };
                let mut is_site = false;
                if let Expr::Field(f) = recv {
                    if let (Expr::Path(p), syn::Member::Named(id)) = (&*f.base, &f.member) {
                        if p.path.is_ident("self") {
                            let field = id.to_string();
                            let form = match method.as_str() {
                                "call" => Some(CallForm::Call),
                                "try_call" => Some(CallForm::TryCall),
                                "rdy" => Some(CallForm::Rdy),
                                _ => None,
                            };
                            if let Some(form) = form {
                                if self
                                    .model
                                    .field(&field)
                                    .is_some_and(|f| f.class == FieldClass::Caller)
                                {
                                    let span = mc.method.span().start();
                                    let key = (self.model.def.name.clone(), span.line, span.column);
                                    if self.seen.insert(key) {
                                        self.sites.push(BlackboxSite {
                                            field,
                                            form,
                                            action: action.to_string(),
                                        });
                                    }
                                    is_site = true;
                                }
                            }
                        }
                    }
                }
                if !is_site {
                    // Plain helper method on self: expand at the
                    // call point, as synth inlining does.
                    if let Expr::Path(p) = &*mc.receiver {
                        if p.path.is_ident("self") && self.depth < 16 {
                            if let Some(helper) =
                                self.model.plains.iter().find(|m| m.name == method).copied()
                            {
                                for a in &mc.args {
                                    self.expr(a, action);
                                }
                                self.depth += 1;
                                self.block(&helper.block, action);
                                self.depth -= 1;
                                return;
                            }
                        }
                    }
                    self.expr(&mc.receiver, action);
                }
                for a in &mc.args {
                    self.expr(a, action);
                }
            }
            Expr::Call(c) => {
                // Free #[cl_pure] helper: expand at the call point
                // (a caller site can only appear there through a
                // &mut Caller parameter, which the textual count
                // does not see either; expansion is harmless).
                if let Expr::Path(p) = &*c.func {
                    let segs: Vec<String> = p
                        .path
                        .segments
                        .iter()
                        .map(|s| s.ident.to_string())
                        .collect();
                    let qual = segs.join("::");
                    if self.depth < 16 {
                        if let Some(f) = self.world.find_fn(&qual).cloned() {
                            for a in &c.args {
                                self.expr(a, action);
                            }
                            self.depth += 1;
                            self.block(&f.block, action);
                            self.depth -= 1;
                            return;
                        }
                    }
                }
                for a in &c.args {
                    self.expr(a, action);
                }
            }
            Expr::Binary(b) => {
                self.expr(&b.left, action);
                self.expr(&b.right, action);
            }
            Expr::Unary(u) => self.expr(&u.expr, action),
            Expr::If(i) => {
                self.expr(&i.cond, action);
                self.block(&i.then_branch, action);
                if let Some((_, els)) = &i.else_branch {
                    self.expr(els, action);
                }
            }
            Expr::Match(m) => {
                self.expr(&m.expr, action);
                for arm in &m.arms {
                    if let Some((_, guard)) = &arm.guard {
                        self.expr(guard, action);
                    }
                    self.expr(&arm.body, action);
                }
            }
            Expr::Block(b) => self.block(&b.block, action),
            Expr::While(w) => {
                self.expr(&w.cond, action);
                self.block(&w.body, action);
            }
            Expr::ForLoop(fl) => {
                self.expr(&fl.expr, action);
                self.block(&fl.body, action);
            }
            Expr::Assign(a) => {
                self.expr(&a.left, action);
                self.expr(&a.right, action);
            }
            Expr::Paren(p) => self.expr(&p.expr, action),
            Expr::Group(g) => self.expr(&g.expr, action),
            Expr::Cast(c) => self.expr(&c.expr, action),
            Expr::Tuple(t) => {
                for e in &t.elems {
                    self.expr(e, action);
                }
            }
            Expr::Struct(s) => {
                for f in &s.fields {
                    self.expr(&f.expr, action);
                }
            }
            Expr::Macro(m) => {
                if let Ok(args) =
                    syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                        .parse2(m.mac.tokens.clone())
                {
                    for a in &args {
                        self.expr(a, action);
                    }
                }
            }
            Expr::Return(r) => {
                if let Some(e) = &r.expr {
                    self.expr(e, action);
                }
            }
            Expr::Let(l) => self.expr(&l.expr, action),
            Expr::Try(t) => self.expr(&t.expr, action),
            Expr::Reference(r) => self.expr(&r.expr, action),
            Expr::Index(ix) => {
                self.expr(&ix.expr, action);
                self.expr(&ix.index, action);
            }
            Expr::Field(f) => self.expr(&f.base, action),
            Expr::Array(a) => {
                for e in &a.elems {
                    self.expr(e, action);
                }
            }
            Expr::Repeat(r) => {
                self.expr(&r.expr, action);
                self.expr(&r.len, action);
            }
            Expr::Range(r) => {
                if let Some(e) = &r.start {
                    self.expr(e, action);
                }
                if let Some(e) = &r.end {
                    self.expr(e, action);
                }
            }
            Expr::Closure(c) => self.expr(&c.body, action),
            Expr::Unsafe(u) => self.block(&u.block, action),
            _ => {}
        }
    }
}

fn count_caller_sites_block(block: &syn::Block, field: &str) -> usize {
    let mut n = 0;
    for stmt in &block.stmts {
        n += count_caller_sites_stmt(stmt, field);
    }
    n
}

fn count_caller_sites_stmt(stmt: &Stmt, field: &str) -> usize {
    match stmt {
        Stmt::Expr(e, _) => count_caller_sites_expr(e, field),
        Stmt::Local(l) => l
            .init
            .as_ref()
            .map(|i| count_caller_sites_expr(&i.expr, field))
            .unwrap_or(0),
        Stmt::Macro(m) => {
            // assert!(self.retire.try_call(..).is_some(), "..")
            let mut n = 0;
            if let Ok(args) = syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                .parse2(m.mac.tokens.clone())
            {
                for a in &args {
                    n += count_caller_sites_expr(a, field);
                }
            }
            n
        }
        _ => 0,
    }
}

fn count_caller_sites_expr(e: &Expr, field: &str) -> usize {
    let mut n = 0;
    match e {
        Expr::MethodCall(mc) => {
            let m = mc.method.to_string();
            if matches!(m.as_str(), "call" | "try_call" | "rdy") {
                let recv = match &*mc.receiver {
                    Expr::Index(ix) => &*ix.expr,
                    other => other,
                };
                if let Expr::Field(f) = recv {
                    if let (Expr::Path(p), syn::Member::Named(id)) = (&*f.base, &f.member) {
                        if p.path.is_ident("self") && id.to_string() == field {
                            n += 1;
                        }
                    }
                }
            }
            n += count_caller_sites_expr(&mc.receiver, field);
            for a in &mc.args {
                n += count_caller_sites_expr(a, field);
            }
        }
        Expr::Call(c) => {
            for a in &c.args {
                n += count_caller_sites_expr(a, field);
            }
        }
        Expr::Binary(b) => {
            n += count_caller_sites_expr(&b.left, field);
            n += count_caller_sites_expr(&b.right, field);
        }
        Expr::Unary(u) => n += count_caller_sites_expr(&u.expr, field),
        Expr::If(i) => {
            n += count_caller_sites_expr(&i.cond, field);
            n += count_caller_sites_block(&i.then_branch, field);
            if let Some((_, els)) = &i.else_branch {
                n += count_caller_sites_expr(els, field);
            }
        }
        Expr::Match(m) => {
            n += count_caller_sites_expr(&m.expr, field);
            for arm in &m.arms {
                n += count_caller_sites_expr(&arm.body, field);
            }
        }
        Expr::Block(b) => n += count_caller_sites_block(&b.block, field),
        Expr::While(w) => {
            n += count_caller_sites_expr(&w.cond, field);
            n += count_caller_sites_block(&w.body, field);
        }
        Expr::ForLoop(fl) => {
            n += count_caller_sites_expr(&fl.expr, field);
            n += count_caller_sites_block(&fl.body, field);
        }
        Expr::Assign(a) => {
            n += count_caller_sites_expr(&a.right, field);
        }
        Expr::Paren(p) => n += count_caller_sites_expr(&p.expr, field),
        Expr::Group(g) => n += count_caller_sites_expr(&g.expr, field),
        Expr::Cast(c) => n += count_caller_sites_expr(&c.expr, field),
        Expr::Tuple(t) => {
            for e in &t.elems {
                n += count_caller_sites_expr(e, field);
            }
        }
        Expr::Struct(s) => {
            for f in &s.fields {
                n += count_caller_sites_expr(&f.expr, field);
            }
        }
        Expr::Macro(m) => {
            if let Ok(args) = syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                .parse2(m.mac.tokens.clone())
            {
                for a in &args {
                    n += count_caller_sites_expr(a, field);
                }
            }
        }
        Expr::Return(r) => {
            if let Some(e) = &r.expr {
                n += count_caller_sites_expr(e, field);
            }
        }
        // `if let Some(v) = self.pv_deq.try_call(..)` (BufferValidReady
        // forward): the scrutinee is an Expr::Let, not the If cond
        // directly — missing it misclassifies the caller as forwarded.
        Expr::Let(l) => n += count_caller_sites_expr(&l.expr, field),
        Expr::Try(t) => n += count_caller_sites_expr(&t.expr, field),
        Expr::Reference(r) => n += count_caller_sites_expr(&r.expr, field),
        Expr::Index(ix) => {
            n += count_caller_sites_expr(&ix.expr, field);
            n += count_caller_sites_expr(&ix.index, field);
        }
        Expr::Field(f) => n += count_caller_sites_expr(&f.base, field),
        Expr::Array(a) => {
            for e in &a.elems {
                n += count_caller_sites_expr(e, field);
            }
        }
        Expr::Repeat(r) => n += count_caller_sites_expr(&r.expr, field),
        Expr::Range(r) => {
            if let Some(e) = &r.start {
                n += count_caller_sites_expr(e, field);
            }
            if let Some(e) = &r.end {
                n += count_caller_sites_expr(e, field);
            }
        }
        Expr::Closure(c) => n += count_caller_sites_expr(&c.body, field),
        Expr::Unsafe(u) => n += count_caller_sites_block(&u.block, field),
        _ => {}
    }
    n
}

// ============================ calls ============================

impl<'w> Emitter<'w> {
    fn lower_method_call(
        &mut self,
        mc: &syn::ExprMethodCall,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let method = mc.method.to_string();
        // Probe payload read ban (spec §1): .probe_value() is
        // testbench-only; SV/VPP emission excludes ProbeVal<T>
        // entirely, so there is no value to read back.
        if method == "probe_value" {
            return err(
                "probe payload (spec §1): `.probe_value()` in checked code reads a ProbeVal<T> tag back into design logic; probe payload is write/transform-only in design code, excluded from SV/VPP emission, and read from testbench code only",
            );
        }
        let args: Vec<Expr> = mc.args.iter().cloned().collect();
        let turbo: Vec<u32> = mc
            .turbofish
            .as_ref()
            .map(|tf| {
                tf.args
                    .iter()
                    .filter_map(|a| match a {
                        syn::GenericArgument::Const(e) => {
                            self.resolver.const_eval(e, &env.subst).map(|v| v as u32)
                        }
                        // Bare const-generic ident (`zext::<WIDTH>()`,
                        // `slice::<W>(0)`) parses as a type argument.
                        syn::GenericArgument::Type(Type::Path(tp))
                            if tp.path.segments.len() == 1 =>
                        {
                            let name = tp.path.segments[0].ident.to_string();
                            env.subst
                                .consts
                                .get(&name)
                                .or_else(|| self.cfg.const_params.get(&name))
                                .map(|v| *v as u32)
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Expected-type fallback for Bits width-changing methods
        // whose turbofish is absent/unresolvable.
        let turbo = if turbo.is_empty()
            && matches!(method.as_str(), "zext" | "sext" | "sign_extend" | "slice")
        {
            match expected {
                Some(Ty::Bits { w }) => vec![*w],
                _ => turbo,
            }
        } else {
            turbo
        };
        // collect::<Target>() turbofish: the bounded target
        // type (fixed array / PendingBatch snapshot / () /
        // Option<()>). Heap targets are the CL fixed-size ban,
        // named as collect targets. `collect::<_>()` defers to
        // the expected (annotation) type.
        let collect_target: Option<Ty> = if method == "collect" {
            match mc.turbofish.as_ref().and_then(|tf| {
                tf.args.iter().find_map(|a| match a {
                    syn::GenericArgument::Type(t) => Some(t.clone()),
                    _ => None,
                })
            }) {
                Some(Type::Infer(_)) | None => None,
                Some(t) => {
                    let head = match &t {
                        Type::Path(p) => p
                            .path
                            .segments
                            .last()
                            .map(|seg| seg.ident.to_string()),
                        _ => None,
                    };
                    match head.as_deref() {
                        Some(
                            "Vec" | "String" | "HashMap" | "HashSet"
                            | "BTreeMap" | "BTreeSet" | "VecDeque"
                            | "LinkedList" | "Box",
                        ) => {
                            return err(format!(
                                "iterator collect() into {} is not CL-admitted (heap/growable target, fixed-size rule spec §1; collect into a bounded target: [T; N] / PendingBatch<T, N> snapshot / () / Option<()>, or spell fold)",
                                head.unwrap()
                            ));
                        }
                        _ => Some(self.resolver.resolve_type(&t, &env.subst)?),
                    }
                }
            }
        } else {
            None
        };
        // Bits::set(i, v) on a place (local / state field).
        if method == "set" && args.len() == 2 {
            if let Some(Ty::Bits { w }) = self.place_ty(&mc.receiver, env) {
                let cur = self.lower_expr(&mc.receiver, env, None)?;
                let cur = self.materialize(cur);
                let idx = self.lower_expr(&args[0], env, Some(&Ty::Usize))?;
                let idx = self.coerce(idx, &Ty::Usize)?;
                self.bounds_assert(env, &idx, w as usize, "Bits::set");
                let bit = self.lower_expr(&args[1], env, Some(&Ty::Bool))?;
                let bit = self.coerce(bit, &Ty::Bool)?;
                let sel = self.elem_select(&cur.expr, &idx, &Ty::Bool, w as usize);
                self.line(format!("{sel} = {};", bit.expr));
                self.assign_place(&mc.receiver, cur, env)?;
                self.shape("bits-set");
                return Ok(Value::new("1'b0", Ty::Unit));
            }
        }
        // `d.next()` / `d.count()` on a Drain/Iter local: the
        // iterator state writes back to the place.
        if matches!(method.as_str(), "next" | "count") {
            if let Some(ty) = self.place_ty(&mc.receiver, env) {
                if let Ty::Drain(elem, cap) | Ty::Iter(elem, cap) = &ty {
                    let (elem, cap) = ((**elem).clone(), *cap);
                    let base = self.lower_expr(&mc.receiver, env, None)?;
                    if method == "next" {
                        let (result, updated) = self.view_next(base, &elem, cap);
                        self.assign_place(&mc.receiver, updated, env)?;
                        return Ok(result);
                    }
                    let base = self.materialize(base);
                    let count = self.view_count(&base, cap);
                    let cw = Ty::count_width(cap);
                    let n = self.resize_value(&count, cw, false, 32);
                    // Materialize before the writeback zeroes
                    // the iterator the count expression reads.
                    let n = self.temp(&Ty::Usize, Some(&n));
                    let zero = Value::new(int_literal(0, base.width().max(1)), ty.clone());
                    self.assign_place(&mc.receiver, zero, env)?;
                    self.shape("batch-drain-next");
                    return Ok(n);
                }
            }
        }
        // Iterator adapter/terminal on a const range receiver:
        // `(0..4).map(..)`, `(0..CAP).take(n).fold(..)`.
        {
            let recv_inner = match &*mc.receiver {
                Expr::Paren(p) => &*p.expr,
                Expr::Group(g) => &*g.expr,
                other => other,
            };
            if matches!(recv_inner, Expr::Range(_))
                && matches!(
                    method.as_str(),
                    "map" | "filter" | "filter_map" | "scan" | "enumerate" | "zip"
                        | "chain" | "rev" | "take" | "skip" | "take_while"
                        | "skip_while" | "fold" | "for_each" | "any" | "all"
                        | "find" | "position" | "count" | "last" | "collect"
                        | "sum" | "product"
                )
            {
                let seq = self.seq_from_expr(&mc.receiver, env, None)?;
                return self.seq_adapter(seq, &method, &args, env, expected, collect_target.as_ref());
            }
        }
        // Local [Poison<T>; N] element get/is_init/set: the
        // element place carries its init bit; get asserts it,
        // is_init reads it, set writes {1, payload} back.
        if matches!(method.as_str(), "get" | "is_init" | "set") {
            if let Expr::Index(ix) = &*mc.receiver {
                if receiver_field(&ix.expr, env).is_none() {
                    if let Some(Ty::Array(elem, len)) = self.place_ty(&ix.expr, env) {
                        if let Ty::Poison(inner) = &*elem {
                            let (elem, inner, len) =
                                ((*elem).clone(), (**inner).clone(), len);
                            let idx = self.lower_expr(&ix.index, env, Some(&Ty::Usize))?;
                            let idx = self.coerce(idx, &Ty::Usize)?;
                            self.bounds_assert(env, &idx, len, "poison array");
                            let base = self.lower_expr(&ix.expr, env, None)?;
                            let base = self.materialize(base);
                            let sel = self.elem_select(&base.expr, &idx, &elem, len);
                            let sel_v = self.materialize(Value::new(sel, elem.clone()));
                            let init_bit = slice_msb(&sel_v.expr, sel_v.width(), 0, 1);
                            return match method.as_str() {
                                "get" => {
                                    self.assert_cond_class(
                                        env, "poison_init",
                                        &init_bit,
                                        "read of uninit Poison value before any write (D5 init assertion)",
                                    );
                                    self.shape("poison-get");
                                    Ok(Value::new(
                                        slice_msb(
                                            &sel_v.expr,
                                            sel_v.width(),
                                            1,
                                            inner.width(),
                                        ),
                                        inner,
                                    ))
                                }
                                "is_init" => Ok(Value::new(init_bit, Ty::Bool)),
                                _ => {
                                    let arg = args.first().ok_or_else(|| {
                                        EmitError("poison set() needs a value".into())
                                    })?;
                                    let v = self.lower_expr(arg, env, Some(&inner))?;
                                    let v = self.coerce(v, &inner)?;
                                    let packed = if inner.width() == 0 {
                                        "1'b1".to_string()
                                    } else {
                                        format!("{{1'b1, {}}}", v.expr)
                                    };
                                    self.elem_assign(
                                        &base.expr.clone(),
                                        &idx,
                                        &elem,
                                        len,
                                        &packed,
                                    );
                                    self.assign_place(&ix.expr, base, env)?;
                                    self.shape("poison-set");
                                    Ok(Value::new("1'b0", Ty::Unit))
                                }
                            };
                        }
                    }
                }
            }
        }
        // Mutating methods on a local PendingBatch / Poison
        // place: updated value writes back to the place. A
        // component pending/next/caller field receiver (or a
        // Poison state field) goes through the field ops below.
        if matches!(method.as_str(), "push" | "clear" | "drain" | "set") {
            let field_receiver = match receiver_field(&mc.receiver, env) {
                Some((name, _)) => match self.field_clone(&name) {
                    Some(f) => !matches!(f.class, FieldClass::Plain),
                    None => false,
                },
                None => false,
            };
            if !field_receiver {
                if let Some(ty) = self.place_ty(&mc.receiver, env) {
                    match &ty {
                        Ty::Batch(elem, cap)
                            if matches!(method.as_str(), "push" | "clear" | "drain") =>
                        {
                            let (elem, cap) = ((**elem).clone(), *cap);
                            let base = self.lower_expr(&mc.receiver, env, None)?;
                            return match method.as_str() {
                                "push" => {
                                    let updated = self.local_batch_push(base, &args, env)?;
                                    self.assign_place(&mc.receiver, updated, env)?;
                                    Ok(Value::new("1'b0", Ty::Unit))
                                }
                                "clear" => {
                                    let zero = Value::new(
                                        int_literal(0, ty.width().max(1)),
                                        ty.clone(),
                                    );
                                    self.assign_place(&mc.receiver, zero, env)?;
                                    self.shape("batch-clear");
                                    self.shape("local-batch");
                                    Ok(Value::new("1'b0", Ty::Unit))
                                }
                                _ => {
                                    // Force a copy: materialize()
                                    // leaves a simple var in place,
                                    // and the zero writeback below
                                    // would clobber the snapshot.
                                    let snap_ty = Ty::Drain(Box::new(elem), cap);
                                    let snapshot = if snap_ty.width() > 0 {
                                        self.temp(&snap_ty, Some(&base.expr.clone()))
                                    } else {
                                        Value::new(base.expr.clone(), snap_ty)
                                    };
                                    let zero = Value::new(
                                        int_literal(0, ty.width().max(1)),
                                        ty.clone(),
                                    );
                                    self.assign_place(&mc.receiver, zero, env)?;
                                    self.shape("batch-drain-value");
                                    self.shape("local-batch");
                                    Ok(snapshot)
                                }
                            };
                        }
                        Ty::Poison(elem) if method == "set" => {
                            let elem = (**elem).clone();
                            let arg = args.first().ok_or_else(|| {
                                EmitError("poison set() needs a value".into())
                            })?;
                            let v = self.lower_expr(arg, env, Some(&elem))?;
                            let v = self.coerce(v, &elem)?;
                            let packed = if elem.width() == 0 {
                                "1'b1".to_string()
                            } else {
                                format!("{{1'b1, {}}}", v.expr)
                            };
                            let updated = self.temp(&ty, Some(&packed));
                            self.assign_place(&mc.receiver, updated, env)?;
                            self.shape("poison-set");
                            return Ok(Value::new("1'b0", Ty::Unit));
                        }
                        _ => {}
                    }
                }
            }
        }
        // Receiver is a component field / alias?
        // Nested-index State/Plain receiver
        // (`self.p_q[r][c].wrapping_add(..)`): receiver_field
        // keeps only the outermost index, so the field branch
        // below would apply it to the whole field and hand
        // value_method a row array instead of the element.
        // Skip the field branch and fall through to the generic
        // value path, which recurses through lower_index_expr
        // (its nested_state precedent) and selects each level
        // from the flattened packed field. A nested Poison
        // element keeps a named refusal: get/set/is_init on
        // `self.mem[r][c]` would otherwise reach value_method
        // as a payload/array method with a misleading hole.
        let nested_state_plain = {
            let mut depth = 0usize;
            let mut cur = &*mc.receiver;
            loop {
                match cur {
                    Expr::Index(ix) => {
                        depth += 1;
                        cur = &ix.expr;
                    }
                    Expr::Paren(p) => cur = &p.expr,
                    Expr::Group(g) => cur = &g.expr,
                    _ => break,
                }
            }
            if depth >= 2 {
                receiver_field(&mc.receiver, env)
                    .and_then(|(name, _)| self.field_clone(&name))
                    .filter(|f| matches!(f.class, FieldClass::State | FieldClass::Plain))
            } else {
                None
            }
        };
        if let Some(field) = &nested_state_plain {
            let ty = self.state_ty(field);
            let mut elem = &ty;
            while let Ty::Array(inner, _) = elem {
                elem = inner;
            }
            if matches!(elem, Ty::Poison(_))
                && matches!(method.as_str(), "get" | "set" | "is_init")
            {
                return err(format!(
                    "nested Poison element self.{}[..][..].{method}() is not lowerable (named hole: Poison get/set/is_init lowers on a single-index state element or a local Poison array element; bind the row to a local first)",
                    field.name
                ));
            }
        }
        if nested_state_plain.is_none() {
        if let Some((field_name, idx_expr)) = receiver_field(&mc.receiver, env) {
            if let Some(field) = self.field_clone(&field_name) {
                let idx = match idx_expr {
                    Some(e) => {
                        let v = self.lower_expr(&e, env, Some(&Ty::Usize))?;
                        Some(self.coerce(v, &Ty::Usize)?)
                    }
                    // Helper alias bound to an element
                    // (`&mut self.batches[i]`): the index rides
                    // the alias.
                    None => match &*mc.receiver {
                        Expr::Path(p) if p.path.segments.len() == 1 => {
                            match env
                                .aliases
                                .get(&p.path.segments[0].ident.to_string())
                            {
                                Some(Alias::Field(_, Some(v))) => Some(v.clone()),
                                _ => None,
                            }
                        }
                        _ => None,
                    },
                };
                return match field.class {
                    FieldClass::Pending => {
                        if field.is_batch() {
                            self.batch_op(&field, idx, &method, &args, env)
                        } else {
                            self.slot_op(&field, idx, &method, &args, env, expected)
                        }
                    }
                    FieldClass::Next => self.next_op(&field, idx, &method, &args, env),
                    FieldClass::Probe => err(format!(
                        "probe field {} method {method} in checked code (probe layers, spec §1): probes are observation only",
                        field.name
                    )),
                    FieldClass::Ghost => err(format!(
                        "ghost field {} method {method} in checked code (Tier 2 ghost state): ghost state is formal-only history and is not in the SV path",
                        field.name
                    )),
                    FieldClass::Caller => {
                        if method == "len" {
                            // Caller-array shape read: elaboration
                            // constant (spec §3).
                            if idx.is_some() {
                                return err(format!(
                                    "caller field {}: len() on an indexed element is not lowerable",
                                    field.name
                                ));
                            }
                            let len = match &field.shape {
                                Shape::Caller { len, single, .. } if !single => *len,
                                _ => {
                                    return err(format!(
                                        "caller field {}: len() needs a caller array",
                                        field.name
                                    ))
                                }
                            };
                            self.shape("caller-array-len");
                            return Ok(Value::new(int_literal(len as i128, 32), Ty::Usize));
                        }
                        let form = match method.as_str() {
                            "call" => CallForm::Call,
                            "try_call" => CallForm::TryCall,
                            "rdy" => CallForm::Rdy,
                            _ => {
                                return err(format!(
                                    "caller field {} method {method} is not call/try_call/rdy/len",
                                    field.name
                                ))
                            }
                        };
                        let span = mc.method.span().start();
                        let key = format!("{}:{}", span.line, span.column);
                        self.caller_op(&field, form, args.first(), idx, &key, env)
                    }
                    FieldClass::State => {
                        let ty = self.state_ty(&field);
                        let is_poison = matches!(ty, Ty::Poison(_))
                            || matches!(&ty, Ty::Array(e, _) if matches!(**e, Ty::Poison(_)));
                        if is_poison && matches!(method.as_str(), "get" | "set" | "is_init") {
                            return self.poison_op(&field, idx, &method, &args, env);
                        }
                        // State value method: lower as value receiver.
                        let base = if let Some(idx_v) = idx {
                            // Whole-field read packs Poison init
                            // bits, so indexing it is exact.
                            let whole = self.read_state_field(&field, env);
                            self.index_value(whole, idx_v, env, &field.name)?
                        } else {
                            self.read_state_field(&field, env)
                        };
                        self.value_method(base, &method, &args, &turbo, env, expected, collect_target.as_ref())
                    }
                    FieldClass::Plain => {
                        let whole = self.read_state_field(&field, env);
                        let base = if let Some(idx_v) = idx {
                            self.index_value(whole, idx_v, env, &field.name)?
                        } else {
                            whole
                        };
                        self.value_method(base, &method, &args, &turbo, env, expected, collect_target.as_ref())
                    }
                };
            }
        }
        }
        // self.cfg_<field>() (§1 Const<T>): const read of a plain
        // (config) field; lowers as the config value itself
        // (specialized per instance, D6), non-touching in the
        // summary scan. A user plain method spelled cfg_<name>
        // in the supplied sources keeps the plain-method path.
        if let Expr::Path(p) = &*mc.receiver {
            if p.path.is_ident("self") && !env.locals.contains_key("self") {
                if let Some(field_name) = method.strip_prefix("cfg_") {
                    if args.is_empty()
                        && !self.model.plains.iter().any(|m| m.name == method)
                    {
                        if let Some(field) = self.field_clone(field_name) {
                            if field.class != FieldClass::Plain {
                                return err(format!(
                                    "self.cfg_{field_name}() mints a Const<T> from a non-plain field of {}; Const<T> is minted only from plain (config) fields, const generics, and literals (spec §1)",
                                    self.model.def.name
                                ));
                            }
                            self.shape("const-cfg-read");
                            return Ok(self.read_state_field(&field, env));
                        }
                    }
                }
            }
        }
        // self.plain_method(...)
        if let Expr::Path(p) = &*mc.receiver {
            if p.path.is_ident("self") && !env.locals.contains_key("self") {
                if let Some(m) = self.model.plains.iter().find(|m| m.name == method).copied() {
                    return self.inline_method(m, None, &args, env, expected, Some(&p.path));
                }
                return err(format!(
                    "self.{method}(...) is not a plain method of {} in the supplied sources",
                    self.model.def.name
                ));
            }
        }
        // Value receiver.
        let base = self.lower_expr(&mc.receiver, env, None)?;
        self.value_method(base, &method, &args, &turbo, env, expected, collect_target.as_ref())
    }

    /// Count field of a Drain/Slice/Iter snapshot value
    /// (materialized base; width count_width(cap)).
    fn view_count(&mut self, base: &Value, cap: usize) -> String {
        let cw = Ty::count_width(cap);
        slice_msb(&base.expr, base.width(), 0, cw)
    }

    /// Entries block of a snapshot value as a materialized temp
    /// name (None for zero-width elements).
    fn view_entries(&mut self, base: &Value, elem: &Ty, cap: usize) -> Option<String> {
        if elem.width() == 0 {
            return None;
        }
        let cw = Ty::count_width(cap);
        let entries = slice_msb(&base.expr, base.width(), cw, elem.width() * cap as u32);
        let ty = Ty::Array(Box::new(elem.clone()), cap);
        let t = self.temp(&ty, Some(&entries));
        Some(t.expr)
    }

    /// `next()` on a Drain/Iter value: (Option result, updated
    /// value). Entries shift down by one; an exhausted iterator
    /// is unchanged and yields None.
    fn view_next(&mut self, base: Value, elem: &Ty, cap: usize) -> (Value, Value) {
        let base = self.materialize(base);
        let cw = Ty::count_width(cap);
        let count = self.view_count(&base, cap);
        let result_ty = Ty::Option(Box::new(elem.clone()));
        let result = self.temp(&result_ty, None);
        let updated = self.temp(&base.ty.clone(), None);
        self.line(format!("{} = {};", updated.expr, base.expr));
        self.line(format!(
            "if ({count} != {}) begin",
            int_literal(0, cw)
        ));
        self.indent += 1;
        let entries = self.view_entries(&base, elem, cap);
        let first = match &entries {
            Some(ev) => {
                let zero = Value::new(int_literal(0, 32), Ty::Usize);
                self.elem_select(ev, &zero, elem, cap)
            }
            None => "1'b0".to_string(),
        };
        if elem.width() > 0 {
            self.line(format!("{} = {{1'b1, {first}}};", result.expr));
        } else {
            self.line(format!("{} = 1'b1;", result.expr));
        }
        let dec = format!("({count} - {})", int_literal(1, cw));
        match &entries {
            Some(ev) => {
                let w = elem.width();
                let total = w * cap as u32;
                let shifted = self.temp(
                    &Ty::Array(Box::new(elem.clone()), cap),
                    Some(&format!(
                        "({ev} >> {})",
                        int_literal(w as i128, total.max(1))
                    )),
                );
                self.line(format!(
                    "{} = {{{dec}, {}}};",
                    updated.expr, shifted.expr
                ));
            }
            None => {
                self.line(format!("{} = {dec};", updated.expr));
            }
        }
        self.indent -= 1;
        self.line("end");
        self.shape("batch-drain-next");
        (result, updated)
    }

    // ---- bounded sequence snapshots + iterator adapters ----
    //
    // A drain/slice/iter (and an array converted by iter()/
    // into_iter()) is a packed snapshot {count, entries} with a
    // static capacity. Iterator adapters are pure bounded
    // transforms over that snapshot: each adapter unrolls over
    // the capacity, guards every step on the live count (and on
    // its short-circuit flag where Rust short-circuits), and
    // builds a fresh snapshot. Evaluation is eager at adapter
    // construction (the snapshot design): a closure bound into
    // an adapter value that is then only partially consumed has
    // still been evaluated for every live entry, where Rust's
    // lazy iterator would evaluate only the consumed prefix.
    // Terminal chains in one expression are exact; the eager
    // bound-adapter case is the stated divergence.

    fn guard(&mut self, cond: &str) {
        self.line(format!("if ({cond}) begin"));
        self.indent += 1;
    }

    fn end_guard(&mut self) {
        self.indent -= 1;
        self.line("end");
    }

    /// Convert a value to an Iter snapshot if it is a sequence:
    /// drain/slice/iter retype, array packs {len, entries}.
    fn seq_snapshot(&mut self, base: Value) -> Option<Value> {
        match &base.ty {
            Ty::Drain(e, cap) | Ty::Slice(e, cap) | Ty::Iter(e, cap) => {
                let ty = Ty::Iter(e.clone(), *cap);
                Some(Value::new(base.expr, ty))
            }
            Ty::Array(elem, len) => {
                let (elem, len) = ((**elem).clone(), *len);
                let ty = Ty::Iter(Box::new(elem.clone()), len);
                let base = self.materialize(base);
                let cw = Ty::count_width(len);
                let count = int_literal(len as i128, cw);
                let result = self.temp(&ty, None);
                if elem.width() > 0 && len > 0 {
                    self.line(format!("{} = {{{count}, {}}};", result.expr, base.expr));
                } else {
                    self.line(format!("{} = {count};", result.expr));
                }
                Some(result)
            }
            _ => None,
        }
    }

    fn seq_parts(&mut self, base: &Value) -> (Ty, usize, String, Option<String>) {
        let (elem, cap) = match &base.ty {
            Ty::Drain(e, cap) | Ty::Slice(e, cap) | Ty::Iter(e, cap) => {
                ((**e).clone(), *cap)
            }
            _ => unreachable!("seq_parts on non-sequence"),
        };
        let count = self.view_count(base, cap);
        let entries = self.view_entries(base, &elem, cap);
        (elem, cap, count, entries)
    }

    fn seq_item(
        &mut self,
        entries: &Option<String>,
        elem: &Ty,
        cap: usize,
        i: usize,
    ) -> Value {
        let sel = match entries {
            Some(ev) if cap > 0 => {
                let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                self.elem_select(ev, &idx, elem, cap)
            }
            _ => "1'b0".to_string(),
        };
        self.materialize(Value::new(sel, elem.clone()))
    }

    fn seq_out_new(&mut self, elem: Ty, cap: usize) -> SeqOut {
        let ty = Ty::Iter(Box::new(elem.clone()), cap);
        let cw = Ty::count_width(cap);
        let count_var = self.new_var(
            "seq_count",
            &Ty::Int {
                w: cw + 1,
                signed: false,
            },
        );
        let entries_var = if elem.width() > 0 && cap > 0 {
            Some(self.new_var("seq_entries", &Ty::Array(Box::new(elem.clone()), cap)))
        } else {
            None
        };
        let result = self.temp(&ty, None);
        SeqOut {
            elem,
            cap,
            cw,
            count_var,
            entries_var,
            result,
        }
    }

    fn seq_out_append(&mut self, out: &SeqOut, item: &Value) {
        if let Some(ev) = &out.entries_var {
            let idx_r = self.resize_value(&out.count_var, out.cw + 1, false, 32);
            let idx = self.temp(&Ty::Usize, Some(&idx_r));
            self.elem_assign(ev, &idx, &out.elem, out.cap, &item.expr.clone());
        }
        self.line(format!(
            "{} = ({} + {});",
            out.count_var,
            out.count_var,
            int_literal(1, out.cw + 1)
        ));
    }

    fn seq_out_finish(&mut self, out: SeqOut) -> Value {
        let count_r = self.resize_value(&out.count_var, out.cw + 1, false, out.cw);
        match &out.entries_var {
            Some(ev) => {
                self.line(format!("{} = {{{count_r}, {ev}}};", out.result.expr));
            }
            None => {
                self.line(format!("{} = {count_r};", out.result.expr));
            }
        }
        out.result
    }

    /// Sequence from an adapter argument expression (zip/chain):
    /// a drain/slice/iter/array value, or a const-bounded range.
    fn seq_from_expr(
        &mut self,
        e: &Expr,
        env: &mut Env,
        range_elem: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let inner = match e {
            Expr::Paren(p) => &*p.expr,
            Expr::Group(g) => &*g.expr,
            other => other,
        };
        if let Expr::Range(r) = inner {
            let start = match &r.start {
                Some(s) => self.resolver.const_eval(s, &env.subst).ok_or_else(|| {
                    EmitError(
                        "iterator range start is not constant (bounded const range only; spell take(n) on a const range for a runtime bound)"
                            .into(),
                    )
                })?,
                None => 0,
            };
            let (end, inclusive) = match &r.end {
                Some(en) => {
                    let v = self.resolver.const_eval(en, &env.subst).ok_or_else(|| {
                        EmitError(
                            "iterator range end is not constant (bounded const range only; spell take(n) on a const range for a runtime bound)"
                                .into(),
                        )
                    })?;
                    (v, matches!(r.limits, syn::RangeLimits::Closed(_)))
                }
                None => {
                    return err(
                        "open-ended iterator range is not lowerable (bounded const range only; spell (0..CAP).take(n))",
                    )
                }
            };
            let cap = if inclusive {
                end - start + 1
            } else {
                end - start
            };
            if cap < 0 || cap > 4096 {
                return err("iterator range unroll bound out of range");
            }
            let elem = range_elem.cloned().unwrap_or(Ty::Usize);
            let out = self.seq_out_new(elem.clone(), cap as usize);
            for i in 0..cap {
                let item = Value::new(
                    int_literal((start + i) as i128, elem.width().max(1)),
                    elem.clone(),
                );
                self.seq_out_append(&out, &item);
            }
            self.shape("iter-range");
            return Ok(self.seq_out_finish(out));
        }
        let v = self.lower_expr(e, env, None)?;
        match self.seq_snapshot(v) {
            Some(seq) => Ok(seq),
            None => err(
                "iterator adapter argument is not a bounded sequence (drain/slice/iter/array/const range only)",
            ),
        }
    }

    fn prepare_closure(
        &mut self,
        arg: &Expr,
        env: &Env,
    ) -> Result<ClosureCtx, EmitError> {
        let closure = match arg {
            Expr::Closure(c) => c.clone(),
            Expr::Paren(p) => match &*p.expr {
                Expr::Closure(c) => c.clone(),
                _ => {
                    return err(
                        "iterator adapter argument must be an inline closure (function values/paths are a named hole: purity §2)",
                    )
                }
            },
            _ => {
                return err(
                    "iterator adapter argument must be an inline closure (function values/paths are a named hole: purity §2)",
                )
            }
        };
        if closure.asyncness.is_some() {
            return err("async closure in iterator adapter is not lowerable");
        }
        let mut check = ClosureCheck {
            has_return: false,
            assigned_roots: Vec::new(),
        };
        self.check_closure_expr(&closure.body, env, &mut check)?;
        // A `move` closure captures by value: mutations of a
        // captured local persist across calls inside the closure
        // but do not write back to the outer local. Copy each
        // assigned captured local once, at adapter construction.
        let mut move_copies = HashMap::new();
        if closure.capture.is_some() {
            for name in &check.assigned_roots {
                if let Some(local) = env.locals.get(name).cloned() {
                    if !move_copies.contains_key(name) {
                        let sv = self.new_var(&format!("{name}_cap"), &local.ty);
                        if local.ty.width() > 0 {
                            self.line(format!("{sv} = {};", local.sv));
                        }
                        move_copies.insert(
                            name.clone(),
                            Local {
                                sv,
                                ty: local.ty,
                            },
                        );
                    }
                }
            }
        }
        Ok(ClosureCtx {
            closure,
            has_return: check.has_return,
            assigned_roots: check.assigned_roots,
            move_copies,
        })
    }

    fn check_closure_expr(
        &self,
        e: &Expr,
        env: &Env,
        check: &mut ClosureCheck,
    ) -> Result<(), EmitError> {
        match e {
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                if let Some((field_name, _)) = receiver_field(&mc.receiver, env) {
                    if let Some(field) = self.field_clone(&field_name) {
                        let allowed = match field.class {
                            FieldClass::State | FieldClass::Plain => {
                                matches!(method.as_str(), "get" | "is_init")
                            }
                            _ => false,
                        };
                        if !allowed {
                            return err(format!(
                                "iterator adapter closure touches component field {field_name} via {method}(): closures must be pure bounded expressions over the snapshot and captured locals (field mutation/caller calls spell a bounded for loop)"
                            ));
                        }
                    }
                }
                if is_local_mut_method(&method) {
                    if let Some(root) = expr_root_name(&mc.receiver) {
                        check.assigned_roots.push(root);
                    }
                }
                self.check_closure_expr(&mc.receiver, env, check)?;
                for a in &mc.args {
                    self.check_closure_expr(a, env, check)?;
                }
                Ok(())
            }
            Expr::Assign(a) => {
                if receiver_field(&a.left, env).is_some() {
                    return err(
                        "iterator adapter closure assigns a component field: closures must be pure bounded expressions over the snapshot and captured locals (spell a bounded for loop)",
                    );
                }
                if let Some(root) = expr_root_name(&a.left) {
                    check.assigned_roots.push(root);
                }
                self.check_closure_expr(&a.left, env, check)?;
                self.check_closure_expr(&a.right, env, check)
            }
            Expr::Binary(b) => {
                if is_assign_op(&b.op) {
                    if receiver_field(&b.left, env).is_some() {
                        return err(
                            "iterator adapter closure assigns a component field: closures must be pure bounded expressions over the snapshot and captured locals (spell a bounded for loop)",
                        );
                    }
                    if let Some(root) = expr_root_name(&b.left) {
                        check.assigned_roots.push(root);
                    }
                }
                self.check_closure_expr(&b.left, env, check)?;
                self.check_closure_expr(&b.right, env, check)
            }
            Expr::Call(c) => {
                for a in &c.args {
                    if let Expr::Reference(r) = a {
                        if r.mutability.is_some()
                            && receiver_field(&r.expr, env).is_some()
                        {
                            return err(
                                "iterator adapter closure passes a component field by &mut: closures must be pure bounded expressions over the snapshot and captured locals (spell a bounded for loop)",
                            );
                        }
                    }
                    self.check_closure_expr(a, env, check)?;
                }
                self.check_closure_expr(&c.func, env, check)
            }
            Expr::Return(r) => {
                check.has_return = true;
                match &r.expr {
                    Some(e) => self.check_closure_expr(e, env, check),
                    None => Ok(()),
                }
            }
            Expr::Block(b) => self.check_closure_block(&b.block, env, check),
            Expr::If(i) => {
                self.check_closure_expr(&i.cond, env, check)?;
                self.check_closure_block(&i.then_branch, env, check)?;
                if let Some((_, els)) = &i.else_branch {
                    self.check_closure_expr(els, env, check)?;
                }
                Ok(())
            }
            Expr::Match(m) => {
                self.check_closure_expr(&m.expr, env, check)?;
                for arm in &m.arms {
                    if let Some((_, g)) = &arm.guard {
                        self.check_closure_expr(g, env, check)?;
                    }
                    self.check_closure_expr(&arm.body, env, check)?;
                }
                Ok(())
            }
            Expr::While(w) => {
                self.check_closure_expr(&w.cond, env, check)?;
                self.check_closure_block(&w.body, env, check)
            }
            Expr::ForLoop(fl) => {
                self.check_closure_expr(&fl.expr, env, check)?;
                self.check_closure_block(&fl.body, env, check)
            }
            Expr::Loop(l) => self.check_closure_block(&l.body, env, check),
            Expr::Unary(u) => self.check_closure_expr(&u.expr, env, check),
            Expr::Field(f) => self.check_closure_expr(&f.base, env, check),
            Expr::Index(ix) => {
                self.check_closure_expr(&ix.expr, env, check)?;
                self.check_closure_expr(&ix.index, env, check)
            }
            Expr::Paren(p) => self.check_closure_expr(&p.expr, env, check),
            Expr::Group(g) => self.check_closure_expr(&g.expr, env, check),
            Expr::Reference(r) => self.check_closure_expr(&r.expr, env, check),
            Expr::Cast(c) => self.check_closure_expr(&c.expr, env, check),
            Expr::Tuple(t) => {
                for e in &t.elems {
                    self.check_closure_expr(e, env, check)?;
                }
                Ok(())
            }
            Expr::Array(a) => {
                for e in &a.elems {
                    self.check_closure_expr(e, env, check)?;
                }
                Ok(())
            }
            Expr::Repeat(r) => {
                self.check_closure_expr(&r.expr, env, check)?;
                self.check_closure_expr(&r.len, env, check)
            }
            Expr::Struct(s) => {
                for f in &s.fields {
                    self.check_closure_expr(&f.expr, env, check)?;
                }
                if let Some(rest) = &s.rest {
                    self.check_closure_expr(rest, env, check)?;
                }
                Ok(())
            }
            Expr::Range(r) => {
                if let Some(e) = &r.start {
                    self.check_closure_expr(e, env, check)?;
                }
                if let Some(e) = &r.end {
                    self.check_closure_expr(e, env, check)?;
                }
                Ok(())
            }
            Expr::Let(l) => self.check_closure_expr(&l.expr, env, check),
            Expr::Try(t) => self.check_closure_expr(&t.expr, env, check),
            Expr::Closure(c) => self.check_closure_expr(&c.body, env, check),
            Expr::Macro(m) => {
                if let Ok(args) =
                    syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                        .parse2(m.mac.tokens.clone())
                {
                    for a in &args {
                        self.check_closure_expr(a, env, check)?;
                    }
                }
                Ok(())
            }
            Expr::Break(b) => match &b.expr {
                Some(e) => self.check_closure_expr(e, env, check),
                None => Ok(()),
            },
            _ => Ok(()),
        }
    }

    fn check_closure_block(
        &self,
        block: &syn::Block,
        env: &Env,
        check: &mut ClosureCheck,
    ) -> Result<(), EmitError> {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Local(l) => {
                    if let Some(init) = &l.init {
                        self.check_closure_expr(&init.expr, env, check)?;
                    }
                }
                Stmt::Expr(e, _) => self.check_closure_expr(e, env, check)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Evaluate an adapter closure once, binding `params`
    /// (value, type) to the closure's parameter patterns.
    /// `direct` binds parameter `direct.0` straight to the SV
    /// variable `direct.1` (scan state: `*state = ..` writes
    /// through). Captured locals are the caller's locals
    /// (mutations write back), except `move` copies prepared in
    /// `prepare_closure`.
    fn eval_closure(
        &mut self,
        ctx: &ClosureCtx,
        params: Vec<Value>,
        direct: Option<(usize, String)>,
        expected: Option<&Ty>,
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        if ctx.closure.inputs.len() != params.len() {
            return err(format!(
                "iterator adapter closure takes {} parameters, {} supplied by the adapter",
                ctx.closure.inputs.len(),
                params.len()
            ));
        }
        let saved_locals = env.locals.clone();
        let saved_consts = env.const_locals.clone();
        let saved_sound = env.const_sound.clone();
        let saved_depth = env.cond_depth;
        let saved_stack = env.const_stack.clone();
        env.cond_depth = 0;
        env.const_stack.clear();
        let saved_loops = env.loop_flags.clone();
        let saved_return = env.return_var.clone();
        let saved_return_const = env.return_const;
        env.return_const = None;
        let saved_done = env.done_flag.clone();
        for (name, local) in &ctx.move_copies {
            env.locals.insert(name.clone(), local.clone());
        }
        env.loop_flags.clear();
        let (ret_var, done_flag) = if ctx.has_return {
            let ty = expected.cloned().ok_or_else(|| {
                EmitError(
                    "iterator adapter closure with `return` needs an expected result type (annotate the binding; spell if/else otherwise)"
                        .into(),
                )
            })?;
            let rv = self.new_var("closure_ret", &ty);
            let done = self.flag("closure_done");
            env.return_var = Some((rv.clone(), ty));
            env.done_flag = Some(done.clone());
            (Some(rv), Some(done))
        } else {
            env.return_var = None;
            env.done_flag = None;
            (None, None)
        };
        let result = (|| -> Result<Value, EmitError> {
            for (i, (pat, value)) in ctx.closure.inputs.iter().zip(params.iter()).enumerate() {
                let (pat, ann_ty) = match pat {
                    Pat::Type(pt) => {
                        let ann = self
                            .resolver
                            .resolve_type(&pt.ty, &env.subst)
                            .ok()
                            .filter(|t| t == &value.ty);
                        ((*pt.pat).clone(), ann)
                    }
                    p => (p.clone(), None),
                };
                let _ = ann_ty;
                if let Some((di, sv)) = &direct {
                    if *di == i {
                        if let Pat::Ident(id) = &pat {
                            env.locals.insert(
                                id.ident.to_string(),
                                Local {
                                    sv: sv.clone(),
                                    ty: value.ty.clone(),
                                },
                            );
                            continue;
                        }
                        return err(
                            "scan closure state parameter must be a plain identifier",
                        );
                    }
                }
                let value = self.materialize(value.clone());
                self.bind_pattern(&pat, &value, env)?;
            }
            let v = self.lower_expr(&ctx.closure.body, env, expected)?;
            match (&ret_var, &done_flag, expected) {
                (Some(rv), Some(done), Some(ty)) => {
                    let result = self.temp(ty, None);
                    self.guard(done);
                    if ty.width() > 0 {
                        self.line(format!("{} = {rv};", result.expr));
                    }
                    self.indent -= 1;
                    self.line("end else begin");
                    self.indent += 1;
                    let v = self.coerce(v, ty)?;
                    if ty.width() > 0 {
                        self.assign_result(&result.expr.clone(), &v.expr.clone(), env);
                    }
                    self.end_guard();
                    Ok(result)
                }
                _ => Ok(v),
            }
        })();
        env.locals = saved_locals;
        env.const_locals = saved_consts;
        env.const_sound = saved_sound;
        env.cond_depth = saved_depth;
        env.const_stack = saved_stack;
        // A captured local the closure assigned is no longer an
        // elaboration constant for later unroll bounds.
        for name in &ctx.assigned_roots {
            if !ctx.move_copies.contains_key(name) {
                env.const_locals.remove(name);
                env.const_sound.remove(name);
                *self.local_epoch.entry(name.clone()).or_insert(0) += 1;
            }
        }
        env.loop_flags = saved_loops;
        env.return_var = saved_return;
        env.return_const = saved_return_const;
        env.done_flag = saved_done;
        result
    }

    fn adapter_closure_arg(
        &mut self,
        method: &str,
        args: &[Expr],
        idx: usize,
        env: &Env,
    ) -> Result<ClosureCtx, EmitError> {
        let arg = args.get(idx).ok_or_else(|| {
            EmitError(format!("iterator adapter {method}() needs a closure argument"))
        })?;
        self.prepare_closure(arg, env)
    }

    /// Iterator adapters + terminals over a sequence snapshot.
    fn seq_adapter(
        &mut self,
        base: Value,
        method: &str,
        args: &[Expr],
        env: &mut Env,
        expected: Option<&Ty>,
        collect_target: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let base = self.materialize(base);
        let (elem, cap, count, entries) = self.seq_parts(&base);
        let cw = Ty::count_width(cap);
        let live = |i: usize| format!("({count} > {})", int_literal(i as i128, cw));
        self.shape(&format!("iter-adapter-{}", method.replace('_', "-")));
        match method {
            "map" => {
                let ctx = self.adapter_closure_arg(method, args, 0, env)?;
                let exp_elem = match expected {
                    Some(Ty::Iter(e, _)) | Some(Ty::Drain(e, _)) | Some(Ty::Slice(e, _)) => {
                        Some((**e).clone())
                    }
                    _ => None,
                };
                let mut out: Option<SeqOut> = None;
                if cap == 0 {
                    // No entries: evaluate once under a false
                    // guard only to learn the mapped type.
                    self.guard("1'b0");
                    let dummy = Value::new(int_literal(0, elem.width().max(1)), elem.clone());
                    let v = self.eval_closure(&ctx, vec![dummy], None, exp_elem.as_ref(), env)?;
                    self.end_guard();
                    out = Some(self.seq_out_new(v.ty.clone(), 0));
                }
                for i in 0..cap {
                    self.guard(&live(i));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    let v = self.eval_closure(&ctx, vec![item], None, exp_elem.as_ref(), env)?;
                    if out.is_none() {
                        out = Some(self.seq_out_new(v.ty.clone(), cap));
                    }
                    let o = out.as_ref().unwrap();
                    let v = self.coerce(v, &o.elem.clone())?;
                    let v = self.materialize(v);
                    self.seq_out_append(o, &v);
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out.unwrap()))
            }
            "filter" | "take_while" | "skip_while" => {
                let ctx = self.adapter_closure_arg(method, args, 0, env)?;
                let out = self.seq_out_new(elem.clone(), cap);
                let stopped = self.flag("seq_stopped");
                let skipping = self.flag("seq_skipping");
                if method == "skip_while" {
                    self.line(format!("{skipping} = 1'b1;"));
                }
                for i in 0..cap {
                    let cond = if method == "take_while" {
                        format!("{} && (!{stopped})", live(i))
                    } else {
                        live(i)
                    };
                    self.guard(&cond);
                    let item = self.seq_item(&entries, &elem, cap, i);
                    if method == "skip_while" {
                        self.guard(&skipping);
                        let pred = self.eval_closure(
                            &ctx,
                            vec![item.clone()],
                            None,
                            Some(&Ty::Bool),
                            env,
                        )?;
                        let pred = self.coerce(pred, &Ty::Bool)?;
                        let pred = self.materialize(pred);
                        self.guard(&format!("(!{})", pred.expr));
                        self.line(format!("{skipping} = 1'b0;"));
                        self.seq_out_append(&out, &item);
                        self.end_guard();
                        self.indent -= 1;
                        self.line("end else begin");
                        self.indent += 1;
                        self.seq_out_append(&out, &item);
                        self.end_guard();
                    } else {
                        let pred = self.eval_closure(
                            &ctx,
                            vec![item.clone()],
                            None,
                            Some(&Ty::Bool),
                            env,
                        )?;
                        let pred = self.coerce(pred, &Ty::Bool)?;
                        let pred = self.materialize(pred);
                        self.guard(&pred.expr.clone());
                        self.seq_out_append(&out, &item);
                        if method == "take_while" {
                            self.indent -= 1;
                            self.line("end else begin");
                            self.indent += 1;
                            self.line(format!("{stopped} = 1'b1;"));
                        }
                        self.end_guard();
                    }
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out))
            }
            "filter_map" => {
                let ctx = self.adapter_closure_arg(method, args, 0, env)?;
                let exp_elem = match expected {
                    Some(Ty::Iter(e, _)) | Some(Ty::Drain(e, _)) | Some(Ty::Slice(e, _)) => {
                        Some((**e).clone())
                    }
                    _ => None,
                };
                let exp_opt = exp_elem.clone().map(|e| Ty::Option(Box::new(e)));
                let mut out: Option<SeqOut> = None;
                if cap == 0 {
                    self.guard("1'b0");
                    let dummy = Value::new(int_literal(0, elem.width().max(1)), elem.clone());
                    let v = self.eval_closure(&ctx, vec![dummy], None, exp_opt.as_ref(), env)?;
                    self.end_guard();
                    let inner = match &v.ty {
                        Ty::Option(e) => (**e).clone(),
                        _ => {
                            return err(
                                "filter_map closure must return Option<U>",
                            )
                        }
                    };
                    out = Some(self.seq_out_new(inner, 0));
                }
                for i in 0..cap {
                    self.guard(&live(i));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    let v = self.eval_closure(&ctx, vec![item], None, exp_opt.as_ref(), env)?;
                    let inner_ty = match &v.ty {
                        Ty::Option(e) => (**e).clone(),
                        _ => return err("filter_map closure must return Option<U>"),
                    };
                    if out.is_none() {
                        out = Some(self.seq_out_new(inner_ty.clone(), cap));
                    }
                    let o = out.as_ref().unwrap();
                    let v = self.materialize(v);
                    let valid = slice_msb(&v.expr, v.width(), 0, 1);
                    let inner = Value::new(
                        slice_msb(&v.expr, v.width(), 1, inner_ty.width()),
                        inner_ty,
                    );
                    let inner = self.coerce(inner, &o.elem.clone())?;
                    let inner = self.materialize(inner);
                    self.guard(&valid);
                    self.seq_out_append(o, &inner);
                    self.end_guard();
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out.unwrap()))
            }
            "scan" => {
                let init_expr = args
                    .first()
                    .ok_or_else(|| EmitError("scan() needs an initial state".into()))?;
                let init = self.lower_expr(init_expr, env, None)?;
                let state_ty = init.ty.clone();
                let state_var = self.new_var("scan_state", &state_ty);
                if state_ty.width() > 0 {
                    self.line(format!("{state_var} = {};", init.expr));
                }
                let ctx = self.adapter_closure_arg(method, args, 1, env)?;
                let exp_elem = match expected {
                    Some(Ty::Iter(e, _)) | Some(Ty::Drain(e, _)) | Some(Ty::Slice(e, _)) => {
                        Some((**e).clone())
                    }
                    _ => None,
                };
                let exp_opt = exp_elem.clone().map(|e| Ty::Option(Box::new(e)));
                let stopped = self.flag("seq_stopped");
                let mut out: Option<SeqOut> = None;
                if cap == 0 {
                    self.guard("1'b0");
                    let dummy = Value::new(int_literal(0, elem.width().max(1)), elem.clone());
                    let state_v = Value::new(state_var.clone(), state_ty.clone());
                    let v = self.eval_closure(
                        &ctx,
                        vec![state_v, dummy],
                        Some((0, state_var.clone())),
                        exp_opt.as_ref(),
                        env,
                    )?;
                    self.end_guard();
                    let inner = match &v.ty {
                        Ty::Option(e) => (**e).clone(),
                        _ => return err("scan closure must return Option<U>"),
                    };
                    out = Some(self.seq_out_new(inner, 0));
                }
                for i in 0..cap {
                    self.guard(&format!("{} && (!{stopped})", live(i)));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    let state_v = Value::new(state_var.clone(), state_ty.clone());
                    let v = self.eval_closure(
                        &ctx,
                        vec![state_v, item],
                        Some((0, state_var.clone())),
                        exp_opt.as_ref(),
                        env,
                    )?;
                    let inner_ty = match &v.ty {
                        Ty::Option(e) => (**e).clone(),
                        _ => return err("scan closure must return Option<U>"),
                    };
                    if out.is_none() {
                        out = Some(self.seq_out_new(inner_ty.clone(), cap));
                    }
                    let o = out.as_ref().unwrap();
                    let v = self.materialize(v);
                    let valid = slice_msb(&v.expr, v.width(), 0, 1);
                    let inner = Value::new(
                        slice_msb(&v.expr, v.width(), 1, inner_ty.width()),
                        inner_ty,
                    );
                    let inner = self.coerce(inner, &o.elem.clone())?;
                    let inner = self.materialize(inner);
                    self.guard(&valid);
                    self.seq_out_append(o, &inner);
                    self.indent -= 1;
                    self.line("end else begin");
                    self.indent += 1;
                    self.line(format!("{stopped} = 1'b1;"));
                    self.end_guard();
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out.unwrap()))
            }
            "enumerate" => {
                let out_elem = Ty::Tuple(vec![Ty::Usize, elem.clone()]);
                let out = self.seq_out_new(out_elem.clone(), cap);
                for i in 0..cap {
                    self.guard(&live(i));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    let parts: Vec<(String, u32)> = vec![
                        (int_literal(i as i128, 32), 32),
                        (item.expr.clone(), elem.width()),
                    ];
                    let v = Value::new(concat_typed(&parts), out_elem.clone());
                    let v = self.materialize(v);
                    self.seq_out_append(&out, &v);
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out))
            }
            "zip" => {
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError("zip() needs an iterator argument".into()))?;
                let other = self.seq_from_expr(arg, env, None)?;
                let other = self.materialize(other);
                let (o_elem, o_cap, o_count, o_entries) = self.seq_parts(&other);
                let o_cw = Ty::count_width(o_cap);
                let out_cap = cap.min(o_cap);
                let out_elem = Ty::Tuple(vec![elem.clone(), o_elem.clone()]);
                let out = self.seq_out_new(out_elem.clone(), out_cap);
                for i in 0..out_cap {
                    self.guard(&format!(
                        "{} && ({o_count} > {})",
                        live(i),
                        int_literal(i as i128, o_cw)
                    ));
                    let a = self.seq_item(&entries, &elem, cap, i);
                    let b = self.seq_item(&o_entries, &o_elem, o_cap, i);
                    let parts: Vec<(String, u32)> = vec![
                        (a.expr.clone(), elem.width()),
                        (b.expr.clone(), o_elem.width()),
                    ];
                    let v = Value::new(concat_typed(&parts), out_elem.clone());
                    let v = self.materialize(v);
                    self.seq_out_append(&out, &v);
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out))
            }
            "chain" => {
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError("chain() needs an iterator argument".into()))?;
                let other = self.seq_from_expr(arg, env, Some(&elem))?;
                let other = self.materialize(other);
                let (o_elem, o_cap, o_count, o_entries) = self.seq_parts(&other);
                let o_cw = Ty::count_width(o_cap);
                let out = self.seq_out_new(elem.clone(), cap + o_cap);
                for i in 0..cap {
                    self.guard(&live(i));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    self.seq_out_append(&out, &item);
                    self.end_guard();
                }
                for i in 0..o_cap {
                    self.guard(&format!(
                        "({o_count} > {})",
                        int_literal(i as i128, o_cw)
                    ));
                    let item = self.seq_item(&o_entries, &o_elem, o_cap, i);
                    let item = self.coerce(item, &elem)?;
                    let item = self.materialize(item);
                    self.seq_out_append(&out, &item);
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out))
            }
            "rev" => {
                let out = self.seq_out_new(elem.clone(), cap);
                let count_r = self.resize_value(&count, cw, false, 32);
                let count_v = self.temp(&Ty::Usize, Some(&count_r));
                for i in 0..cap {
                    self.guard(&live(i));
                    let idx = self.temp(&Ty::Usize, None);
                    self.line(format!(
                        "{} = ({} - {});",
                        idx.expr,
                        count_v.expr,
                        int_literal(i as i128 + 1, 32)
                    ));
                    let sel = match &entries {
                        Some(ev) if cap > 0 => self.elem_select(ev, &idx, &elem, cap),
                        _ => "1'b0".to_string(),
                    };
                    let item = self.materialize(Value::new(sel, elem.clone()));
                    self.seq_out_append(&out, &item);
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out))
            }
            "take" | "skip" => {
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError(format!("{method}() needs a count")))?;
                let n = self.lower_expr(arg, env, Some(&Ty::Usize))?;
                let n = self.coerce(n, &Ty::Usize)?;
                let n = self.materialize(n);
                let out = self.seq_out_new(elem.clone(), cap);
                for i in 0..cap {
                    let cond = if method == "take" {
                        format!("{} && ({} > {})", live(i), n.expr, int_literal(i as i128, 32))
                    } else {
                        format!("{} && ({} <= {})", live(i), n.expr, int_literal(i as i128, 32))
                    };
                    self.guard(&cond);
                    let item = self.seq_item(&entries, &elem, cap, i);
                    self.seq_out_append(&out, &item);
                    self.end_guard();
                }
                Ok(self.seq_out_finish(out))
            }
            "fold" => {
                let init_expr = args
                    .first()
                    .ok_or_else(|| EmitError("fold() needs an initial value".into()))?;
                // An unsuffixed integer literal init takes the
                // item type (Rust infers the accumulator from
                // the closure body; the item type is the usual
                // fixed point).
                let acc_expected = match expected {
                    Some(t) => Some(t.clone()),
                    None if is_unsuffixed_int_lit(init_expr) && elem.is_int_like() => {
                        Some(elem.clone())
                    }
                    None => None,
                };
                let init = self.lower_expr(init_expr, env, acc_expected.as_ref())?;
                let acc_ty = acc_expected.unwrap_or_else(|| init.ty.clone());
                let init = self.coerce(init, &acc_ty)?;
                let acc_var = self.new_var("fold_acc", &acc_ty);
                if acc_ty.width() > 0 {
                    self.line(format!("{acc_var} = {};", init.expr));
                }
                let ctx = self.adapter_closure_arg(method, args, 1, env)?;
                for i in 0..cap {
                    self.guard(&live(i));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    let acc_v = Value::new(acc_var.clone(), acc_ty.clone());
                    let v = self.eval_closure(
                        &ctx,
                        vec![acc_v, item],
                        None,
                        Some(&acc_ty),
                        env,
                    )?;
                    let v = self.coerce(v, &acc_ty)?;
                    if acc_ty.width() > 0 {
                        self.line(format!("{acc_var} = {};", v.expr));
                    }
                    self.end_guard();
                }
                Ok(Value::new(acc_var, acc_ty))
            }
            "for_each" => {
                let ctx = self.adapter_closure_arg(method, args, 0, env)?;
                for i in 0..cap {
                    self.guard(&live(i));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    let _ = self.eval_closure(&ctx, vec![item], None, Some(&Ty::Unit), env)?;
                    self.end_guard();
                }
                Ok(Value::new("1'b0", Ty::Unit))
            }
            "any" | "all" | "find" | "position" => {
                let ctx = self.adapter_closure_arg(method, args, 0, env)?;
                let done = self.flag("seq_done");
                let result_ty = match method {
                    "find" => Ty::Option(Box::new(elem.clone())),
                    "position" => Ty::Option(Box::new(Ty::Usize)),
                    _ => Ty::Bool,
                };
                let result = self.temp(&result_ty, None);
                if method == "all" {
                    self.line(format!("{} = 1'b1;", result.expr));
                }
                for i in 0..cap {
                    self.guard(&format!("{} && (!{done})", live(i)));
                    let item = self.seq_item(&entries, &elem, cap, i);
                    let pred = self.eval_closure(
                        &ctx,
                        vec![item.clone()],
                        None,
                        Some(&Ty::Bool),
                        env,
                    )?;
                    let pred = self.coerce(pred, &Ty::Bool)?;
                    let pred = self.materialize(pred);
                    let hit = if method == "all" {
                        format!("(!{})", pred.expr)
                    } else {
                        pred.expr.clone()
                    };
                    self.guard(&hit);
                    match method {
                        "any" => self.line(format!("{} = 1'b1;", result.expr)),
                        "all" => self.line(format!("{} = 1'b0;", result.expr)),
                        "find" => {
                            if elem.width() > 0 {
                                self.line(format!(
                                    "{} = {{1'b1, {}}};",
                                    result.expr, item.expr
                                ));
                            } else {
                                self.line(format!("{} = 1'b1;", result.expr));
                            }
                        }
                        _ => {
                            self.line(format!(
                                "{} = {{1'b1, {}}};",
                                result.expr,
                                int_literal(i as i128, 32)
                            ));
                        }
                    }
                    self.line(format!("{done} = 1'b1;"));
                    self.end_guard();
                    self.end_guard();
                }
                Ok(result)
            }
            "count" => {
                let n = self.resize_value(&count, cw, false, 32);
                Ok(Value::new(n, Ty::Usize))
            }
            "last" => {
                let result_ty = Ty::Option(Box::new(elem.clone()));
                let result = self.temp(&result_ty, None);
                self.guard(&format!("({count} != {})", int_literal(0, cw)));
                let count_r = self.resize_value(&count, cw, false, 32);
                let idx = self.temp(&Ty::Usize, None);
                self.line(format!(
                    "{} = ({count_r} - {});",
                    idx.expr,
                    int_literal(1, 32)
                ));
                let sel = match &entries {
                    Some(ev) if cap > 0 => self.elem_select(ev, &idx, &elem, cap),
                    _ => "1'b0".to_string(),
                };
                if elem.width() > 0 {
                    self.line(format!("{} = {{1'b1, {sel}}};", result.expr));
                } else {
                    self.line(format!("{} = 1'b1;", result.expr));
                }
                self.end_guard();
                Ok(result)
            }
            // collect is CL-whitelisted (purity §2); the target
            // type decides. CL-admitted bounded targets are ()
            // and Option<()> (heap targets are banned storage,
            // fixed arrays/PendingBatch have no FromIterator in
            // Rust): the array/batch snapshot targets below are
            // the emitter's bounded form of the same terminal,
            // with pinned length faults. Length semantics:
            // array collect faults unless count == N exactly;
            // batch/snapshot collect faults on count > N (an
            // entry would be lost, like batch_push).
            "collect" => {
                let target = match (collect_target, expected) {
                    (Some(t), Some(e)) if t != e => {
                        return err(format!(
                            "iterator collect() target {} does not match the expected type {} (annotate one bounded target)",
                            t.describe(),
                            e.describe()
                        ));
                    }
                    (Some(t), _) => Some(t.clone()),
                    (None, Some(e)) => Some(e.clone()),
                    (None, None) => None,
                };
                let target = match target {
                    Some(t) => t,
                    None => {
                        return err(
                            "iterator collect() needs a bounded target type (spell collect::<[T; N]>() / collect::<PendingBatch<T, N>>() / collect::<()>() / collect::<Option<()>>() or annotate the binding; Vec is banned storage and an unannotated collect has no bounded snapshot form)",
                        );
                    }
                };
                // Element compatibility for array/batch targets.
                let elem_ok = |telem: &Ty| {
                    telem == &elem
                        || ((telem.is_int_like() || *telem == Ty::Bool)
                            && (elem.is_int_like() || elem == Ty::Bool))
                };
                match &target {
                    Ty::Unit => {
                        if elem != Ty::Unit && elem != Ty::Tuple(Vec::new()) {
                            return err(format!(
                                "iterator collect::<()>() needs () items, got {} (map to () first)",
                                elem.describe()
                            ));
                        }
                        // Items were evaluated eagerly building
                        // the snapshot; collect discards them
                        // (for_each without the closure).
                        self.shape("iter-collect-unit");
                        Ok(Value::new("1'b0", Ty::Unit))
                    }
                    Ty::Option(inner) if **inner == Ty::Unit => {
                        if elem != Ty::Option(Box::new(Ty::Unit))
                            && elem != Ty::Option(Box::new(Ty::Tuple(Vec::new()))) {
                            return err(format!(
                                "iterator collect::<Option<()>>() needs Option<()> items, got {} (map to Option<()> first)",
                                elem.describe()
                            ));
                        }
                        let result = self.flag("collect_ok");
                        self.line(format!("{result} = 1'b1;"));
                        for i in 0..cap {
                            self.guard(&live(i));
                            let item =
                                self.seq_item(&entries, &elem, cap, i);
                            self.guard(&format!("(!{})", item.expr));
                            self.line(format!("{result} = 1'b0;"));
                            self.end_guard();
                            self.end_guard();
                        }
                        self.shape("iter-collect-option-unit");
                        Ok(Value::new(result, target.clone()))
                    }
                    Ty::Array(telem, n) => {
                        let (telem, n) = ((**telem).clone(), *n);
                        if !elem_ok(&telem) {
                            return err(format!(
                                "iterator collect() into [{}; {n}] from {} items is not lowerable (element types must match)",
                                telem.describe(),
                                elem.describe()
                            ));
                        }
                        let count_r =
                            self.resize_value(&count, cw, false, 32);
                        self.assert_cond_class(
                            env,
                            "collect_len",
                            &format!(
                                "({count_r} == {})",
                                int_literal(n as i128, 32)
                            ),
                            &format!(
                                "collect() into [{0}; {n}] with count != {n}",
                                telem.describe()
                            ),
                        );
                        let mut items = Vec::new();
                        for i in 0..n.min(cap) {
                            // Entries beyond the live count stay
                            // zero; the length fault above is
                            // the pinned semantics.
                            let out_i = if telem.width() > 0 {
                                let v = self.new_var("collect_elem", &telem);
                                self.guard(&live(i));
                                let item =
                                    self.seq_item(&entries, &elem, cap, i);
                                let item = self.coerce(item, &telem)?;
                                self.line(format!("{v} = {};", item.expr));
                                self.end_guard();
                                Value::new(v, telem.clone())
                            } else {
                                Value::new("1'b0", telem.clone())
                            };
                            items.push(out_i);
                        }
                        while items.len() < n {
                            items.push(Value::new(
                                int_literal(0, telem.width().max(1)),
                                telem.clone(),
                            ));
                        }
                        self.shape("iter-collect-array");
                        Ok(self.pack_array_value(telem, items))
                    }
                    Ty::Batch(telem, n)
                    | Ty::Drain(telem, n)
                    | Ty::Slice(telem, n)
                    | Ty::Iter(telem, n) => {
                        let (telem, n) = ((**telem).clone(), *n);
                        if !elem_ok(&telem) {
                            return err(format!(
                                "iterator collect() into a bounded {} snapshot from {} items is not lowerable (element types must match)",
                                telem.describe(),
                                elem.describe()
                            ));
                        }
                        let count_r =
                            self.resize_value(&count, cw, false, 32);
                        self.assert_cond_class(
                            env,
                            "collect_len",
                            &format!(
                                "({count_r} <= {})",
                                int_literal(n as i128, 32)
                            ),
                            &format!(
                                "collect() into PendingBatch<{}, {n}> snapshot with count > {n} (entry would be lost)",
                                telem.describe()
                            ),
                        );
                        let out = self.seq_out_new(telem.clone(), n);
                        for i in 0..n.min(cap) {
                            self.guard(&live(i));
                            let item =
                                self.seq_item(&entries, &elem, cap, i);
                            let item = self.coerce(item, &telem)?;
                            let item = self.materialize(item);
                            self.seq_out_append(&out, &item);
                            self.end_guard();
                        }
                        let v = self.seq_out_finish(out);
                        self.shape("iter-collect-batch");
                        Ok(Value::new(v.expr, target.clone()))
                    }
                    _ => err(format!(
                        "iterator collect() into {} is not a bounded collect target (spell [T; N] / PendingBatch<T, N> snapshot / () / Option<()>; Vec and other heap targets are banned storage)",
                        target.describe()
                    )),
                }
            }
            // sum/product are NOT CL-admitted: absent from the
            // purity whitelist because plain-integer overflow
            // flips with the overflow-checks profile (spec
            // §1/§2; the macro rejects them). The emitter
            // rejects matching CL, never silently wraps/faults.
            "sum" | "product" => err(format!(
                "iterator {method}() is not CL-admitted (not in the purity whitelist: plain-integer fold whose overflow flips with the overflow-checks profile, spec §1/§2; spell fold with a checked/wrapping closure, e.g. fold(0, |a, v| a.wrapping_add(v)))"
            )),
            _ => err(format!(
                "iterator adapter/terminal {method}() is a named hole (map/filter/filter_map/scan/enumerate/zip/chain/rev/take/skip/take_while/skip_while/fold/for_each/any/all/find/position/count/last lower over the snapshot)"
            )),
        }
    }

    /// Local PendingBatch value methods (count carried in the
    /// packed {count, entries} value). Mutating methods on a
    /// place are handled in lower_method_call with writeback;
    /// here a temporary's update is discarded.
    fn local_batch_method(
        &mut self,
        base: Value,
        method: &str,
        args: &[Expr],
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let (elem, cap) = match &base.ty {
            Ty::Batch(e, cap) => ((**e).clone(), *cap),
            _ => unreachable!(),
        };
        let base = self.materialize(base);
        let count = self.view_count(&base, cap);
        let cw = Ty::count_width(cap);
        match method {
            "len" => {
                self.shape("batch-len");
                self.shape("local-batch");
                Ok(Value::new(self.resize_value(&count, cw, false, 32), Ty::Usize))
            }
            "is_empty" => Ok(Value::new(
                format!("({count} == {})", int_literal(0, cw)),
                Ty::Bool,
            )),
            "is_full" => {
                if cap == 0 {
                    return Ok(Value::bool_lit(true));
                }
                Ok(Value::new(
                    format!("({count} >= {})", int_literal(cap as i128, cw)),
                    Ty::Bool,
                ))
            }
            "capacity" => Ok(Value::new(int_literal(cap as i128, 32), Ty::Usize)),
            "as_slice" => {
                self.shape("batch-slice-value");
                self.shape("local-batch");
                Ok(Value::new(base.expr, Ty::Slice(Box::new(elem), cap)))
            }
            "iter" => {
                self.shape("batch-iter-value");
                self.shape("local-batch");
                Ok(Value::new(base.expr, Ty::Iter(Box::new(elem), cap)))
            }
            "drain" => {
                self.shape("batch-drain-value");
                self.shape("local-batch");
                Ok(Value::new(base.expr, Ty::Drain(Box::new(elem), cap)))
            }
            "push" => {
                let _ = self.local_batch_push(base, args, env)?;
                Ok(Value::new("1'b0", Ty::Unit))
            }
            "clear" => Ok(Value::new("1'b0", Ty::Unit)),
            _ => {
                let _ = expected;
                err(format!(
                    "local PendingBatch method {method} is a named P1 hole (len/is_empty/is_full/capacity/as_slice/iter/drain/push/clear/index lower)"
                ))
            }
        }
    }

    /// Updated local batch value after push (asserts batch_push
    /// against the carried count; cap 0 always asserts).
    fn local_batch_push(
        &mut self,
        base: Value,
        args: &[Expr],
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        let (elem, cap) = match &base.ty {
            Ty::Batch(e, cap) => ((**e).clone(), *cap),
            _ => unreachable!(),
        };
        let arg = args
            .first()
            .ok_or_else(|| EmitError("batch push() needs a value".into()))?;
        let v = self.lower_expr(arg, env, Some(&elem))?;
        let v = self.coerce(v, &elem)?;
        let base = self.materialize(base);
        let count = self.view_count(&base, cap);
        let cw = Ty::count_width(cap);
        let room = if cap == 0 {
            "1'b0".to_string()
        } else {
            format!("({count} < {})", int_literal(cap as i128, cw))
        };
        self.assert_cond_class(
            env, "batch_push",
            &room,
            &format!("push() on full local PendingBatch (cap {cap})"),
        );
        let entries = self.view_entries(&base, &elem, cap);
        if let Some(ev) = &entries {
            if cap > 0 {
                let count_r = self.resize_value(&count, cw, false, 32);
                let idx = self.temp(&Ty::Usize, Some(&count_r));
                self.elem_assign(ev, &idx, &elem, cap, &v.expr.clone());
            }
        }
        let inc = format!("({count} + {})", int_literal(1, cw));
        let result = self.temp(&base.ty.clone(), None);
        match &entries {
            Some(ev) if cap > 0 && elem.width() > 0 => {
                self.line(format!("{} = {{{inc}, {ev}}};", result.expr));
            }
            _ => {
                self.line(format!("{} = {inc};", result.expr));
            }
        }
        self.shape("batch-push");
        self.shape("local-batch");
        Ok(result)
    }

    /// Local Poison value methods (init bit carried in the
    /// packed {init, payload} value).
    fn local_poison_method(
        &mut self,
        base: Value,
        method: &str,
        args: &[Expr],
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        let elem = match &base.ty {
            Ty::Poison(e) => (**e).clone(),
            _ => unreachable!(),
        };
        let base = self.materialize(base);
        let init_bit = slice_msb(&base.expr, base.width(), 0, 1);
        match method {
            "get" => {
                self.assert_cond_class(
                    env, "poison_init",
                    &init_bit,
                    "read of uninit Poison value before any write (D5 init assertion)",
                );
                self.shape("poison-get");
                Ok(Value::new(
                    slice_msb(&base.expr, base.width(), 1, elem.width()),
                    elem,
                ))
            }
            "is_init" => Ok(Value::new(init_bit, Ty::Bool)),
            "set" => {
                // Temporary receiver: update discarded (place
                // receivers write back in lower_method_call).
                let arg = args
                    .first()
                    .ok_or_else(|| EmitError("poison set() needs a value".into()))?;
                let _ = self.lower_expr(arg, env, Some(&elem))?;
                self.shape("poison-set");
                Ok(Value::new("1'b0", Ty::Unit))
            }
            _ => err(format!(
                "local Poison method {method} is a named P1 hole (get/is_init/set lower)"
            )),
        }
    }

    fn value_method(
        &mut self,
        base: Value,
        method: &str,
        args: &[Expr],
        turbo: &[u32],
        env: &mut Env,
        expected: Option<&Ty>,
        collect_target: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        if base.ty.is_float() {
            return self.float_method(base, method, args, env);
        }
        // Const<T> extraction/casts (§1) are transparent: the
        // wrapper carries no bits. Guarded to value types a Const
        // can wrap, so Poison/Option/slot get forms keep their
        // own arms below.
        if args.is_empty()
            && matches!(method, "get" | "as_usize" | "as_u64" | "as_i64")
            && matches!(
                base.ty,
                Ty::Bool
                    | Ty::Int { .. }
                    | Ty::Bits { .. }
                    | Ty::Usize
                    | Ty::Isize
                    | Ty::Struct { .. }
                    | Ty::Enum { .. }
                    | Ty::Tuple(_)
                    | Ty::Array(_, _)
            )
        {
            self.shape("const-get");
            return match method {
                "get" => Ok(base),
                "as_usize" => self.coerce(base, &Ty::Usize),
                "as_u64" => self.coerce(
                    base,
                    &Ty::Int {
                        w: 64,
                        signed: false,
                    },
                ),
                _ => self.coerce(
                    base,
                    &Ty::Int {
                        w: 64,
                        signed: true,
                    },
                ),
            };
        }
        match &base.ty {
            Ty::Option(elem) => {
                let elem = (**elem).clone();
                let base_m = self.materialize(base);
                let valid = slice_msb(&base_m.expr, base_m.width(), 0, 1);
                match method {
                    "is_some" => {
                        self.shape("option-test");
                        Ok(Value::new(valid, Ty::Bool))
                    }
                    "is_none" => Ok(Value::new(format!("(!{valid})"), Ty::Bool)),
                    "unwrap" | "expect" => {
                        let msg = if method == "expect" {
                            match args.first() {
                                Some(Expr::Lit(l)) => match &l.lit {
                                    syn::Lit::Str(st) => {
                                        format!("expect() on None: {}", st.value())
                                    }
                                    _ => "expect() on None".to_string(),
                                },
                                _ => "expect() on None".to_string(),
                            }
                        } else {
                            "unwrap() on None".to_string()
                        };
                        self.assert_cond_class(env, "unwrap", &valid, &msg);
                        self.shape("option-unwrap");
                        Ok(Value::new(
                            slice_msb(&base_m.expr, base_m.width(), 1, elem.width()),
                            elem,
                        ))
                    }
                    "unwrap_or" => {
                        let d = self.lower_expr(&args[0], env, Some(&elem))?;
                        let d = self.coerce(d, &elem)?;
                        let inner = slice_msb(&base_m.expr, base_m.width(), 1, elem.width());
                        Ok(Value::new(
                            format!("({valid} ? {inner} : ({}))", d.expr),
                            elem,
                        ))
                    }
                    _ => err(format!("Option method {method} is a named P1 hole")),
                }
            }
            Ty::Bits { w } => {
                let w = *w;
                let base_m = self.materialize(base);
                match method {
                    "get" => {
                        let idx = self.lower_expr(&args[0], env, Some(&Ty::Usize))?;
                        let idx = self.coerce(idx, &Ty::Usize)?;
                        self.bounds_assert(env, &idx, w as usize, "Bits::get");
                        let sel = self.elem_select(&base_m.expr, &idx, &Ty::Bool, w as usize);
                        self.shape("bits-get");
                        Ok(Value::new(sel, Ty::Bool))
                    }
                    "set" => {
                        // Mutating method on a local: handled by
                        // assignment-place path when receiver is a
                        // place; here receiver is a value copy.
                        err("Bits::set on a non-place receiver (bind to a local first)")
                    }
                    "slice" => {
                        let m = turbo.first().copied().ok_or_else(|| {
                            EmitError("Bits::slice::<M>(lo) needs turbofish M".into())
                        })?;
                        if m > w {
                            return err("Bits::slice out of range");
                        }
                        self.shape("bits-slice");
                        match self.resolver.const_eval(&args[0], &env.subst) {
                            Some(lo) => {
                                if lo < 0 || lo as u32 + m > w {
                                    return err("Bits::slice out of range");
                                }
                                let hi = lo as u32 + m - 1;
                                Ok(Value::new(
                                    format!("{}[{hi}:{}]", base_m.expr, lo),
                                    Ty::Bits { w: m },
                                ))
                            }
                            None => {
                                // Dynamic lo: CL panics when
                                // lo + M > N; assert it, then
                                // shift-and-truncate.
                                let lo = self.lower_expr(&args[0], env, Some(&Ty::Usize))?;
                                let lo = self.coerce(lo, &Ty::Usize)?;
                                self.assert_cond_class(
                                    env, "bounds",
                                    &format!(
                                        "(({}) <= {})",
                                        lo.expr,
                                        int_literal((w - m) as i128, 32)
                                    ),
                                    "Bits::slice lo out of range (lo + M > N)",
                                );
                                self.shape("bounds-assertion");
                                let shifted = self.temp(
                                    &Ty::Bits { w },
                                    Some(&format!("(({}) >> ({}))", base_m.expr, lo.expr)),
                                );
                                Ok(Value::new(
                                    slice_msb(&shifted.expr, w, w - m, m),
                                    Ty::Bits { w: m },
                                ))
                            }
                        }
                    }
                    "concat" => {
                        let other = self.lower_expr(&args[0], env, None)?;
                        let ow = other.width();
                        self.shape("bits-concat");
                        Ok(Value::new(
                            format!("{{{}, ({})}}", base_m.expr, other.expr),
                            Ty::Bits { w: w + ow },
                        ))
                    }
                    "zext" | "sext" | "sign_extend" => {
                        let m = turbo.first().copied().ok_or_else(|| {
                            EmitError("Bits::zext/sext::<M> needs turbofish M".into())
                        })?;
                        if m < w {
                            return err("Bits extension target narrower than source");
                        }
                        self.shape("bits-extend");
                        let e = self.resize_value(&base_m.expr, w, method != "zext", m);
                        Ok(Value::new(e, Ty::Bits { w: m }))
                    }
                    "to_u64" => {
                        self.shape("bits-convert");
                        Ok(Value::new(
                            self.resize_value(&base_m.expr, w, false, 64),
                            Ty::Int {
                                w: 64,
                                signed: false,
                            },
                        ))
                    }
                    "to_u128" => Ok(Value::new(
                        self.resize_value(&base_m.expr, w, false, 128),
                        Ty::Int {
                            w: 128,
                            signed: false,
                        },
                    )),
                    "to_i128" => Ok(Value::new(
                        self.resize_value(&base_m.expr, w, true, 128),
                        Ty::Int {
                            w: 128,
                            signed: true,
                        },
                    )),
                    "to_bool" => Ok(Value::new(
                        format!("({} != {})", base_m.expr, int_literal(0, w)),
                        Ty::Bool,
                    )),
                    "is_zero" => Ok(Value::new(
                        format!("({} == {})", base_m.expr, int_literal(0, w)),
                        Ty::Bool,
                    )),
                    "width" => Ok(Value::new(int_literal(w as i128, 32), Ty::Usize)),
                    "wrapping_add" | "wrapping_sub" | "wrapping_mul" => {
                        let rhs = self.lower_expr(&args[0], env, Some(&base_m.ty))?;
                        if let (Some(l), Some(r)) =
                            (const_of_expr(&base_m.expr), const_of_expr(&rhs.expr))
                        {
                            let v = match method {
                                "wrapping_add" => l.checked_add(r),
                                "wrapping_sub" => l.checked_sub(r),
                                _ => l.checked_mul(r),
                            };
                            if let Some(v) = v {
                                self.shape("bits-arithmetic");
                                return Ok(Value::new(
                                    int_literal(v, base_m.width()),
                                    base_m.ty.clone(),
                                ));
                            }
                        }
                        let op = match method {
                            "wrapping_add" => "+",
                            "wrapping_sub" => "-",
                            _ => "*",
                        };
                        let ty = base_m.ty.clone();
                        let t = self.temp(
                            &ty,
                            Some(&format!("(({}) {op} ({}))", base_m.expr, rhs.expr)),
                        );
                        self.shape("bits-arithmetic");
                        Ok(t)
                    }
                    "wrapping_neg" => {
                        let ty = base_m.ty.clone();
                        let t = self.temp(
                            &ty,
                            Some(&format!("({} - ({}))", int_literal(0, w), base_m.expr)),
                        );
                        Ok(t)
                    }
                    _ => err(format!("Bits method {method} is a named P1 hole")),
                }
            }
            Ty::Int { .. } | Ty::Usize | Ty::Isize => {
                let (w, signed) = match &base.ty {
                    Ty::Int { w, signed } => (*w, *signed),
                    Ty::Usize => (32, false),
                    _ => (32, true),
                };
                let ty = base.ty.clone();
                match method {
                    "wrapping_add" | "wrapping_sub" | "wrapping_mul" | "wrapping_div"
                    | "wrapping_rem" => {
                        let rhs = self.lower_expr(&args[0], env, Some(&ty))?;
                        let rhs = self.coerce(rhs, &ty)?;
                        if w < 127 {
                            if let (Some(l), Some(r)) =
                                (const_of_expr(&base.expr), const_of_expr(&rhs.expr))
                            {
                            let interp = |v: i128| -> i128 {
                                if signed && v >= (1i128 << (w - 1)) {
                                    v - (1i128 << w)
                                } else {
                                    v
                                }
                            };
                            let (l, r) = (interp(l), interp(r));
                            let v = match method {
                                "wrapping_add" => l.checked_add(r),
                                "wrapping_sub" => l.checked_sub(r),
                                "wrapping_mul" => l.checked_mul(r),
                                "wrapping_div" if r != 0 => Some(l / r),
                                "wrapping_rem" if r != 0 => Some(l % r),
                                _ => None,
                            };
                            if let Some(v) = v {
                                if method == "wrapping_div" || method == "wrapping_rem" {
                                    self.record_divmod_source(
                                        env,
                                        method == "wrapping_div",
                                        w,
                                        true,
                                        format!("{method}({})", args[0].to_token_stream()),
                                    );
                                }
                                self.shape("wrapping-arithmetic");
                                return Ok(Value::new(int_literal(v, w), ty.clone()));
                            }
                            }
                        }
                        let op = match method {
                            "wrapping_add" => "+",
                            "wrapping_sub" => "-",
                            "wrapping_mul" => "*",
                            "wrapping_div" => "/",
                            _ => "%",
                        };
                        if op == "/" || op == "%" {
                            self.record_divmod_source(
                                env,
                                op == "/",
                                w,
                                const_of_expr(&rhs.expr).is_some(),
                                format!("{method}({})", args[0].to_token_stream()),
                            );
                            self.assert_cond_class(
                                env, "div_zero",
                                &format!("(({}) != {})", rhs.expr, int_literal(0, w)),
                                "wrapping div/rem by zero faults in CL",
                            );
                        }
                        let expr = if signed && (op == "/" || op == "%") {
                            format!("($signed({}) {op} $signed({}))", base.expr, rhs.expr)
                        } else {
                            format!("(({}) {op} ({}))", base.expr, rhs.expr)
                        };
                        self.shape("wrapping-arithmetic");
                        let t = self.temp(&ty, Some(&expr));
                        Ok(t)
                    }
                    "wrapping_neg" => {
                        let t = self.temp(
                            &ty,
                            Some(&format!("({} - ({}))", int_literal(0, w), base.expr)),
                        );
                        Ok(t)
                    }
                    "wrapping_shl" | "wrapping_shr" => {
                        // Rust wrapping shifts mask the shift
                        // amount modulo the bit width; SV shifts
                        // do not, so mask explicitly. Signed
                        // wrapping_shr is arithmetic.
                        let rhs = self.lower_expr(
                            &args[0],
                            env,
                            Some(&Ty::Int {
                                w: 32,
                                signed: false,
                            }),
                        )?;
                        let rhs = self.materialize(rhs);
                        let masked = format!(
                            "(({}) % {})",
                            rhs.expr,
                            int_literal(w as i128, rhs.width().max(1))
                        );
                        let expr = match (method, signed) {
                            ("wrapping_shl", _) => {
                                format!("(({}) << {masked})", base.expr)
                            }
                            (_, true) => {
                                format!("($signed({}) >>> {masked})", base.expr)
                            }
                            _ => format!("(({}) >> {masked})", base.expr),
                        };
                        self.shape("wrapping-arithmetic");
                        self.shape("shift");
                        let t = self.temp(&ty, Some(&expr));
                        Ok(t)
                    }
                    "saturating_add" | "saturating_sub" | "saturating_mul" => {
                        let rhs = self.lower_expr(&args[0], env, Some(&ty))?;
                        let rhs = self.coerce(rhs, &ty)?;
                        let op = match method {
                            "saturating_add" => "+",
                            "saturating_sub" => "-",
                            _ => "*",
                        };
                        let ext_w = if op == "*" { 2 * w + 2 } else { w + 2 };
                        let l = self.resize_value(&base.expr, w, signed, ext_w);
                        let r = self.resize_value(&rhs.expr, w, signed, ext_w);
                        let ext_ty = Ty::Int {
                            w: ext_w,
                            signed: true,
                        };
                        let ext =
                            self.temp(&ext_ty, Some(&format!("($signed({l}) {op} $signed({r}))")));
                        let min_lit = int_bound_literal(w, signed, true, ext_w);
                        let max_lit = int_bound_literal(w, signed, false, ext_w);
                        let result = self.temp(&ty, None);
                        self.line(format!(
                            "if ($signed({}) > $signed({})) begin",
                            ext.expr,
                            max_lit
                        ));
                        self.indent += 1;
                        self.line(format!(
                            "{} = {};",
                            result.expr,
                            int_bound_literal(w, signed, false, w)
                        ));
                        self.indent -= 1;
                        self.line(format!(
                            "end else if ($signed({}) < $signed({})) begin",
                            ext.expr,
                            min_lit
                        ));
                        self.indent += 1;
                        self.line(format!(
                            "{} = {};",
                            result.expr,
                            int_bound_literal(w, signed, true, w)
                        ));
                        self.indent -= 1;
                        self.line("end else begin");
                        self.indent += 1;
                        let ext_r = self.resize_value(&ext.expr, ext_w, true, w);
                        self.line(format!("{} = {ext_r};", result.expr));
                        self.indent -= 1;
                        self.line("end");
                        self.shape("saturating-arithmetic");
                        Ok(result)
                    }
                    "checked_add" | "checked_sub" | "checked_mul" | "checked_div"
                    | "checked_rem" => {
                        let rhs = self.lower_expr(&args[0], env, Some(&ty))?;
                        let rhs = self.coerce(rhs, &ty)?;
                        let op = match method {
                            "checked_add" => "+",
                            "checked_sub" => "-",
                            "checked_mul" => "*",
                            "checked_div" => "/",
                            _ => "%",
                        };
                        let result_ty = Ty::Option(Box::new(ty.clone()));
                        let result = self.temp(&result_ty, None);
                        if op == "/" || op == "%" {
                            self.record_divmod_source(
                                env,
                                op == "/",
                                w,
                                const_of_expr(&rhs.expr).is_some(),
                                format!("{method}({})", args[0].to_token_stream()),
                            );
                            // checked_div/rem return None on a
                            // zero divisor and on signed MIN / -1
                            // (MIN % -1 likewise); neither faults.
                            let ok = if signed {
                                format!(
                                    "((({}) != {}) && !((({}) == {}) && (({}) == {})))",
                                    rhs.expr,
                                    int_literal(0, w),
                                    base.expr,
                                    int_literal(signed_min(w), w),
                                    rhs.expr,
                                    int_literal(-1, w)
                                )
                            } else {
                                format!("(({}) != {})", rhs.expr, int_literal(0, w))
                            };
                            self.line(format!("if ({ok}) begin"));
                            self.indent += 1;
                            let expr = if signed {
                                format!("($signed({}) {op} $signed({}))", base.expr, rhs.expr)
                            } else {
                                format!("(({}) {op} ({}))", base.expr, rhs.expr)
                            };
                            let t = self.temp(&ty, Some(&expr));
                            self.line(format!("{} = {{1'b1, {}}};", result.expr, t.expr));
                            self.indent -= 1;
                            self.line("end");
                        } else {
                            let ext_w = if op == "*" { 2 * w + 2 } else { w + 2 };
                            let l = self.resize_value(&base.expr, w, signed, ext_w);
                            let r = self.resize_value(&rhs.expr, w, signed, ext_w);
                            let ext_ty = Ty::Int {
                                w: ext_w,
                                signed: true,
                            };
                            let ext = self
                                .temp(&ext_ty, Some(&format!("($signed({l}) {op} $signed({r}))")));
                            let min_lit = int_bound_literal(w, signed, true, ext_w);
                            let max_lit = int_bound_literal(w, signed, false, ext_w);
                            // Signed literals via $signed (as in the
                            // overflow assertion): bare unsigned
                            // literals make the comparison unsigned,
                            // which misjudges negative in-range
                            // results for signed checked arithmetic.
                            self.line(format!(
                                "if (($signed({}) >= $signed({})) && ($signed({}) <= $signed({}))) begin",
                                ext.expr,
                                min_lit,
                                ext.expr,
                                max_lit
                            ));
                            self.indent += 1;
                            let ext_r = self.resize_value(&ext.expr, ext_w, true, w);
                            self.line(format!("{} = {{1'b1, {ext_r}}};", result.expr));
                            self.indent -= 1;
                            self.line("end");
                        }
                        self.shape("checked-arithmetic");
                        Ok(result)
                    }
                    "unsigned_abs" => {
                        if !signed {
                            return Ok(base);
                        }
                        let out_ty = Ty::Int { w, signed: false };
                        let base_m = self.materialize(base);
                        Ok(Value::new(
                            format!(
                                "({}[{}] ? ({} - ({})) : {})",
                                base_m.expr,
                                w - 1,
                                int_literal(0, w),
                                base_m.expr,
                                base_m.expr
                            ),
                            out_ty,
                        ))
                    }
                    "abs_diff" => {
                        let rhs = self.lower_expr(&args[0], env, Some(&ty))?;
                        let rhs = self.coerce(rhs, &ty)?;
                        let out_ty = if signed {
                            Ty::Int { w, signed: false }
                        } else {
                            ty.clone()
                        };
                        let cmp = if signed {
                            format!("($signed({}) >= $signed({}))", base.expr, rhs.expr)
                        } else {
                            format!("(({}) >= ({}))", base.expr, rhs.expr)
                        };
                        let t = self.temp(
                            &out_ty,
                            Some(&format!(
                                "({cmp} ? (({}) - ({})) : (({}) - ({})))",
                                base.expr, rhs.expr, rhs.expr, base.expr
                            )),
                        );
                        Ok(t)
                    }
                    "min" | "max" => {
                        let rhs = self.lower_expr(&args[0], env, Some(&ty))?;
                        let rhs = self.coerce(rhs, &ty)?;
                        let cmp_op = if method == "min" { "<=" } else { ">=" };
                        let cmp = if signed {
                            format!("($signed({}) {cmp_op} $signed({}))", base.expr, rhs.expr)
                        } else {
                            format!("(({}) {cmp_op} ({}))", base.expr, rhs.expr)
                        };
                        Ok(Value::new(
                            format!("({cmp} ? ({}) : ({}))", base.expr, rhs.expr),
                            ty,
                        ))
                    }
                    "clamp" => {
                        let lo = self.lower_expr(&args[0], env, Some(&ty))?;
                        let hi = self.lower_expr(&args[1], env, Some(&ty))?;
                        let (lo, hi) = (self.coerce(lo, &ty)?, self.coerce(hi, &ty)?);
                        // Rust clamp panics when lo > hi.
                        let lo_le_hi = if signed {
                            format!(
                                "($signed({}) <= $signed({}))",
                                lo.expr, hi.expr
                            )
                        } else {
                            format!("(({}) <= ({}))", lo.expr, hi.expr)
                        };
                        self.assert_cond_class(
                            env, "clamp",
                            &lo_le_hi,
                            "clamp() with lo > hi (fault in CL)",
                        );
                        let (lt, gt) = if signed {
                            (
                                format!("($signed({}) < $signed({}))", base.expr, lo.expr),
                                format!("($signed({}) > $signed({}))", base.expr, hi.expr),
                            )
                        } else {
                            (
                                format!("(({}) < ({}))", base.expr, lo.expr),
                                format!("(({}) > ({}))", base.expr, hi.expr),
                            )
                        };
                        Ok(Value::new(
                            format!(
                                "({lt} ? ({}) : ({gt} ? ({}) : ({})))",
                                lo.expr, hi.expr, base.expr
                            ),
                            ty,
                        ))
                    }
                    "count_ones" | "count_zeros" | "leading_zeros" | "trailing_zeros" => {
                        // Rust returns u32 for all of these. No
                        // $countones: Icarus support is not
                        // universal, and a generated adder /
                        // priority tree synthesizes the same.
                        if matches!(ty, Ty::Usize | Ty::Isize) {
                            return err(format!(
                                "integer method {method} on usize/isize: the SV index domain is 32-bit, so the count would not be width-truthful (D2); cast to a sized integer first"
                            ));
                        }
                        let base_m = self.materialize(base);
                        let bit = |i: u32| format!("{}[{i}]", base_m.expr);
                        let expr = match method {
                            "count_ones" | "count_zeros" => {
                                let want = if method == "count_ones" {
                                    "1'b1"
                                } else {
                                    "1'b0"
                                };
                                let mut terms: Vec<String> = (0..w)
                                    .map(|i| format!("(({} == {want}) ? 32'd1 : 32'd0)", bit(i)))
                                    .collect();
                                // Pairwise adder tree keeps the
                                // expression depth logarithmic.
                                while terms.len() > 1 {
                                    let mut next = Vec::new();
                                    let mut it = terms.into_iter();
                                    while let Some(a) = it.next() {
                                        match it.next() {
                                            Some(b) => next.push(format!("({a} + {b})")),
                                            None => next.push(a),
                                        }
                                    }
                                    terms = next;
                                }
                                terms.pop().unwrap_or_else(|| "32'd0".to_string())
                            }
                            _ => {
                                // Priority chain from the counted
                                // end; the all-matching word
                                // counts the full width.
                                let want = "1'b0";
                                let order: Vec<u32> = if method.starts_with("leading") {
                                    (0..w).rev().collect()
                                } else {
                                    (0..w).collect()
                                };
                                let mut expr = int_literal(w as i128, 32);
                                for (n, i) in order.iter().enumerate().rev() {
                                    expr = format!(
                                        "(({} != {want}) ? {} : {expr})",
                                        bit(*i),
                                        int_literal(n as i128, 32)
                                    );
                                }
                                expr
                            }
                        };
                        self.shape("bit-count");
                        Ok(Value::new(
                            expr,
                            Ty::Int {
                                w: 32,
                                signed: false,
                            },
                        ))
                    }
                    "ilog2" => {
                        if matches!(ty, Ty::Usize | Ty::Isize) {
                            return err(
                                "integer method ilog2 on usize/isize: the SV index domain is 32-bit, so the result would not be width-truthful (D2); cast to a sized integer first",
                            );
                        }
                        let base_m = self.materialize(base);
                        // Rust ilog2 panics on 0 (and on negative
                        // signed values): D3 assertion.
                        let nonzero = if signed {
                            format!("($signed({}) > 0)", base_m.expr)
                        } else {
                            format!("(({}) != {})", base_m.expr, int_literal(0, w))
                        };
                        self.assert_cond_class(
                            env, "ilog2",
                            &nonzero,
                            "ilog2 of zero/negative (plain-integer fault, D3)",
                        );
                        // Priority chain, highest set bit wins:
                        // build low-to-high so the top bit's
                        // test ends up outermost.
                        let mut expr = int_literal(0, 32);
                        for i in 0..w {
                            expr = format!(
                                "(({}[{}] == 1'b1) ? {} : {expr})",
                                base_m.expr,
                                i,
                                int_literal(i as i128, 32)
                            );
                        }
                        self.shape("bit-count");
                        Ok(Value::new(
                            expr,
                            Ty::Int {
                                w: 32,
                                signed: false,
                            },
                        ))
                    }
                    "rotate_left" | "rotate_right" => {
                        let n = self.lower_expr(
                            &args[0],
                            env,
                            Some(&Ty::Int {
                                w: 32,
                                signed: false,
                            }),
                        )?;
                        let n = self.coerce(
                            n,
                            &Ty::Int {
                                w: 32,
                                signed: false,
                            },
                        )?;
                        let base_m = self.materialize(base);
                        let n_m = self.materialize(n);
                        // Rust masks the rotation amount modulo
                        // the width.
                        let shift = format!("(({}) % {})", n_m.expr, int_literal(w as i128, 32));
                        let expr = if method == "rotate_left" {
                            format!(
                                "(({} << {shift}) | ({} >> ({} - {shift})))",
                                base_m.expr,
                                base_m.expr,
                                int_literal(w as i128, 32)
                            )
                        } else {
                            format!(
                                "(({} >> {shift}) | ({} << ({} - {shift})))",
                                base_m.expr,
                                base_m.expr,
                                int_literal(w as i128, 32)
                            )
                        };
                        self.shape("bitwise");
                        Ok(self.temp(&ty, Some(&expr)))
                    }
                    "swap_bytes" => {
                        if w % 8 != 0 {
                            return err(format!(
                                "swap_bytes on a {w}-bit integer is not lowerable"
                            ));
                        }
                        let base_m = self.materialize(base);
                        let bytes = w / 8;
                        let parts: Vec<String> = (0..bytes)
                            .map(|i| {
                                let lo = i * 8;
                                format!("{}[{}:{}]", base_m.expr, lo + 7, lo)
                            })
                            .collect();
                        self.shape("bitwise");
                        if bytes == 1 {
                            Ok(base_m)
                        } else {
                            Ok(Value::new(format!("{{{}}}", parts.join(", ")), ty.clone()))
                        }
                    }
                    _ => {
                        err(format!(
                            "integer method {method} on `{}` is a named P1 hole",
                            base.ty.describe()
                        ))
                    }
                }
            }
            Ty::Drain(elem, cap) | Ty::Slice(elem, cap) | Ty::Iter(elem, cap) => {
                let (elem, cap) = ((**elem).clone(), *cap);
                let kind = match &base.ty {
                    Ty::Drain(..) => "drain",
                    Ty::Slice(..) => "slice",
                    _ => "iter",
                };
                let base_m = self.materialize(base);
                let cw = Ty::count_width(cap);
                let count = self.view_count(&base_m, cap);
                match method {
                    "len" => {
                        self.shape("batch-len");
                        Ok(Value::new(self.resize_value(&count, cw, false, 32), Ty::Usize))
                    }
                    "is_empty" => Ok(Value::new(
                        format!("({count} == {})", int_literal(0, cw)),
                        Ty::Bool,
                    )),
                    "next" if kind != "slice" => {
                        // Temporary iterator: updated state is
                        // discarded with the temporary.
                        let (result, _updated) = self.view_next(base_m, &elem, cap);
                        Ok(result)
                    }
                    "count" => Ok(Value::new(
                        self.resize_value(&count, cw, false, 32),
                        Ty::Usize,
                    )),
                    "size_hint" if kind != "slice" => {
                        let n = self.resize_value(&count, cw, false, 32);
                        let t = self.temp(
                            &Ty::Tuple(vec![Ty::Usize, Ty::Usize]),
                            Some(&format!("{{{n}, {n}}}")),
                        );
                        Ok(t)
                    }
                    "first" | "last" if kind == "slice" => {
                        let result_ty = Ty::Option(Box::new(elem.clone()));
                        let result = self.temp(&result_ty, None);
                        self.line(format!(
                            "if ({count} != {}) begin",
                            int_literal(0, cw)
                        ));
                        self.indent += 1;
                        let entries = self.view_entries(&base_m, &elem, cap);
                        let sel = match &entries {
                            Some(ev) => {
                                let idx = if method == "first" {
                                    Value::new(int_literal(0, 32), Ty::Usize)
                                } else {
                                    let t = self.temp(&Ty::Usize, None);
                                    let cr = self.resize_value(&count, cw, false, 32);
                                    self.line(format!(
                                        "{} = ({cr} - {});",
                                        t.expr,
                                        int_literal(1, 32)
                                    ));
                                    t
                                };
                                self.elem_select(ev, &idx, &elem, cap)
                            }
                            None => "1'b0".to_string(),
                        };
                        if elem.width() > 0 {
                            self.line(format!("{} = {{1'b1, {sel}}};", result.expr));
                        } else {
                            self.line(format!("{} = 1'b1;", result.expr));
                        }
                        self.indent -= 1;
                        self.line("end");
                        self.shape("batch-entry-read");
                        Ok(result)
                    }
                    "get" if kind == "slice" => {
                        let idx = self.lower_expr(&args[0], env, Some(&Ty::Usize))?;
                        let idx = self.coerce(idx, &Ty::Usize)?;
                        let result_ty = Ty::Option(Box::new(elem.clone()));
                        let result = self.temp(&result_ty, None);
                        // Full-width compare: truncating the
                        // index to count width would alias
                        // get(9) onto a live entry.
                        let count_r = self.resize_value(&count, cw, false, 32);
                        self.line(format!(
                            "if ({count_r} > ({})) begin",
                            idx.expr
                        ));
                        self.indent += 1;
                        let entries = self.view_entries(&base_m, &elem, cap);
                        let sel = match &entries {
                            Some(ev) => self.elem_select(ev, &idx, &elem, cap),
                            None => "1'b0".to_string(),
                        };
                        if elem.width() > 0 {
                            self.line(format!("{} = {{1'b1, {sel}}};", result.expr));
                        } else {
                            self.line(format!("{} = 1'b1;", result.expr));
                        }
                        self.indent -= 1;
                        self.line("end");
                        self.shape("batch-entry-read");
                        Ok(result)
                    }
                    "contains" if kind == "slice" => {
                        let arg = self.lower_expr(&args[0], env, Some(&elem))?;
                        let arg = self.coerce(arg, &elem)?;
                        let result = self.flag("contains");
                        let entries = self.view_entries(&base_m, &elem, cap);
                        if let Some(ev) = entries {
                            for i in 0..cap {
                                let idx =
                                    Value::new(int_literal(i as i128, 32), Ty::Usize);
                                let sel = self.elem_select(&ev, &idx, &elem, cap);
                                self.line(format!(
                                    "if (({count} > {}) && ({sel} == {})) begin",
                                    int_literal(i as i128, cw),
                                    arg.expr
                                ));
                                self.indent += 1;
                                self.line(format!("{result} = 1'b1;"));
                                self.indent -= 1;
                                self.line("end");
                            }
                        }
                        self.shape("batch-entry-read");
                        Ok(Value::new(result, Ty::Bool))
                    }
                    "iter" if kind == "slice" => {
                        self.shape("batch-iter-value");
                        Ok(Value::new(
                            base_m.expr.clone(),
                            Ty::Iter(Box::new(elem), cap),
                        ))
                    }
                    "into_iter" | "copied" | "cloned" if kind != "slice" => {
                        self.shape("batch-iter-value");
                        Ok(Value::new(
                            base_m.expr.clone(),
                            Ty::Iter(Box::new(elem), cap),
                        ))
                    }
                    "into_iter" if kind == "slice" => {
                        self.shape("batch-iter-value");
                        Ok(Value::new(
                            base_m.expr.clone(),
                            Ty::Iter(Box::new(elem), cap),
                        ))
                    }
                    // Iter::as_slice is the CL-valid spelling of
                    // drain/iter indexing; drain as_slice is the
                    // same snapshot retype (emitter extension).
                    "as_slice" => Ok(Value::new(
                        base_m.expr.clone(),
                        Ty::Slice(Box::new(elem), cap),
                    )),
                    "map" | "filter" | "filter_map" | "scan" | "enumerate" | "zip"
                    | "chain" | "rev" | "take" | "skip" | "take_while" | "skip_while"
                    | "fold" | "for_each" | "any" | "all" | "find" | "position"
                    | "collect" | "sum" | "product" => {
                        self.seq_adapter(base_m, method, args, env, expected, collect_target)
                    }
                    "last" if kind != "slice" => {
                        self.seq_adapter(base_m, method, args, env, expected, collect_target)
                    }
                    _ => err(format!(
                        "batch {kind} method {method} is a named P1 hole (len/is_empty/next/count/first/last/get/iter/as_slice and the iterator adapters map/filter/filter_map/scan/enumerate/zip/chain/rev/take/skip/take_while/skip_while/fold/for_each/any/all/find/position lower over the snapshot)"
                    )),
                }
            }
            Ty::Batch(..) => self.local_batch_method(base, method, args, env, expected),
            Ty::Poison(..) => self.local_poison_method(base, method, args, env),
            // Local Next/Pending snapshot values (whole-array
            // iter/as_slice/first/last/get elements, P5): packed
            // {valid, payload}; reads assert like the field form,
            // writes through a snapshot are named, never dropped.
            Ty::Next(elem) | Ty::Pending(elem) => {
                let elem = (**elem).clone();
                let is_next = matches!(base.ty, Ty::Next(_));
                let base_m = self.materialize(base);
                let valid = slice_msb(&base_m.expr, base_m.width(), 0, 1);
                match method {
                    "valid" => {
                        self.shape(if is_next {
                            "next-valid-test"
                        } else {
                            "slot-valid-test"
                        });
                        Ok(Value::new(valid, Ty::Bool))
                    }
                    "peek" => {
                        self.assert_cond_class(
                            env,
                            if is_next { "next_peek" } else { "slot_peek" },
                            &valid,
                            if is_next {
                                "peek() on invalid Next snapshot"
                            } else {
                                "peek() on invalid Pending snapshot"
                            },
                        );
                        self.shape(if is_next {
                            "next-peek"
                        } else {
                            "slot-peek"
                        });
                        Ok(Value::new(
                            slice_msb(&base_m.expr, base_m.width(), 1, elem.width()),
                            elem,
                        ))
                    }
                    _ => err(format!(
                        "{} snapshot method {method} is a named hole (valid/peek lower over the snapshot; set/take/consume write through the field element, not a snapshot value)",
                        if is_next { "Next" } else { "Pending" }
                    )),
                }
            }
            Ty::Array(elem, len) => {
                let (elem, len) = ((**elem).clone(), *len);
                match method {
                    "len" => Ok(Value::new(int_literal(len as i128, 32), Ty::Usize)),
                    "is_empty" => Ok(Value::bool_lit(len == 0)),
                    "iter" | "into_iter" => {
                        self.shape("array-iter-value");
                        Ok(self.seq_snapshot(base).unwrap())
                    }
                    "as_slice" | "first" | "last" | "get" | "contains" => {
                        // Slice methods through Deref: convert
                        // to a slice snapshot and dispatch.
                        let seq = self.seq_snapshot(base).unwrap();
                        let slice = Value::new(
                            seq.expr,
                            Ty::Slice(Box::new(elem), len),
                        );
                        if method == "as_slice" {
                            Ok(slice)
                        } else {
                            self.value_method(slice, method, args, turbo, env, expected, collect_target)
                        }
                    }
                    "map" => {
                        // [T; N]::map: adapter over the array
                        // snapshot, entries back out as an array.
                        let seq = self.seq_snapshot(base).unwrap();
                        let mapped = self.seq_adapter(seq, method, args, env, None, None)?;
                        let (m_elem, m_cap) = match &mapped.ty {
                            Ty::Iter(e, cap) => ((**e).clone(), *cap),
                            _ => unreachable!(),
                        };
                        let mapped = self.materialize(mapped);
                        let entries = self.view_entries(&mapped, &m_elem, m_cap);
                        Ok(Value::new(
                            entries.unwrap_or_else(|| "1'b0".to_string()),
                            Ty::Array(Box::new(m_elem), len),
                        ))
                    }
                    _ => err(format!(
                        "array method {method} is a named P1 hole (len/is_empty/iter/into_iter/as_slice/first/last/get/contains/map lower; iterator adapters spell iter().{method}())"
                    )),
                }
            }
            Ty::Bool => match method {
                "then_some" => {
                    let v = self.lower_expr(&args[0], env, None)?;
                    let result_ty = Ty::Option(Box::new(v.ty.clone()));
                    Ok(Value::new(
                        format!(
                            "(({}) ? {{1'b1, ({})}} : {})",
                            base.expr,
                            v.expr,
                            int_literal(0, result_ty.width())
                        ),
                        result_ty,
                    ))
                }
                _ => err(format!("bool method {method} is a named P1 hole")),
            },
            Ty::ProbeVal(inner) => {
                let inner = (**inner).clone();
                match method {
                    // Transform-without-read: lower the offset
                    // for its own checks/assertions, discard
                    // it; the result is still zero-width.
                    "wrapping_add" | "wrapping_sub" => {
                        let rhs = self.lower_expr(&args[0], env, Some(&inner))?;
                        let _ = self.coerce(rhs, &inner)?;
                        self.shape("probe-val");
                        Ok(Value::new("1'b0", Ty::ProbeVal(Box::new(inner))))
                    }
                    "clone" => Ok(Value::new("1'b0", Ty::ProbeVal(Box::new(inner)))),
                    "probe_value" => err(
                        "probe payload (spec §1): `.probe_value()` in checked code reads a ProbeVal<T> tag back into design logic; probe payload is excluded from SV/VPP emission and read from testbench code only",
                    ),
                    _ => err(format!(
                        "probe payload (spec §1): method {method} on ProbeVal<{}> is not lowerable; design code may only stamp (ProbeVal::new), propagate, clone, and wrapping_add/wrapping_sub a probe payload value",
                        inner.describe()
                    )),
                }
            }
            Ty::Struct { name, .. } | Ty::Enum { name, .. } => {
                // cl_pure impl method on a value type.
                let name = name.clone();
                let m = self
                    .world
                    .methods_of(&name)
                    .into_iter()
                    .find(|m| m.name == method && matches!(m.kind, MethodKind::Plain));
                match m {
                    Some(m) => self.inline_method(m, Some(base), args, env, expected, None),
                    None => err(format!(
                        "method {method} on {name} not found in supplied sources (helper must be #[cl_pure] and supplied)"
                    )),
                }
            }
            _ => err(format!(
                "method {method} on {} is a named P1 hole",
                base.ty.describe()
            )),
        }
    }

    fn lower_call(
        &mut self,
        c: &syn::ExprCall,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let args: Vec<Expr> = c.args.iter().cloned().collect();
        if let Expr::Path(p) = &*c.func {
            let segs: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            let last = segs.last().cloned().unwrap_or_default();
            // Some(v)
            if last == "Some" && segs.len() == 1 {
                let elem_exp = match expected {
                    Some(Ty::Option(e)) => Some((**e).clone()),
                    _ => None,
                };
                let v = self.lower_expr(&args[0], env, elem_exp.as_ref())?;
                self.shape("option-value");
                let result_ty = Ty::Option(Box::new(v.ty.clone()));
                if v.width() == 0 {
                    return Ok(Value::new("1'b1", result_ty));
                }
                return Ok(Value::new(format!("{{1'b1, ({})}}", v.expr), result_ty));
            }
            // ProbeVal<T> construction (spec §1 probe
            // payload): stamp a tag, zero-width in SV. The
            // argument is lowered for its own checks and
            // discarded; inner type from turbofish
            // (`ProbeVal::<u64>::new(x)`), expected type, or
            // the argument type.
            if segs.len() >= 2
                && segs[segs.len() - 2] == "ProbeVal"
                && matches!(last.as_str(), "new" | "default" | "from")
            {
                let seg = &p.path.segments[segs.len() - 2];
                let seg_ty = {
                    let mut path = syn::Path {
                        leading_colon: None,
                        segments: syn::punctuated::Punctuated::new(),
                    };
                    path.segments.push(seg.clone());
                    self.resolver
                        .resolve_type(&Type::Path(syn::TypePath { qself: None, path }), &env.subst)
                        .ok()
                        .filter(|t| matches!(t, Ty::ProbeVal(_)))
                };
                let inner_exp = match expected {
                    Some(Ty::ProbeVal(e)) => Some((**e).clone()),
                    _ => match &seg_ty {
                        Some(Ty::ProbeVal(e)) => Some((**e).clone()),
                        _ => None,
                    },
                };
                let arg_ty = if last == "default" {
                    None
                } else {
                    let a = args.first().ok_or_else(|| {
                        EmitError("ProbeVal::new needs exactly one argument".into())
                    })?;
                    let v = self.lower_expr(a, env, inner_exp.as_ref())?;
                    if let Some(e) = &inner_exp {
                        let _ = self.coerce(v.clone(), e)?;
                    }
                    Some(v.ty.clone())
                };
                let ty = match (seg_ty, expected, inner_exp, arg_ty) {
                    (Some(t), _, _, _) => t,
                    (_, Some(t @ Ty::ProbeVal(_)), _, _) => t.clone(),
                    (_, _, Some(e), _) => Ty::ProbeVal(Box::new(e)),
                    (_, _, _, Some(a)) => Ty::ProbeVal(Box::new(a)),
                    _ => {
                        return err(
                            "ProbeVal::default() needs a type annotation or turbofish (let x: ProbeVal<u64> = ProbeVal::default();)",
                        )
                    }
                };
                self.shape("probe-val");
                return Ok(Value::new("1'b0", ty));
            }
            // `Default::default()` at a ProbeVal<T> expected type.
            if segs.len() >= 2
                && segs[segs.len() - 2] == "Default"
                && last == "default"
                && matches!(expected, Some(Ty::ProbeVal(_)))
            {
                self.shape("probe-val");
                return Ok(Value::new("1'b0", expected.unwrap().clone()));
            }
            // Local PendingBatch / Poison constructors:
            // `PendingBatch::new()` / `::default()` (empty,
            // count 0), `Poison::uninit()` (init 0). The type
            // comes from the expected type (annotation) or the
            // turbofish segment `PendingBatch::<T, N>::new()`.
            if segs.len() >= 2
                && ((segs[segs.len() - 2] == "PendingBatch"
                    && matches!(last.as_str(), "new" | "default"))
                    || (segs[segs.len() - 2] == "Poison" && last == "uninit")
                    || (segs[segs.len() - 2] == "Default" && last == "default"))
            {
                let seg = &p.path.segments[segs.len() - 2];
                let seg_ty = {
                    let mut path = syn::Path {
                        leading_colon: None,
                        segments: syn::punctuated::Punctuated::new(),
                    };
                    path.segments.push(seg.clone());
                    self.resolver
                        .resolve_type(&Type::Path(syn::TypePath { qself: None, path }), &env.subst)
                        .ok()
                };
                let ty = match (seg_ty, expected) {
                    (Some(t), _) if matches!(t, Ty::Batch(..) | Ty::Poison(..)) => t,
                    (_, Some(t @ (Ty::Batch(..) | Ty::Poison(..)))) => t.clone(),
                    _ => {
                        return err(
                            "local PendingBatch/Poison constructor needs a type annotation or turbofish (let mut b: PendingBatch<T, N> = PendingBatch::new();)",
                        )
                    }
                };
                self.shape(if matches!(ty, Ty::Batch(..)) {
                    "local-batch"
                } else {
                    "poison-value"
                });
                return Ok(Value::new(int_literal(0, ty.width().max(1)), ty));
            }
            // Bits::<N>::from_u64/from_u128/from_bool, ::zero/ones
            if matches!(
                last.as_str(),
                "from_u64" | "from_u128" | "from_bool" | "zero" | "ones"
            ) && segs.iter().any(|s| s == "Bits")
            {
                let w = match expected {
                    Some(Ty::Bits { w }) => *w,
                    _ => self
                        .resolver
                        .bits_width(&p.path, &env.subst)
                        .ok_or_else(|| {
                            EmitError(
                                "Bits constructor needs an expected Bits<N> type or turbofish"
                                    .into(),
                            )
                        })?,
                };
                self.shape("bits-construct");
                return match last.as_str() {
                    "zero" => Ok(Value::new(int_literal(0, w), Ty::Bits { w })),
                    "ones" => Ok(Value::new(int_literal(-1, w), Ty::Bits { w })),
                    "from_bool" => {
                        let v = self.lower_expr(&args[0], env, Some(&Ty::Bool))?;
                        Ok(Value::new(
                            self.resize_value(&v.expr, 1, false, w),
                            Ty::Bits { w },
                        ))
                    }
                    _ => {
                        let v = self.lower_expr(&args[0], env, None)?;
                        let v = self.materialize(v);
                        Ok(Value::new(
                            self.resize_value(&v.expr, v.width(), false, w),
                            Ty::Bits { w },
                        ))
                    }
                };
            }
            // Associated float functions: f64::from_bits(x),
            // f64::sqrt(a), f64::min(a, b), ... (simulation
            // model; named refusal without the opt-in).
            if segs.len() >= 2
                && matches!(segs[segs.len() - 2].as_str(), "f32" | "f64")
            {
                if !self.cfg.latency_sim_model {
                    return err(format!(
                        "float function {} is excluded from the synth subset (MVP); opt into EmitConfig::latency_sim_model(true) for the NON-SYNTHESIZABLE simulation model",
                        segs.join("::")
                    ));
                }
                let w = if segs[segs.len() - 2] == "f32" { 32 } else { 64 };
                let ty = Ty::Float { w };
                if last == "from_bits" {
                    if args.len() != 1 {
                        return err("f64::from_bits needs exactly one argument");
                    }
                    let v = self.lower_expr(
                        &args[0],
                        env,
                        Some(&Ty::Int {
                            w,
                            signed: false,
                        }),
                    )?;
                    let v = self.coerce(
                        v,
                        &Ty::Int {
                            w,
                            signed: false,
                        },
                    )?;
                    self.shape("float-packed");
                    return Ok(Value::new(v.expr, ty));
                }
                if args.is_empty() {
                    return err(format!(
                        "float function {} needs a receiver argument",
                        segs.join("::")
                    ));
                }
                let base = self.lower_expr(&args[0], env, Some(&ty))?;
                let base = self.coerce(base, &ty)?;
                return self.float_method(base, &last, &args[1..], env);
            }
            // Enum tuple variant construction.
            if let Some(v) = self.try_variant_construct(&segs, &args, env, expected)? {
                return Ok(v);
            }
            // Tuple struct construction.
            if segs.len() == 1 {
                if let Some(sd) = self.world.structs.get(&last).cloned() {
                    if sd.component.is_none()
                        && sd
                            .fields
                            .iter()
                            .all(|f| f.name.chars().all(|c| c.is_ascii_digit()))
                        && !sd.fields.is_empty()
                    {
                        let ty = self
                            .resolver
                            .resolve_type(&syn::parse_str::<Type>(&last).unwrap(), &env.subst)?;
                        let field_tys: Vec<Ty> = match &ty {
                            Ty::Struct { fields, .. } => {
                                fields.iter().map(|(_, t)| t.clone()).collect()
                            }
                            _ => Vec::new(),
                        };
                        let mut parts: Vec<(String, u32)> = Vec::new();
                        for (a, ft) in args.iter().zip(field_tys.iter()) {
                            let v = self.lower_expr(a, env, Some(ft))?;
                            let v = self.coerce(v, ft)?;
                            parts.push((v.expr.clone(), ft.width()));
                        }
                        self.shape("tuple-struct-value");
                        return Ok(Value::new(concat_typed(&parts), ty));
                    }
                }
            }
            // Associated helper Type::f / Self::f.
            if segs.len() >= 2 {
                let type_name = if segs[segs.len() - 2] == "Self" {
                    env.self_type.clone().unwrap_or_default()
                } else {
                    segs[segs.len() - 2].clone()
                };
                if let Some(m) = self
                    .world
                    .methods_of(&type_name)
                    .into_iter()
                    .find(|m| m.name == last && matches!(m.kind, MethodKind::Plain))
                {
                    return self.inline_method(m, None, &args, env, expected, Some(&p.path));
                }
            }
            // Free helper fn.
            let qual = segs.join("::");
            if let Some(f) = self.world.find_fn_in(&qual, &env.body_id).cloned() {
                return self.inline_fn(&f, &args, env, expected, Some(&p.path));
            }
            return err(format!(
                "call to `{qual}`: no helper/constructor definition in supplied sources (helpers must be #[cl_pure] and supplied; recursion is excluded)"
            ));
        }
        err("indirect call in synth action is a named P1 hole")
    }

    fn try_variant_construct(
        &mut self,
        segs: &[String],
        args: &[Expr],
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Option<Value>, EmitError> {
        let vname = segs.last().cloned().unwrap_or_default();
        // Determine enum type: expected, else qualified name, else
        // unique enum containing the variant.
        let mut candidates: Vec<Ty> = Vec::new();
        if let Some(Ty::Enum { variants, .. }) = expected {
            if variants.iter().any(|(n, _)| *n == vname) {
                candidates.push(expected.unwrap().clone());
            }
        }
        if candidates.is_empty() && segs.len() >= 2 {
            let ename = &segs[segs.len() - 2];
            if self.world.enums.contains_key(ename) {
                if let Ok(ty) = self
                    .resolver
                    .resolve_type(&syn::parse_str::<Type>(ename).unwrap(), &env.subst)
                {
                    candidates.push(ty);
                }
            }
        }
        if candidates.is_empty() {
            for (ename, ed) in &self.world.enums {
                if ed.variants.iter().any(|(n, _)| *n == vname) {
                    if let Ok(ty) = self
                        .resolver
                        .resolve_type(&syn::parse_str::<Type>(ename).unwrap(), &env.subst)
                    {
                        candidates.push(ty);
                    }
                }
            }
        }
        if candidates.len() != 1 {
            return Ok(None);
        }
        let ty = candidates.into_iter().next().unwrap();
        if let Ty::Enum { variants, .. } = &ty {
            let pos = variants.iter().position(|(n, _)| *n == vname).unwrap();
            let payload_tys = variants[pos].1.clone();
            if payload_tys.len() != args.len() {
                return Ok(None);
            }
            let mut parts = Vec::new();
            for (a, pt) in args.iter().zip(payload_tys.iter()) {
                let v = self.lower_expr(a, env, Some(pt))?;
                let v = self.coerce(v, pt)?;
                parts.push(v.expr.clone());
            }
            self.shape("enum-value");
            Ok(Some(Value::new(self.enum_const(&ty, pos, &parts), ty)))
        } else {
            Ok(None)
        }
    }

    fn lower_struct_lit(
        &mut self,
        s: &syn::ExprStruct,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let name = path_last(&s.path);
        // Enum struct-variant.
        if let Some(Ty::Enum { variants, .. }) = expected {
            if let Some(pos) = variants.iter().position(|(n, _)| *n == name) {
                let ty = expected.unwrap().clone();
                let payload_tys = variants[pos].1.clone();
                // Field order from enum def names.
                let def_names: Vec<Option<String>> = self
                    .world
                    .enums
                    .values()
                    .find(|ed| ed.variants.iter().any(|(n, _)| *n == name))
                    .map(|ed| ed.variants[pos].1.iter().map(|(n, _)| n.clone()).collect())
                    .unwrap_or_default();
                let mut parts = vec![None; payload_tys.len()];
                for fv in &s.fields {
                    if let syn::Member::Named(id) = &fv.member {
                        let fname = id.to_string();
                        let idx = def_names
                            .iter()
                            .position(|n| n.as_deref() == Some(&fname))
                            .unwrap_or(0);
                        let v = self.lower_expr(&fv.expr, env, Some(&payload_tys[idx]))?;
                        let v = self.coerce(v, &payload_tys[idx])?;
                        parts[idx] = Some(v.expr.clone());
                    }
                }
                let parts: Vec<String> = parts
                    .into_iter()
                    .enumerate()
                    .map(|(i, p)| {
                        p.unwrap_or_else(|| int_literal(0, payload_tys[i].width().max(1)))
                    })
                    .collect();
                self.shape("enum-value");
                return Ok(Value::new(self.enum_const(&ty, pos, &parts), ty));
            }
        }
        let ty = match expected {
            Some(t @ Ty::Struct { name: en, .. }) if *en == name => t.clone(),
            _ => self
                .resolver
                .resolve_type(&syn::parse_str::<Type>(&name).unwrap(), &env.subst)?,
        };
        if let Ty::Struct { fields, .. } = &ty {
            let fields = fields.clone();
            let mut parts: Vec<(String, u32)> = Vec::new();
            for (fname, fty) in &fields {
                let fv = s.fields.iter().find(|f| match &f.member {
                    syn::Member::Named(id) => id.to_string() == *fname,
                    _ => false,
                });
                match fv {
                    Some(fv) => {
                        let v = self.lower_expr(&fv.expr, env, Some(fty))?;
                        let v = self.coerce(v, fty)?;
                        parts.push((v.expr.clone(), fty.width()));
                    }
                    None => {
                        if let Some(rest) = &s.rest {
                            let base = self.lower_expr(rest, env, Some(&ty))?;
                            let base = self.materialize(base);
                            let (off, _) = ty.field_slice(fname).unwrap();
                            parts.push((
                                slice_msb(&base.expr, base.width(), off, fty.width()),
                                fty.width(),
                            ));
                        } else {
                            return err(format!("struct literal {name} missing field {fname}"));
                        }
                    }
                }
            }
            self.shape("struct-value");
            // Zero-width fields (unit param) contribute no bits.
            return Ok(Value::new(concat_typed(&parts), ty));
        }
        err(format!("struct literal {name} with non-struct type"))
    }

    // ---- helper inlining ----

    /// Explicit turbofish specialization at a helper call site
    /// (`pure::ecc_encode::<8, 4, 12>(..)`, `uint_to_oh::<6>(..)`):
    /// generic arguments in declaration order seed the helper's
    /// substitution, overriding same-named caller consts. This is
    /// the only source for const generics that appear solely in
    /// the return type and are not unified from arguments.
    fn turbofish_seed(&self, sig: &syn::Signature, path: Option<&syn::Path>, env: &Env) -> Subst {
        let mut seed = Subst::default();
        let Some(path) = path else { return seed };
        let Some(seg) = path.segments.last() else {
            return seed;
        };
        let syn::PathArguments::AngleBracketed(ab) = &seg.arguments else {
            return seed;
        };
        let params: Vec<&syn::GenericParam> = sig
            .generics
            .params
            .iter()
            .filter(|p| !matches!(p, syn::GenericParam::Lifetime(_)))
            .collect();
        for (param, arg) in params.iter().zip(ab.args.iter()) {
            match (param, arg) {
                (syn::GenericParam::Const(c), syn::GenericArgument::Const(e)) => {
                    if let Some(v) = self.resolver.const_eval(e, &env.subst) {
                        seed.consts.insert(c.ident.to_string(), v as i64);
                    }
                }
                (syn::GenericParam::Const(c), syn::GenericArgument::Type(t)) => {
                    // Bare const ident spelled as a type argument.
                    if let Type::Path(p) = t {
                        if p.path.segments.len() == 1 {
                            let name = p.path.segments[0].ident.to_string();
                            if let Some(v) = env
                                .subst
                                .consts
                                .get(&name)
                                .or_else(|| self.cfg.const_params.get(&name))
                            {
                                seed.consts.insert(c.ident.to_string(), *v);
                            }
                        }
                    }
                }
                (syn::GenericParam::Type(t), syn::GenericArgument::Type(at)) => {
                    if let Ok(ty) = self.resolver.resolve_type(at, &env.subst) {
                        seed.types.insert(t.ident.to_string(), ty);
                    }
                }
                _ => {}
            }
        }
        seed
    }

    fn inline_fn(
        &mut self,
        f: &FnDef,
        args: &[Expr],
        env: &mut Env,
        expected: Option<&Ty>,
        path: Option<&syn::Path>,
    ) -> Result<Value, EmitError> {
        let key = format!("fn:{}", f.qual);
        if self.inline_stack.contains(&key) {
            return err(format!(
                "recursive helper {} is excluded from the synth subset",
                f.qual
            ));
        }
        // Pure-helper CSE. Key: phase/action/invocation/guard
        // depth + qual + argument shapes with local epochs +
        // subst + turbofish seed. Only simple argument shapes
        // qualify, so argument values are pinned by the key.
        // A hit reuses the first call's result var; its
        // fault-assert temps execute under the same invocation
        // and guard depth, i.e. whenever this call executes.
        let seed = self.turbofish_seed(&f.sig, path, env);
        let arg_keys: Option<Vec<String>> =
            args.iter().map(|a| self.cse_arg_key(a, env)).collect();
        // Guard depth 0 only: at depth > 0 two calls can sit
        // under different guard conditions (short-circuit
        // RHS, match arms, branches), so the first call's
        // result var may never have been assigned when the
        // second executes. At depth 0 within one invocation
        // every call executes whenever the invocation does.
        let cse_key = if env.cond_depth == 0 {
            arg_keys.as_ref().map(|aks| {
                format!(
                    "{:?}|{}|{}|{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}",
                    self.phase,
                    env.action,
                    env.inline_id,
                    f.qual,
                    aks.join(","),
                    env.subst.consts,
                    env.subst
                        .types
                        .iter()
                        .map(|(k, v)| (k.clone(), v.describe()))
                        .collect::<Vec<_>>(),
                    seed.consts,
                    seed.types
                        .iter()
                        .map(|(k, v)| (k.clone(), v.describe()))
                        .collect::<Vec<_>>(),
                    expected.map(|t| t.describe()),
                )
            })
        } else {
            None
        };
        if let Some(k) = &cse_key {
            if let Some(v) = self.cse_cache.get(k).cloned() {
                self.shape("pure-helper-inline");
                return Ok(v);
            }
        }
        // Const-arg calls whose lowering added no assert temps
        // or cost sites cache per phase across invocations.
        let const_args: Option<Vec<i128>> =
            args.iter().map(|a| self.eval_const_sound(a, env)).collect();
        let const_key = const_args.as_ref().map(|cas| {
            format!(
                "{:?}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
                self.phase,
                f.qual,
                cas,
                env.subst.consts,
                env.subst
                    .types
                    .iter()
                    .map(|(k, v)| (k.clone(), v.describe()))
                    .collect::<Vec<_>>(),
                seed.consts,
                seed.types
                    .iter()
                    .map(|(k, v)| (k.clone(), v.describe()))
                    .collect::<Vec<_>>(),
                expected.map(|t| t.describe()),
            )
        });
        if let Some(k) = &const_key {
            if let Some(v) = self.const_cse_cache.get(k).cloned() {
                self.shape("pure-helper-inline");
                return Ok(v);
            }
        }
        let asserts_before = self.assert_temps.len() + self.reset_assert_temps.len();
        let cost_before = self.cost.len();
        self.inline_stack.push(key);
        let r = self.inline_body(
            &f.sig, &f.block, None, args, env, expected, &f.qual, None, seed,
        );
        self.inline_stack.pop();
        self.shape("pure-helper-inline");
        if let Ok(v) = &r {
            if let Some(k) = cse_key {
                self.cse_cache.insert(k, v.clone());
            }
            if let Some(k) = const_key {
                // Literal results only: a result var assigned
                // under one guard may hold its default when a
                // later call under another guard reuses it.
                if const_of_expr(&v.expr).is_some()
                    && self.assert_temps.len() + self.reset_assert_temps.len() == asserts_before
                    && self.cost.len() == cost_before
                {
                    self.const_cse_cache.insert(k, v.clone());
                }
            }
        }
        r
    }

    fn cse_arg_key(&self, e: &Expr, env: &Env) -> Option<String> {
        match e {
            Expr::Path(p) if p.path.segments.len() == 1 => {
                let name = p.path.segments[0].ident.to_string();
                if env.locals.contains_key(&name) {
                    Some(format!(
                        "{name}@{}",
                        self.local_epoch.get(&name).copied().unwrap_or(0)
                    ))
                } else if let Some(v) = env.subst.consts.get(&name) {
                    Some(format!("const:{name}={v}"))
                } else {
                    None
                }
            }
            Expr::Lit(_) => Some(e.to_token_stream().to_string()),
            Expr::Paren(p) => self.cse_arg_key(&p.expr, env),
            Expr::Group(g) => self.cse_arg_key(&g.expr, env),
            Expr::Cast(c) => Some(format!(
                "({} as {})",
                self.cse_arg_key(&c.expr, env)?,
                c.ty.to_token_stream()
            )),
            Expr::Unary(u) => Some(format!(
                "({}{})",
                u.op.to_token_stream(),
                self.cse_arg_key(&u.expr, env)?
            )),
            Expr::Binary(b) => Some(format!(
                "({}{}{})",
                self.cse_arg_key(&b.left, env)?,
                b.op.to_token_stream(),
                self.cse_arg_key(&b.right, env)?
            )),
            _ => None,
        }
    }

    fn inline_method(
        &mut self,
        m: &'w MethodDef,
        receiver: Option<Value>,
        args: &[Expr],
        env: &mut Env,
        expected: Option<&Ty>,
        path: Option<&syn::Path>,
    ) -> Result<Value, EmitError> {
        let key = format!("method:{}:{}", env.body_id, m.name);
        // Component plain methods may be called from several
        // actions; recursion is the only ban.
        let stack_key = format!("plain:{}", m.name);
        if self.inline_stack.contains(&stack_key) && receiver.is_none() {
            return err(format!(
                "recursive plain method {} is excluded from the synth subset",
                m.name
            ));
        }
        let _ = key;
        self.inline_stack.push(stack_key);
        let self_type = receiver.as_ref().and_then(|v| match &v.ty {
            Ty::Struct { name, .. } | Ty::Enum { name, .. } => Some(name.clone()),
            _ => None,
        });
        let seed = self.turbofish_seed(&m.sig, path, env);
        let r = self.inline_body(
            &m.sig, &m.block, receiver, args, env, expected, &m.name, self_type, seed,
        );
        self.inline_stack.pop();
        self.shape("pure-helper-inline");
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn inline_body(
        &mut self,
        sig: &syn::Signature,
        block: &syn::Block,
        receiver: Option<Value>,
        args: &[Expr],
        env: &mut Env,
        expected: Option<&Ty>,
        body_id: &str,
        self_type: Option<String>,
        seed: Subst,
    ) -> Result<Value, EmitError> {
        // Collect typed params.
        let mut params: Vec<(String, Type, bool)> = Vec::new(); // name, ty, is_mut_ref
        let mut has_self = false;
        for input in &sig.inputs {
            match input {
                syn::FnArg::Receiver(_) => has_self = true,
                syn::FnArg::Typed(t) => {
                    let name = match &*t.pat {
                        Pat::Ident(id) => id.ident.to_string(),
                        _ => return err("helper parameter pattern is a named P1 hole"),
                    };
                    let is_mut_ref = matches!(
                        &*t.ty,
                        Type::Reference(r) if r.mutability.is_some()
                    );
                    params.push((name, (*t.ty).clone(), is_mut_ref));
                }
            }
        }
        if params.len() != args.len() {
            return err(format!(
                "helper {body_id}: {} parameters, {} arguments",
                params.len(),
                args.len()
            ));
        }
        // Evaluate arguments in caller env first (except &mut
        // aliases, which bind by reference).
        enum Bound {
            Value(String, Value, Ty, Option<i128>, Option<i128>, bool),
            Alias(String, Alias, Option<(String, Local)>),
        }
        let mut bound: Vec<Bound> = Vec::new();
        let mut subst = env.subst.clone();
        for g in sig_generic_names(sig) {
            subst.types.remove(&g);
            subst.consts.remove(&g);
        }
        // Explicit turbofish wins over same-named caller consts.
        subst.types.extend(seed.types);
        subst.consts.extend(seed.consts);
        for ((pname, pty, is_mut_ref), arg) in params.iter().zip(args.iter()) {
            if *is_mut_ref {
                let alias = self.arg_alias(arg, env)?;
                // Unify generic params from the field type.
                if let Alias::Field(field, _) = &alias {
                    if let Some(f) = self.field_clone(field) {
                        let fty = field_full_ty(&f);
                        unify_type(pty, &fty, &mut subst, self);
                    }
                }
                let caller_local = match &alias {
                    Alias::Local(name) => env
                        .locals
                        .get(name)
                        .cloned()
                        .map(|l| (name.clone(), l)),
                    _ => None,
                };
                bound.push(Bound::Alias(pname.clone(), alias, caller_local));
            } else {
                // A parameter bound to an elaboration constant
                // (`crc_reflect(word, W as u32)`) keeps that fact:
                // while-loop unroll bounds inside the helper are
                // derived from it (`while i < width`).
                let const_arg = self.eval_const(arg, env).or_else(|| {
                    if let Expr::Path(p) = arg {
                        if p.path.segments.len() == 1 {
                            return env
                                .const_locals
                                .get(&p.path.segments[0].ident.to_string())
                                .copied();
                        }
                    }
                    None
                });
                let sound_arg = self.eval_const_sound(arg, env).is_some();
                let upper_arg = self.expr_upper_bound(arg, env, 0);
                let v = self.lower_expr(arg, env, None)?;
                unify_type(pty, &v.ty, &mut subst, self);
                let resolved = self
                    .resolver
                    .resolve_type(pty, &subst)
                    .unwrap_or_else(|_| v.ty.clone());
                bound.push(Bound::Value(
                    pname.clone(),
                    v,
                    resolved,
                    const_arg,
                    upper_arg,
                    sound_arg,
                ));
            }
        }
        // Const generics appearing only in the return type
        // (`ecc_encode -> EccEncoded<CW>`, `uint_to_oh -> Bits<N>`)
        // unify from the caller's expected type when no turbofish
        // supplied them.
        if let (syn::ReturnType::Type(_, t), Some(exp)) = (&sig.output, expected) {
            unify_type(t, exp, &mut subst, self);
        }
        let ret_ty = match &sig.output {
            syn::ReturnType::Default => Ty::Unit,
            syn::ReturnType::Type(_, t) => self
                .resolver
                .resolve_type(t, &subst)
                .unwrap_or_else(|_| expected.cloned().unwrap_or(Ty::Unit)),
        };
        // Swap env.
        let saved_locals = env.locals.clone();
        let saved_aliases = env.aliases.clone();
        let saved_consts = env.const_locals.clone();
        let saved_sound = env.const_sound.clone();
        let saved_depth = env.cond_depth;
        let saved_stack = env.const_stack.clone();
        let saved_upper = env.upper_bounds.clone();
        let saved_return = env.return_var.clone();
        let saved_return_const = env.return_const;
        let saved_inline_id = env.inline_id;
        let saved_done = env.done_flag.clone();
        let saved_loops = env.loop_flags.clone();
        let saved_body = env.body_id.clone();
        let saved_subst = env.subst.clone();
        let saved_self_type = env.self_type.clone();
        env.locals.clear();
        env.aliases.clear();
        env.const_locals.clear();
        env.const_sound.clear();
        env.cond_depth = 0;
        env.const_stack.clear();
        env.upper_bounds.clear();
        env.loop_flags.clear();
        env.body_id = body_id.to_string();
        env.subst = subst;
        if self_type.is_some() {
            env.self_type = self_type;
        }
        if has_self {
            if let Some(recv) = receiver {
                let sv = self.new_var("selfv", &recv.ty);
                if recv.width() > 0 {
                    self.line(format!("{sv} = {};", recv.expr));
                }
                env.locals.insert(
                    "self".to_string(),
                    Local {
                        sv,
                        ty: recv.ty.clone(),
                    },
                );
            }
            // Component plain method: `self` stays the component.
        }
        let mut alias_locals: Vec<String> = Vec::new();
        for b in bound {
            match b {
                Bound::Value(pname, v, resolved, const_arg, upper_arg, sound_arg) => {
                    let v = self.coerce(v.clone(), &resolved).unwrap_or(v);
                    let sv = self.new_var(&pname, &resolved);
                    if resolved.width() > 0 {
                        self.line(format!("{sv} = {};", v.expr));
                    }
                    if let Some(cv) = const_arg {
                        env.const_locals.insert(
                            pname.clone(),
                            Self::norm_const(cv, &resolved),
                        );
                        if sound_arg {
                            env.const_sound.insert(pname.clone());
                        }
                    }
                    if let Some(ub) = upper_arg {
                        env.upper_bounds.insert(pname.clone(), ub);
                    }
                    env.locals.insert(pname, Local { sv, ty: resolved });
                }
                Bound::Alias(pname, alias, caller_local) => {
                    // A &mut local alias refers to the caller's
                    // local by name; carry it into the helper
                    // env (locals are otherwise cleared) so
                    // reads/writes land on the same SV var.
                    if let Some((name, local)) = caller_local {
                        alias_locals.push(name.clone());
                        env.locals.entry(name).or_insert(local);
                    }
                    env.aliases.insert(pname, alias);
                    self.shape("helper-mut-field");
                }
            }
        }
        let ret_var = self.new_var("ret", &ret_ty);
        let done = self.flag("done");
        env.return_const = None;
        env.inline_id = {
            static NEXT_HELPER_ID: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1 << 40);
            NEXT_HELPER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        };
        env.return_var = Some((ret_var.clone(), ret_ty.clone()));
        env.done_flag = Some(done.clone());
        let result = (|| -> Result<Value, EmitError> {
            self.lower_block_stmts_inner(block, env, false)?;
            if let Some(last) = block.stmts.last() {
                if let Stmt::Expr(e, None) = last {
                    if matches!(
                        e,
                        Expr::Loop(_) | Expr::While(_) | Expr::ForLoop(_)
                    ) {
                        // Unit-valued trailing loop: the result
                        // arrives via `return` inside it
                        // (magic_params search loop).
                        self.line(format!("if (!{done}) begin"));
                        self.indent += 1;
                        let _ = self.lower_expr(e, env, None)?;
                        self.indent -= 1;
                        self.line("end");
                    } else if ret_ty.width() > 0 {
                        let tc = self.eval_const_sound(e, env);
                        env.return_const = Some(match (env.return_const, tc) {
                            (None, v) => v,
                            (Some(Some(a)), Some(b)) if a == b => Some(a),
                            _ => None,
                        });
                        if self.flags_may_set.contains(&done) {
                            self.line(format!("if (!{done}) begin"));
                            self.indent += 1;
                            let v = self.lower_expr(e, env, Some(&ret_ty))?;
                            let v = self.coerce(v, &ret_ty)?;
                            self.line(format!("if (!{done}) {ret_var} = {};", v.expr));
                            self.indent -= 1;
                            self.line("end");
                        } else {
                            let v = self.lower_expr(e, env, Some(&ret_ty))?;
                            let v = self.coerce(v, &ret_ty)?;
                            self.line(format!("{ret_var} = {};", v.expr));
                        }
                    } else {
                        self.line(format!("if (!{done}) begin"));
                        self.indent += 1;
                        let _ = self.lower_expr(e, env, None)?;
                        self.indent -= 1;
                        self.line("end");
                    }
                }
            }
            match env.return_const {
                Some(Some(v)) if ret_ty.width() > 0 => Ok(Value::new(
                    int_literal(Self::norm_const(v, &ret_ty), ret_ty.width()),
                    ret_ty.clone(),
                )),
                _ => Ok(Value::new(ret_var.clone(), ret_ty.clone())),
            }
        })();
        env.locals = saved_locals;
        env.aliases = saved_aliases;
        env.const_locals = saved_consts;
        env.const_sound = saved_sound;
        env.cond_depth = saved_depth;
        env.const_stack = saved_stack;
        // A &mut local alias may have been assigned inside the
        // helper; its caller constant no longer holds.
        for name in &alias_locals {
            env.const_locals.remove(name);
            env.const_sound.remove(name);
            *self.local_epoch.entry(name.clone()).or_insert(0) += 1;
        }
        env.upper_bounds = saved_upper;
        env.return_var = saved_return;
        env.return_const = saved_return_const;
        env.inline_id = saved_inline_id;
        env.done_flag = saved_done;
        env.loop_flags = saved_loops;
        env.body_id = saved_body;
        env.subst = saved_subst;
        env.self_type = saved_self_type;
        result
    }

    fn arg_alias(&mut self, arg: &Expr, env: &mut Env) -> Result<Alias, EmitError> {
        let inner = match arg {
            Expr::Reference(r) => &*r.expr,
            other => other,
        };
        if let Some((field, idx_expr)) = receiver_field(inner, env) {
            if self.field_clone(&field).is_some() {
                let idx = match idx_expr {
                    Some(e) => {
                        let v = self.lower_expr(&e, env, Some(&Ty::Usize))?;
                        Some(self.coerce(v, &Ty::Usize)?)
                    }
                    None => None,
                };
                return Ok(Alias::Field(field, idx));
            }
        }
        if let Expr::Path(p) = inner {
            if p.path.segments.len() == 1 {
                let name = p.path.segments[0].ident.to_string();
                if env.locals.contains_key(&name) {
                    return Ok(Alias::Local(name));
                }
                if let Some(a) = env.aliases.get(&name).cloned() {
                    return Ok(a);
                }
            }
        }
        err("&mut helper argument must be a single component field or local (single-field form, §2)")
    }
}

/// Receiver classification: `self.field`, `self.field[idx]`, or a
/// helper alias parameter (optionally indexed).
pub fn receiver_field(e: &Expr, env: &Env) -> Option<(String, Option<Expr>)> {
    match e {
        Expr::Field(f) => {
            if let Expr::Path(p) = &*f.base {
                if p.path.is_ident("self") && !env.locals.contains_key("self") {
                    if let syn::Member::Named(id) = &f.member {
                        return Some((id.to_string(), None));
                    }
                }
            }
            None
        }
        Expr::Index(ix) => {
            let (field, _) = receiver_field(&ix.expr, env)?;
            Some((field, Some((*ix.index).clone())))
        }
        Expr::Path(p) => {
            if p.path.segments.len() == 1 {
                let name = p.path.segments[0].ident.to_string();
                if let Some(Alias::Field(field, _)) = env.aliases.get(&name) {
                    return Some((field.clone(), None));
                }
            }
            None
        }
        Expr::Paren(p) => receiver_field(&p.expr, env),
        Expr::Group(g) => receiver_field(&g.expr, env),
        _ => None,
    }
}

pub fn field_full_ty(f: &Field) -> Ty {
    match &f.shape {
        Shape::State { ty, .. } => ty.clone(),
        Shape::Pending { elem, len, single } => {
            if *single {
                Ty::Pending(Box::new(elem.clone()))
            } else {
                Ty::Array(Box::new(Ty::Pending(Box::new(elem.clone()))), *len)
            }
        }
        Shape::Batch {
            elem,
            cap,
            len,
            single,
        } => {
            let e = Ty::Batch(Box::new(elem.clone()), *cap);
            if *single {
                e
            } else {
                Ty::Array(Box::new(e), *len)
            }
        }
        Shape::Next {
            elem,
            len,
            single,
            ..
        } => {
            let e = Ty::Next(Box::new(elem.clone()));
            if *single {
                e
            } else {
                Ty::Array(Box::new(e), *len)
            }
        }
        Shape::Caller {
            arg,
            ret,
            len,
            single,
        } => {
            let elem = Ty::Caller(Box::new(arg.clone()), Box::new(ret.clone()));
            if *single {
                elem
            } else {
                Ty::Array(Box::new(elem), *len)
            }
        }
        Shape::Plain { ty, .. } => ty.clone(),
        Shape::Probe { ty, .. } => ty.clone(),
        Shape::Ghost { ty } => ty.clone(),
    }
}

/// Join two inferred branch types. Identical types join to
/// themselves; the unsuffixed-literal default i32 yields to any
/// other type; same-signedness integers and Bits widen to the
/// wider; tuples/arrays/options join elementwise. Anything else
/// keeps the first (source is Rust-typed, so a genuine mismatch
/// means one side was mis-inferred, and widening is the safe
/// direction for packed values).
pub fn join_ty(a: &Ty, b: &Ty) -> Ty {
    if a == b {
        return a.clone();
    }
    let lit_default = Ty::Int { w: 32, signed: true };
    if *a == lit_default {
        return b.clone();
    }
    if *b == lit_default {
        return a.clone();
    }
    match (a, b) {
        (Ty::Int { w: wa, signed: sa }, Ty::Int { w: wb, signed: sb }) if sa == sb => {
            Ty::Int { w: (*wa).max(*wb), signed: *sa }
        }
        (Ty::Bits { w: wa }, Ty::Bits { w: wb }) => Ty::Bits { w: (*wa).max(*wb) },
        (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => {
            Ty::Tuple(x.iter().zip(y.iter()).map(|(u, v)| join_ty(u, v)).collect())
        }
        (Ty::Array(x, n), Ty::Array(y, m)) if n == m => {
            Ty::Array(Box::new(join_ty(x, y)), *n)
        }
        (Ty::Option(x), Ty::Option(y)) => Ty::Option(Box::new(join_ty(x, y))),
        _ => a.clone(),
    }
}

/// Generic parameter names declared by a signature. A callee's
/// own generics must not inherit same-named caller substitutions
/// (`compress_3_2`'s `N` inside `csa_reduce<N=32, R=34>` is 34,
/// from the argument, not the caller's 32); they bind only from
/// the call turbofish and argument/return unification.
pub fn sig_generic_names(sig: &syn::Signature) -> Vec<String> {
    sig.generics
        .params
        .iter()
        .map(|g| match g {
            syn::GenericParam::Type(t) => t.ident.to_string(),
            syn::GenericParam::Const(c) => c.ident.to_string(),
            syn::GenericParam::Lifetime(l) => l.lifetime.ident.to_string(),
        })
        .collect()
}

/// Infer generic substitutions from a parameter type pattern and a
/// concrete argument type (simple structural unification).
pub fn unify_type(pat: &Type, concrete: &Ty, subst: &mut Subst, em: &Emitter) {
    // A bare const-generic ident in a generic argument: syn
    // parses `Bits<N>` / `Foo<N>` with N as a type argument, so
    // const positions must accept both spellings.
    fn const_ident_of_type(t: &Type) -> Option<String> {
        match t {
            Type::Path(p) if p.path.segments.len() == 1 => {
                let seg = &p.path.segments[0];
                if matches!(seg.arguments, syn::PathArguments::None) {
                    Some(seg.ident.to_string())
                } else {
                    None
                }
            }
            _ => None,
        }
    }
    fn bind_const(
        type_args: &[Type],
        const_args: &[Expr],
        type_idx: usize,
        const_idx: usize,
        value: i64,
        subst: &mut Subst,
    ) {
        if let Some(Expr::Path(cp)) = const_args.get(const_idx) {
            subst.consts.entry(path_last(&cp.path)).or_insert(value);
        } else if let Some(t) = type_args.get(type_idx) {
            if let Some(cn) = const_ident_of_type(t) {
                subst.consts.entry(cn).or_insert(value);
            }
        }
    }
    match pat {
        Type::Reference(r) => unify_type(&r.elem, concrete, subst, em),
        Type::Paren(p) => unify_type(&p.elem, concrete, subst, em),
        Type::Group(g) => unify_type(&g.elem, concrete, subst, em),
        Type::Path(p) => {
            let seg = p.path.segments.last().unwrap();
            let name = seg.ident.to_string();
            let known = matches!(
                name.as_str(),
                "bool"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "u128"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "i128"
                    | "usize"
                    | "isize"
                    | "f32"
                    | "f64"
                    | "Bits"
                    | "Pending"
                    | "PendingBatch"
                    | "BatchDrain"
                    | "Next"
                    | "Poison"
                    | "Option"
                    | "Caller"
                    | "Vec"
            ) || em.world.structs.contains_key(&name)
                || em.world.enums.contains_key(&name)
                || em.world.aliases.contains_key(&name);
            if !known {
                subst.types.entry(name).or_insert_with(|| concrete.clone());
                return;
            }
            // Structural: Pending<T> vs Pending, Batch<T,N>, etc.
            let mut type_args: Vec<Type> = Vec::new();
            let mut const_args: Vec<Expr> = Vec::new();
            if let syn::PathArguments::AngleBracketed(ab) = &seg.arguments {
                for a in &ab.args {
                    match a {
                        syn::GenericArgument::Type(t) => type_args.push(t.clone()),
                        syn::GenericArgument::Const(e) => const_args.push(e.clone()),
                        _ => {}
                    }
                }
            }
            match (name.as_str(), concrete) {
                ("Pending", Ty::Pending(e))
                | ("Next", Ty::Next(e))
                | ("Poison", Ty::Poison(e))
                | ("Option", Ty::Option(e)) => {
                    if let Some(t) = type_args.first() {
                        unify_type(t, e, subst, em);
                    }
                }
                ("PendingBatch", Ty::Batch(e, cap))
                | ("BatchDrain", Ty::Drain(e, cap)) => {
                    if let Some(t) = type_args.first() {
                        unify_type(t, e, subst, em);
                    }
                    bind_const(&type_args, &const_args, 1, 0, *cap as i64, subst);
                }
                ("Bits", Ty::Bits { w }) => {
                    bind_const(&type_args, &const_args, 0, 0, *w as i64, subst);
                }
                _ => {
                    // Payload struct/enum: unify definition field
                    // types against the concrete fields, which is
                    // where const generics live (`CounterState<W>`
                    // vs a concrete `q: Bits<4>`, `EccEncoded<CW>`
                    // vs `code_word: Bits<12>`).
                    if let Ty::Struct {
                        name: cname,
                        fields,
                    } = concrete
                    {
                        if *cname == name {
                            if let Some(sd) = em.world.structs.get(&name).cloned() {
                                for fd in &sd.fields {
                                    if let Some((_, fty)) =
                                        fields.iter().find(|(n, _)| *n == fd.name)
                                    {
                                        unify_type(&fd.ty, fty, subst, em);
                                    }
                                }
                            }
                        }
                    }
                    if let Ty::Enum {
                        name: cname,
                        variants,
                    } = concrete
                    {
                        if *cname == name {
                            if let Some(ed) = em.world.enums.get(&name).cloned() {
                                for ((_, payload), (_, cpayload)) in
                                    ed.variants.iter().zip(variants.iter())
                                {
                                    for ((_, pt), ct) in payload.iter().zip(cpayload.iter()) {
                                        unify_type(pt, ct, subst, em);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Type::Array(a) => {
            if let Ty::Array(e, len) = concrete {
                unify_type(&a.elem, e, subst, em);
                if let Expr::Path(cp) = &a.len {
                    subst
                        .consts
                        .entry(path_last(&cp.path))
                        .or_insert(*len as i64);
                }
            }
        }
        Type::Tuple(t) => {
            if let Ty::Tuple(es) = concrete {
                for (pt, ct) in t.elems.iter().zip(es.iter()) {
                    unify_type(pt, ct, subst, em);
                }
            }
        }
        _ => {}
    }
}

// ============================ assignment places ============================

impl<'w> Emitter<'w> {
    pub fn lower_assign(
        &mut self,
        left: &Expr,
        right: &Expr,
        compound: Option<BinOp>,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        if compound.is_none() {
            if let Some((field_name, idx_expr)) = receiver_field(left, env) {
                if let Some(field) = self.field_clone(&field_name) {
                    match field.class {
                        FieldClass::Pending if !field.is_batch() => {
                            // Assignment sugar (`slot = v`) is
                            // spec notation, not the Rust
                            // encoding: CL elaboration rejects
                            // direct assignment to a #[pending]
                            // field, so the emitter rejects it by
                            // the same name rather than lowering a
                            // shape no CL-valid model can contain.
                            let _ = idx_expr;
                            return err(format!(
                                "direct assignment to #[pending] field `{}`; use set()",
                                field.name
                            ));
                        }
                        FieldClass::Next => {
                            return err(format!(
                                "direct assignment to #[next] field `{}`; use set()",
                                field.name
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        // Tuple destructuring assignment:
        // `(levels, occupied) = insert_level(..)`.
        if compound.is_none() {
            if let Expr::Tuple(t) = left {
                let elem_tys: Vec<Option<Ty>> =
                    t.elems.iter().map(|e| self.place_ty(e, env)).collect();
                let expected = if elem_tys.iter().all(|t| t.is_some()) {
                    Some(Ty::Tuple(
                        elem_tys.iter().map(|t| t.clone().unwrap()).collect(),
                    ))
                } else {
                    None
                };
                let v = self.lower_expr(right, env, expected.as_ref())?;
                let v = match &expected {
                    Some(et) => self.coerce(v, et)?,
                    None => v,
                };
                let v = self.materialize(v);
                for (idx, elem_place) in t.elems.iter().enumerate() {
                    let (off, ety) = v.ty.tuple_slice(idx).ok_or_else(|| {
                        EmitError("tuple assignment arity mismatch".into())
                    })?;
                    let ev = if ety.width() == 0 {
                        Value::new("1'b0", ety)
                    } else {
                        Value::new(
                            slice_msb(&v.expr, v.width(), off, ety.width()),
                            ety,
                        )
                    };
                    self.assign_place(elem_place, ev, env)?;
                }
                self.shape("tuple-assign");
                return Ok(());
            }
        }
        // Upper-bound propagation through assignment
        // (`count = out`, `out += 2`): keeps while bounds
        // derivable across loop-carried counters.
        let assign_upper: Option<(String, i128)> = match left {
            Expr::Path(p) if p.path.segments.len() == 1 => {
                let name = p.path.segments[0].ident.to_string();
                let ub = match compound {
                    None => self.expr_upper_bound(right, env, 0),
                    Some(op) => {
                        let old = env.upper_bounds.get(&name).copied();
                        let c = self.eval_const(right, env);
                        match (op, old, c) {
                            (BinOp::AddAssign(_), Some(o), Some(c)) => {
                                o.checked_add(c)
                            }
                            (BinOp::SubAssign(_), Some(o), Some(c))
                                if c >= 0 =>
                            {
                                Some(o)
                            }
                            (BinOp::MulAssign(_), Some(o), Some(c))
                                if o >= 0 && c >= 0 =>
                            {
                                o.checked_mul(c)
                            }
                            (BinOp::ShlAssign(_), Some(o), Some(c))
                                if o >= 0 && (0..127).contains(&c) =>
                            {
                                o.checked_shl(c as u32)
                            }
                            (BinOp::ShrAssign(_), Some(o), _) => Some(o),
                            (BinOp::DivAssign(_), Some(o), _) => Some(o),
                            (BinOp::RemAssign(_), _, Some(c)) => Some(c - 1),
                            (BinOp::BitAndAssign(_), _, Some(c)) => Some(c),
                            _ => None,
                        }
                    }
                };
                ub.map(|ub| (name, ub))
            }
            _ => None,
        };
        // Sound-constant assignment tracking: a plain local
        // assigned a sound-constant value (or compound-updated
        // from a sound constant by a sound constant) stays
        // foldable. Under a data guard the binding is
        // branch-local: pop_const_scope invalidates it if the
        // guard may not have executed.
        let assign_const: Option<(String, i128)> = match left {
            Expr::Path(p) if p.path.segments.len() == 1 => {
                let name = p.path.segments[0].ident.to_string();
                if env.locals.contains_key(&name) {
                    let v = match compound {
                        None => self.eval_const_sound(right, env),
                        Some(op) => {
                            let old = if env.const_sound.contains(&name) {
                                env.const_locals.get(&name).copied()
                            } else {
                                None
                            };
                            match (old, self.eval_const_sound(right, env)) {
                                (Some(o), Some(r)) => match op {
                                    BinOp::Add(_) => o.checked_add(r),
                                    BinOp::Sub(_) => o.checked_sub(r),
                                    BinOp::Mul(_) => o.checked_mul(r),
                                    BinOp::Div(_) => o.checked_div(r),
                                    BinOp::Rem(_) => o.checked_rem(r),
                                    BinOp::BitAnd(_) => Some(o & r),
                                    BinOp::BitOr(_) => Some(o | r),
                                    BinOp::BitXor(_) => Some(o ^ r),
                                    BinOp::Shl(_) => u32::try_from(r)
                                        .ok()
                                        .and_then(|r| o.checked_shl(r)),
                                    BinOp::Shr(_) => u32::try_from(r)
                                        .ok()
                                        .and_then(|r| o.checked_shr(r)),
                                    _ => None,
                                },
                                _ => None,
                            }
                        }
                    };
                    v.map(|v| (name, v))
                } else {
                    None
                }
            }
            _ => None,
        };
        let value = if let Some(op) = compound {
            let cur = self.lower_expr(left, env, None)?;
            let rhs = self.lower_expr(right, env, Some(&cur.ty))?;
            if matches!(op, BinOp::Div(_) | BinOp::Rem(_)) && !cur.ty.is_float() {
                self.record_divmod_source(
                    env,
                    matches!(op, BinOp::Div(_)),
                    cur.width(),
                    const_of_expr(&rhs.expr).is_some(),
                    format!(
                        "{} {}= {}",
                        left.to_token_stream(),
                        if matches!(op, BinOp::Div(_)) { "/" } else { "%" },
                        right.to_token_stream()
                    ),
                );
            }
            self.binary_values(cur, rhs, op, env)?
        } else {
            let expected = self.place_ty(left, env);
            let v = self.lower_expr(right, env, expected.as_ref())?;
            match expected {
                Some(et) => self.coerce_place(v, &et)?,
                None => v,
            }
        };
        self.assign_place(left, value, env)?;
        if let Some((name, cv)) = assign_const {
            if let Some(ty) = env.locals.get(&name).map(|l| l.ty.clone()) {
                env.const_locals
                    .insert(name.clone(), Self::norm_const(cv, &ty));
                env.const_sound.insert(name);
            }
        }
        if let Some((name, ub)) = assign_upper {
            env.upper_bounds.insert(name, ub);
        }
        Ok(())
    }

    fn binary_values(
        &mut self,
        lhs: Value,
        rhs: Value,
        op: BinOp,
        env: &mut Env,
    ) -> Result<Value, EmitError> {
        if lhs.ty.is_float() || rhs.ty.is_float() {
            let rhs = self.coerce(rhs, &lhs.ty.clone())?;
            return self.float_binary_values(lhs, rhs, op);
        }
        let ty = lhs.ty.clone();
        // A shift amount keeps its own type: coercing it to the
        // shifted type would truncate a faulting amount into
        // range before the shift assertion sees it.
        let rhs = if matches!(op, BinOp::Shl(_) | BinOp::Shr(_)) {
            rhs
        } else {
            self.coerce(rhs, &ty)?
        };
        let w = ty.width().max(1);
        let op_str = match op {
            BinOp::Add(_) => "+",
            BinOp::Sub(_) => "-",
            BinOp::Mul(_) => "*",
            BinOp::Div(_) => "/",
            BinOp::Rem(_) => "%",
            BinOp::BitAnd(_) => "&",
            BinOp::BitOr(_) => "|",
            BinOp::BitXor(_) => "^",
            BinOp::Shl(_) => "<<",
            BinOp::Shr(_) => ">>",
            _ => return err("unsupported compound assignment operator"),
        };
        if matches!(op, BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_))
            && matches!(ty, Ty::Int { .. } | Ty::Usize | Ty::Isize)
        {
            self.overflow_assert(env, &lhs, &rhs, op);
        }
        if matches!(op, BinOp::Div(_) | BinOp::Rem(_)) {
            self.divmod_asserts(env, &lhs, &rhs);
        }
        if matches!(op, BinOp::Shl(_) | BinOp::Shr(_))
            && matches!(ty, Ty::Int { .. } | Ty::Usize | Ty::Isize)
        {
            self.shift_assert(env, &rhs, w);
        }
        let expr = if ty.is_signed() && matches!(op, BinOp::Div(_) | BinOp::Rem(_)) {
            format!("($signed({}) {op_str} $signed({}))", lhs.expr, rhs.expr)
        } else if ty.is_signed() && matches!(op, BinOp::Shr(_)) {
            format!("($signed({}) >>> ({}))", lhs.expr, rhs.expr)
        } else {
            format!("(({}) {op_str} ({}))", lhs.expr, rhs.expr)
        };
        let t = self.temp(&ty, Some(&expr));
        Ok(t)
    }

    pub fn place_ty(&mut self, left: &Expr, env: &Env) -> Option<Ty> {
        match left {
            Expr::Tuple(t) => {
                let mut tys = Vec::new();
                for e in &t.elems {
                    tys.push(self.place_ty(e, env)?);
                }
                Some(Ty::Tuple(tys))
            }
            Expr::Path(p) if p.path.segments.len() == 1 => {
                let name = p.path.segments[0].ident.to_string();
                if let Some(l) = env.locals.get(&name) {
                    return Some(l.ty.clone());
                }
                if let Some(Alias::Local(local_name)) = env.aliases.get(&name) {
                    if let Some(l) = env.locals.get(local_name) {
                        return Some(l.ty.clone());
                    }
                }
                if let Some(Alias::Field(f, _)) = env.aliases.get(&name) {
                    if let Some(field) = self.field_clone(f) {
                        return Some(match field.class {
                            FieldClass::State | FieldClass::Plain => self.state_ty(&field),
                            _ => field_full_ty(&field),
                        });
                    }
                }
                None
            }
            Expr::Field(f) => {
                if let Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") && !env.locals.contains_key("self") {
                        if let syn::Member::Named(id) = &f.member {
                            if let Some(field) = self.field_clone(&id.to_string()) {
                                return Some(match field.class {
                                    FieldClass::State | FieldClass::Plain => self.state_ty(&field),
                                    FieldClass::Pending => match &field.shape {
                                        Shape::Pending { elem, .. } => elem.clone(),
                                        Shape::Batch { .. } => field_full_ty(&field),
                                        _ => Ty::Unit,
                                    },
                                    FieldClass::Next => match &field.shape {
                                        Shape::Next { elem, single, .. } => {
                                            if *single {
                                                elem.clone()
                                            } else {
                                                field_full_ty(&field)
                                            }
                                        }
                                        _ => Ty::Unit,
                                    },
                                    FieldClass::Caller | FieldClass::Probe | FieldClass::Ghost => Ty::Unit,
                                });
                            }
                        }
                    }
                }
                let base_ty = self.place_ty(&f.base, env)?;
                match &f.member {
                    syn::Member::Named(id) => base_ty.field_slice(&id.to_string()).map(|(_, t)| t),
                    syn::Member::Unnamed(i) => {
                        base_ty.tuple_slice(i.index as usize).map(|(_, t)| t)
                    }
                }
            }
            Expr::Index(ix) => {
                let base_ty = self.place_ty(&ix.expr, env)?;
                match base_ty {
                    Ty::Array(e, _) => Some(*e),
                    Ty::Batch(e, _) => Some(*e),
                    Ty::Slice(e, _) | Ty::Drain(e, _) | Ty::Iter(e, _) => Some(*e),
                    Ty::Pending(e) => Some(*e),
                    Ty::Next(e) => Some(*e),
                    _ => None,
                }
            }
            Expr::Paren(p) => self.place_ty(&p.expr, env),
            Expr::Group(g) => self.place_ty(&g.expr, env),
            Expr::Unary(u) if matches!(u.op, UnOp::Deref(_)) => self.place_ty(&u.expr, env),
            Expr::MethodCall(mc) if mc.method == "peek_mut" => {
                if let Some((field_name, _)) = receiver_field(&mc.receiver, env) {
                    if let Some(field) = self.field_clone(&field_name) {
                        if let Shape::Pending { elem, .. } = &field.shape {
                            return Some(elem.clone());
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Coerce a value into a place type, wrapping a payload
    /// value into a Poison place as {init=1, payload} (the
    /// assignment sugar `place = v` / `a[i] = v`).
    fn coerce_place(&mut self, value: Value, target: &Ty) -> Result<Value, EmitError> {
        if let Ty::Poison(inner) = target {
            if value.ty != *target {
                let v = self.coerce(value, inner)?;
                let packed = if inner.width() == 0 {
                    "1'b1".to_string()
                } else {
                    format!("{{1'b1, {}}}", v.expr)
                };
                return Ok(self.temp(target, Some(&packed)));
            }
        }
        self.coerce(value, target)
    }

    pub fn assign_place(
        &mut self,
        left: &Expr,
        value: Value,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        match left {
            Expr::Path(p) if p.path.segments.len() == 1 => {
                let name = p.path.segments[0].ident.to_string();
                if let Some(local) = env.locals.get(&name).cloned() {
                    let v = self.coerce_place(value, &local.ty)?;
                    if local.ty.width() > 0 {
                        self.line(format!("{} = {};", local.sv, v.expr));
                    }
                    env.const_locals.remove(&name);
                    env.const_sound.remove(&name);
                    env.upper_bounds.remove(&name);
                    *self.local_epoch.entry(name).or_insert(0) += 1;
                    return Ok(());
                }
                if let Some(alias) = env.aliases.get(&name).cloned() {
                    return self.assign_alias(&alias, value, env);
                }
                err(format!("assignment to unknown local {name}"))
            }
            Expr::Field(f) => {
                if let Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") && !env.locals.contains_key("self") {
                        if let syn::Member::Named(id) = &f.member {
                            let field = self
                                .field_clone(&id.to_string())
                                .ok_or_else(|| EmitError(format!("no field {}", id)))?;
                            return self.assign_state_field(&field, value, env);
                        }
                    }
                }
                let base_ty = self
                    .place_ty(&f.base, env)
                    .ok_or_else(|| EmitError("struct field assignment base type unknown".into()))?;
                let (off, fty) = match &f.member {
                    syn::Member::Named(id) => base_ty
                        .field_slice(&id.to_string())
                        .ok_or_else(|| EmitError("no such struct field".into()))?,
                    syn::Member::Unnamed(i) => base_ty
                        .tuple_slice(i.index as usize)
                        .ok_or_else(|| EmitError("no such tuple element".into()))?,
                };
                let cur = self.lower_expr(&f.base, env, None)?;
                let cur = self.materialize(cur);
                let v = self.coerce_place(value, &fty)?;
                if fty.width() > 0 {
                    let sel = slice_msb(&cur.expr, cur.width(), off, fty.width());
                    self.line(format!("{sel} = {};", v.expr));
                }
                self.assign_place(&f.base, cur, env)
            }
            Expr::Index(ix) => {
                // Single index into a state field only; nested
                // `self.lane_valid[a][lane] = v` goes through
                // the generic path (read inner row, assign
                // element, write row back).
                if matches!(&*ix.expr, Expr::Field(_)) {
                    if let Some((field_name, _)) = receiver_field(&ix.expr, env) {
                    if let Some(field) = self.field_clone(&field_name) {
                        if field.class == FieldClass::State {
                            let idx = self.lower_expr(&ix.index, env, Some(&Ty::Usize))?;
                            let idx = self.coerce(idx, &Ty::Usize)?;
                            return self.assign_state_elem(&field, idx, value, env);
                        }
                    }
                    }
                }
                let base_ty = self.place_ty(&ix.expr, env).ok_or_else(|| {
                    EmitError("array element assignment base type unknown".into())
                })?;
                let (elem, len) = match &base_ty {
                    Ty::Array(e, n) => ((**e).clone(), *n),
                    _ => return err("index assignment into non-array place"),
                };
                let idx = self.lower_expr(&ix.index, env, Some(&Ty::Usize))?;
                let idx = self.coerce(idx, &Ty::Usize)?;
                self.bounds_assert(env, &idx, len, "array assignment");
                let cur = self.lower_expr(&ix.expr, env, None)?;
                let cur = self.materialize(cur);
                let v = self.coerce_place(value, &elem)?;
                self.elem_assign(&cur.expr.clone(), &idx, &elem, len, &v.expr.clone());
                self.assign_place(&ix.expr, cur, env)
            }
            Expr::Paren(p) => self.assign_place(&p.expr, value, env),
            Expr::Group(g) => self.assign_place(&g.expr, value, env),
            Expr::Unary(u) if matches!(u.op, UnOp::Deref(_)) => {
                if let Expr::Path(p) = &*u.expr {
                    if p.path.segments.len() == 1 {
                        let name = p.path.segments[0].ident.to_string();
                        if let Some(alias) = env.aliases.get(&name).cloned() {
                            return self.assign_alias(&alias, value, env);
                        }
                    }
                }
                self.assign_place(&u.expr, value, env)
            }
            Expr::MethodCall(mc) if mc.method == "peek_mut" => {
                if let Some((field_name, idx_expr)) = receiver_field(&mc.receiver, env) {
                    if let Some(field) = self.field_clone(&field_name) {
                        let idx = match idx_expr {
                            Some(e) => {
                                let v = self.lower_expr(&e, env, Some(&Ty::Usize))?;
                                Some(self.coerce(v, &Ty::Usize)?)
                            }
                            None => None,
                        };
                        return self.slot_payload_write(&field, idx, value, env);
                    }
                }
                err("peek_mut() assignment receiver is not a pending slot")
            }
            _ => err(format!(
                "assignment place `{}` is a named P1 hole",
                left.to_token_stream()
            )),
        }
    }

    fn slot_payload_write(
        &mut self,
        f: &Field,
        idx: Option<Value>,
        value: Value,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        let (elem, len) = match &f.shape {
            Shape::Pending { elem, len, .. } => (elem.clone(), *len),
            _ => return err("peek_mut on non-slot field"),
        };
        let (valid_var, consumed_var, payload_var) = self.slot_vars(f);
        let idx = self.idx_value(idx, len, env, &format!("slot {}", f.name));
        let valid_bit = self.elem_select(&valid_var, &idx, &Ty::Bool, len);
        let consumed_bit = self.elem_select(&consumed_var, &idx, &Ty::Bool, len);
        self.assert_cond_class(
            env, "slot_peek_mut",
            &format!("({valid_bit} && !{consumed_bit})"),
            &format!("peek_mut() on invalid/consumed slot {}", f.name),
        );
        let v = self.coerce(value, &elem)?;
        if self.phase != Phase::Once {
            self.commit_payload_writes.insert(f.name.clone());
        }
        if let Some(pv) = payload_var {
            self.elem_assign(&pv, &idx, &elem, len, &v.expr.clone());
        }
        self.shape("slot-payload-write");
        Ok(())
    }

    fn assign_alias(
        &mut self,
        alias: &Alias,
        value: Value,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        match alias {
            Alias::Local(name) => {
                let local = env
                    .locals
                    .get(name)
                    .cloned()
                    .ok_or_else(|| EmitError(format!("alias local {name} gone")))?;
                let v = self.coerce_place(value, &local.ty)?;
                if local.ty.width() > 0 {
                    self.line(format!("{} = {};", local.sv, v.expr));
                }
                env.const_locals.remove(name);
                env.const_sound.remove(name);
                Ok(())
            }
            Alias::Field(field, idx) => {
                let f = self
                    .field_clone(field)
                    .ok_or_else(|| EmitError(format!("alias field {field} gone")))?;
                match f.class {
                    FieldClass::State => self.assign_state_field(&f, value, env),
                    FieldClass::Pending if !f.is_batch() => {
                        let (elem, len) = match &f.shape {
                            Shape::Pending { elem, len, .. } => (elem.clone(), *len),
                            _ => unreachable!(),
                        };
                        let (valid_var, consumed_var, payload_var) = self.slot_vars(&f);
                        let idx_v =
                            self.idx_value(idx.clone(), len, env, &format!("slot {}", f.name));
                        let valid_bit = self.elem_select(&valid_var, &idx_v, &Ty::Bool, len);
                        let consumed_bit = self.elem_select(&consumed_var, &idx_v, &Ty::Bool, len);
                        self.assert_cond_class(
                            env, "slot_set",
                            &format!("(!{valid_bit} || {consumed_bit})"),
                            &format!("set() on valid unconsumed slot {}", f.name),
                        );
                        if self.phase != Phase::Once {
                            self.commit_payload_writes.insert(f.name.clone());
                        }
                        if let Some(pv) = payload_var {
                            self.elem_assign(&pv, &idx_v, &elem, len, &value.expr.clone());
                        }
                        self.elem_assign(&valid_var, &idx_v, &Ty::Bool, len, "1'b1");
                        self.elem_assign(&consumed_var, &idx_v, &Ty::Bool, len, "1'b0");
                        Ok(())
                    }
                    FieldClass::Next => {
                        if self.phase != Phase::Once {
                            return err(format!(
                                "Next field {} written in #[commit] (phase rule: next written in ONCE only)",
                                f.name
                            ));
                        }
                        let elem = match &f.shape {
                            Shape::Next { elem, .. } => elem.clone(),
                            _ => unreachable!(),
                        };
                        let (valid_var, value_var) = self.next_vars(&f);
                        let idx_v =
                            self.idx_value(idx.clone(), f.elem_len(), env, &f.name);
                        if let Some(vv) = value_var {
                            self.elem_assign(
                                &vv,
                                &idx_v,
                                &elem,
                                f.elem_len(),
                                &value.expr.clone(),
                            );
                        }
                        self.elem_assign(
                            &valid_var,
                            &idx_v,
                            &Ty::Bool,
                            f.elem_len(),
                            "1'b1",
                        );
                        Ok(())
                    }
                    _ => err(format!(
                        "whole-value write through &mut {} of this class is a named P1 hole",
                        f.name
                    )),
                }
            }
        }
    }

    fn assign_state_field(
        &mut self,
        f: &Field,
        value: Value,
        _env: &mut Env,
    ) -> Result<(), EmitError> {
        match f.class {
            FieldClass::State => {
                if self.phase == Phase::Once {
                    return err(format!(
                        "state field {} written outside #[commit] (phase rule: state written in COMMIT, next fields in ONCE)",
                        f.name
                    ));
                }
                let ty = self.state_ty(f);
                self.commit_state_writes.insert(f.name.clone());
                let var = self.state_var(f);
                match &ty {
                    // Poison value unpacks to payload register
                    // + init bit; a payload value is the sugar
                    // form with init set.
                    Ty::Poison(inner) => {
                        let inner = (**inner).clone();
                        let init = self.poison_init_var(f);
                        if value.ty == ty {
                            let value = self.materialize(value);
                            let init_bit = slice_msb(&value.expr, value.width(), 0, 1);
                            self.line(format!("{init} = {init_bit};"));
                            if inner.width() > 0 {
                                let payload =
                                    slice_msb(&value.expr, value.width(), 1, inner.width());
                                self.line(format!("{var} = {payload};"));
                            }
                        } else {
                            let v = self.coerce(value, &inner)?;
                            if inner.width() > 0 {
                                self.line(format!("{var} = {};", v.expr));
                            }
                            self.line(format!("{init} = 1'b1;"));
                        }
                        self.shape("poison-set");
                    }
                    Ty::Array(elem, n) if matches!(**elem, Ty::Poison(_)) => {
                        let inner = match &**elem {
                            Ty::Poison(e) => (**e).clone(),
                            _ => unreachable!(),
                        };
                        let (elem, n) = ((**elem).clone(), *n);
                        let init = self.poison_init_var(f);
                        if value.ty == ty {
                            let value = self.materialize(value);
                            for i in 0..n {
                                let idx =
                                    Value::new(int_literal(i as i128, 32), Ty::Usize);
                                let sel = self.elem_select(&value.expr, &idx, &elem, n);
                                let sel_v =
                                    self.materialize(Value::new(sel, elem.clone()));
                                let init_bit =
                                    slice_msb(&sel_v.expr, sel_v.width(), 0, 1);
                                self.elem_assign(&init, &idx, &Ty::Bool, n, &init_bit);
                                if inner.width() > 0 {
                                    let payload = slice_msb(
                                        &sel_v.expr,
                                        sel_v.width(),
                                        1,
                                        inner.width(),
                                    );
                                    self.elem_assign(&var, &idx, &inner, n, &payload);
                                }
                            }
                        } else {
                            // Payload-array sugar: every element
                            // initialized.
                            let payload_ty = Ty::Array(Box::new(inner.clone()), n);
                            let v = self.coerce(value, &payload_ty)?;
                            if payload_ty.width() > 0 {
                                self.line(format!("{var} = {};", v.expr));
                            }
                            if n > 0 {
                                let ones = self.ones_lit(n as u32);
                                self.line(format!("{init} = {ones};"));
                            }
                        }
                        self.shape("poison-set");
                    }
                    _ => {
                        let v = self.coerce(value, &ty)?;
                        if ty.width() > 0 {
                            self.line(format!("{var} = {};", v.expr));
                        }
                        self.shape("state-write");
                    }
                }
                Ok(())
            }
            FieldClass::Plain => err(format!(
                "config field {} is construct-time only and cannot be assigned in an action",
                f.name
            )),
            FieldClass::Ghost => err(format!(
                "ghost field {} assigned in checked code (Tier 2 ghost state): ghost fields are written only through ghost!(..), which strips from SV emission",
                f.name
            )),
            _ => err(format!(
                "assignment to {} field {} is not lowerable here",
                f.class_name(),
                f.name
            )),
        }
    }

    fn assign_state_elem(
        &mut self,
        f: &Field,
        idx: Value,
        value: Value,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        if self.phase == Phase::Once {
            return err(format!(
                "state field {} element written outside #[commit] (phase rule)",
                f.name
            ));
        }
        let ty = self.state_ty(f);
        let (elem, len) = match &ty {
            Ty::Array(e, n) => ((**e).clone(), *n),
            _ => return err(format!("state field {} is not an array", f.name)),
        };
        self.bounds_assert(env, &idx, len, &format!("state {}", f.name));
        self.commit_state_writes.insert(f.name.clone());
        let var = self.state_var(f);
        match &elem {
            Ty::Poison(inner) => {
                let inner = (**inner).clone();
                let init = self.poison_init_var(f);
                if value.ty == elem {
                    let value = self.materialize(value);
                    let init_bit = slice_msb(&value.expr, value.width(), 0, 1);
                    self.elem_assign(&init, &idx, &Ty::Bool, len, &init_bit);
                    if inner.width() > 0 {
                        let payload =
                            slice_msb(&value.expr, value.width(), 1, inner.width());
                        self.elem_assign(&var, &idx, &inner, len, &payload);
                    }
                } else {
                    let v = self.coerce(value, &inner)?;
                    self.elem_assign(&var, &idx, &inner, len, &v.expr.clone());
                    self.elem_assign(&init, &idx, &Ty::Bool, len, "1'b1");
                }
                self.shape("poison-set");
            }
            _ => {
                let v = self.coerce(value, &elem)?;
                self.elem_assign(&var, &idx, &elem, len, &v.expr.clone());
                self.shape("state-write");
            }
        }
        Ok(())
    }
}

impl Field {
    pub fn class_name(&self) -> &'static str {
        match self.class {
            FieldClass::State => "#[state]",
            FieldClass::Pending => "#[pending]",
            FieldClass::Next => "#[next]",
            FieldClass::Caller => "#[caller]",
            FieldClass::Plain => "plain",
            FieldClass::Probe => "#[probe]",
            FieldClass::Ghost => "#[ghost]",
        }
    }
}

// ============================ statement lowering ============================

fn stmt_may_return(stmt: &Stmt) -> bool {
    fn expr_may(e: &Expr) -> bool {
        match e {
            Expr::Return(_) => true,
            Expr::If(i) => {
                expr_may(&i.cond)
                    || i.then_branch.stmts.iter().any(stmt_may_return)
                    || i.else_branch
                        .as_ref()
                        .map(|(_, e)| expr_may(e))
                        .unwrap_or(false)
            }
            Expr::Match(m) => expr_may(&m.expr) || m.arms.iter().any(|a| expr_may(&a.body)),
            Expr::Block(b) => b.block.stmts.iter().any(stmt_may_return),
            Expr::Binary(b) => expr_may(&b.left) || expr_may(&b.right),
            Expr::MethodCall(mc) => expr_may(&mc.receiver) || mc.args.iter().any(expr_may),
            Expr::Call(c) => c.args.iter().any(expr_may),
            _ => false,
        }
    }
    match stmt {
        Stmt::Expr(e, _) => expr_may(e),
        Stmt::Local(l) => l.init.as_ref().map(|i| expr_may(&i.expr)).unwrap_or(false),
        _ => false,
    }
}

fn stmt_may_break_continue(stmt: &Stmt) -> (bool, bool) {
    fn expr_may(e: &Expr) -> (bool, bool) {
        match e {
            Expr::Break(_) => (true, false),
            Expr::Continue(_) => (false, true),
            Expr::If(i) => {
                let mut r = expr_may(&i.cond);
                for s in &i.then_branch.stmts {
                    let x = stmt_may_break_continue(s);
                    r.0 |= x.0;
                    r.1 |= x.1;
                }
                if let Some((_, els)) = &i.else_branch {
                    let x = expr_may(els);
                    r.0 |= x.0;
                    r.1 |= x.1;
                }
                r
            }
            Expr::Match(m) => {
                let mut r = expr_may(&m.expr);
                for a in &m.arms {
                    let x = expr_may(&a.body);
                    r.0 |= x.0;
                    r.1 |= x.1;
                }
                r
            }
            Expr::Block(b) => {
                let mut r = (false, false);
                for s in &b.block.stmts {
                    let x = stmt_may_break_continue(s);
                    r.0 |= x.0;
                    r.1 |= x.1;
                }
                r
            }
            Expr::While(_) | Expr::ForLoop(_) | Expr::Loop(_) => (false, false),
            Expr::Binary(b) => {
                let l = expr_may(&b.left);
                let r = expr_may(&b.right);
                (l.0 || r.0, l.1 || r.1)
            }
            _ => (false, false),
        }
    }
    match stmt {
        Stmt::Expr(e, _) => expr_may(e),
        Stmt::Local(l) => l
            .init
            .as_ref()
            .map(|i| expr_may(&i.expr))
            .unwrap_or((false, false)),
        _ => (false, false),
    }
}

impl<'w> Emitter<'w> {
    pub fn lower_block_stmts(
        &mut self,
        block: &syn::Block,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        self.lower_block_stmts_inner(block, env, true)
    }

    /// include_trailing: evaluate a trailing value expression for
    /// side effects (statement context). Value contexts pass false
    /// and lower the trailing expression themselves.
    pub fn lower_block_stmts_inner(
        &mut self,
        block: &syn::Block,
        env: &mut Env,
        include_trailing: bool,
    ) -> Result<(), EmitError> {
        let n = block.stmts.len();
        let mut guards: Vec<String> = Vec::new();
        let saved_upper = env.upper_bounds.clone();
        for (i, stmt) in block.stmts.iter().enumerate() {
            let is_last_value = i + 1 == n && matches!(stmt, Stmt::Expr(_, None));
            if is_last_value {
                if include_trailing {
                    if let Stmt::Expr(e, None) = stmt {
                        if guards.is_empty() {
                            let _ = self.lower_expr(e, env, None)?;
                        } else {
                            self.line(format!("if ({}) begin", guards.join(" && ")));
                            self.indent += 1;
                            env.push_const_scope();
                            let _ = self.lower_expr(e, env, None)?;
                            env.pop_const_scope();
                            self.indent -= 1;
                            self.line("end");
                        }
                    }
                }
            } else {
                self.lower_stmt_guarded(stmt, env, &mut guards)?;
                self.record_guard(stmt, env);
            }
        }
        // Merge upper bounds: a bound cleared by assignment
        // inside the block must not be resurrected, a bound
        // updated by sound propagation (`count = out`) persists
        // as max(old, new) (the branch not taken keeps the old
        // value), and bounds for block-local vars drop.
        env.upper_bounds.retain(|k, v| match saved_upper.get(k) {
            Some(old) => {
                *v = (*v).max(*old);
                true
            }
            None => false,
        });
        Ok(())
    }

    pub fn lower_block_value(
        &mut self,
        block: &syn::Block,
        env: &mut Env,
        expected: Option<&Ty>,
    ) -> Result<Value, EmitError> {
        let n = block.stmts.len();
        let mut guards: Vec<String> = Vec::new();
        let saved_upper = env.upper_bounds.clone();
        for (i, stmt) in block.stmts.iter().enumerate() {
            if i + 1 == n {
                if let Stmt::Expr(e, None) = stmt {
                    if guards.is_empty() {
                        return self.lower_expr(e, env, expected);
                    }
                    let result_ty = expected.cloned().unwrap_or(Ty::Unit);
                    let result = self.temp(&result_ty, None);
                    self.line(format!("if ({}) begin", guards.join(" && ")));
                    self.indent += 1;
                    env.push_const_scope();
                    let v = self.lower_expr(e, env, expected)?;
                    env.pop_const_scope();
                    if result_ty.width() > 0 {
                        let v = self.coerce(v, &result_ty)?;
                        self.assign_result(&result.expr.clone(), &v.expr.clone(), env);
                    }
                    self.indent -= 1;
                    self.line("end");
                    return Ok(result);
                }
            }
            self.lower_stmt_guarded(stmt, env, &mut guards)?;
            self.record_guard(stmt, env);
        }
        env.upper_bounds.retain(|k, v| match saved_upper.get(k) {
            Some(old) => {
                *v = (*v).max(*old);
                true
            }
            None => false,
        });
        Ok(Value::new("1'b0", Ty::Unit))
    }

    fn lower_stmt_guarded(
        &mut self,
        stmt: &Stmt,
        env: &mut Env,
        guards: &mut Vec<String>,
    ) -> Result<(), EmitError> {
        if guards.is_empty() {
            self.lower_stmt(stmt, env)?;
        } else {
            self.line(format!("if ({}) begin", guards.join(" && ")));
            self.indent += 1;
            env.push_const_scope();
            self.lower_stmt(stmt, env)?;
            env.pop_const_scope();
            self.indent -= 1;
            self.line("end");
        }
        if stmt_may_return(stmt) {
            if let Some(done) = &env.done_flag {
                if self.flags_may_set.contains(done) {
                    guards.push(format!("(!{done})"));
                }
            }
        }
        let (may_brk, may_cont) = stmt_may_break_continue(stmt);
        if may_brk || may_cont {
            if let Some((brk, cont)) = env.loop_flags.last().cloned() {
                if may_brk && self.flags_may_set.contains(&brk) {
                    guards.push(format!("(!{brk})"));
                }
                if may_cont && self.flags_may_set.contains(&cont) {
                    guards.push(format!("(!{cont})"));
                }
            }
        }
        Ok(())
    }

    pub fn lower_stmt(&mut self, stmt: &Stmt, env: &mut Env) -> Result<(), EmitError> {
        match stmt {
            Stmt::Local(l) => {
                // `let s: &[T] = ..`: the slice binding is a
                // bounded snapshot value; capacity comes from
                // the initializer, not the annotation.
                let slice_ann = match &l.pat {
                    Pat::Type(pt) => match &*pt.ty {
                        Type::Reference(r) => match &*r.elem {
                            Type::Slice(sl) => Some(
                                self.resolver.resolve_type(&sl.elem, &env.subst)?,
                            ),
                            _ => None,
                        },
                        _ => None,
                    },
                    _ => None,
                };
                let ann_ty = match &l.pat {
                    Pat::Type(pt) if slice_ann.is_none() => Some(
                        self.resolver.resolve_type(&pt.ty, &env.subst)?,
                    ),
                    _ => None,
                };
                let pat = match &l.pat {
                    Pat::Type(pt) => (*pt.pat).clone(),
                    p => p.clone(),
                };
                match &l.init {
                    Some(init) => {
                        if init.diverge.is_some() {
                            return err("let-else in synth action is a named P1 hole");
                        }
                        let const_val = self.eval_const(&init.expr, env);
                        let sound_val = self.eval_const_sound(&init.expr, env);
                        let inferred = match &ann_ty {
                            Some(_) => None,
                            None => self.infer_ty(&init.expr, env),
                        };
                        let v = self.lower_expr(
                            &init.expr,
                            env,
                            ann_ty.as_ref().or(inferred.as_ref()),
                        )?;
                        let v = match (&ann_ty, &slice_ann) {
                            (Some(t), _) => self.coerce_place(v, t)?,
                            (None, Some(elem)) => {
                                let converted = match &v.ty {
                                    Ty::Slice(e, cap)
                                    | Ty::Iter(e, cap)
                                    | Ty::Drain(e, cap)
                                        if **e == *elem =>
                                    {
                                        Value::new(
                                            v.expr.clone(),
                                            Ty::Slice(e.clone(), *cap),
                                        )
                                    }
                                    Ty::Array(e, _) if **e == *elem => {
                                        let snap = self.seq_snapshot(v).unwrap();
                                        Value::new(
                                            snap.expr.clone(),
                                            Ty::Slice(Box::new(elem.clone()), match snap.ty {
                                                Ty::Iter(_, cap) => cap,
                                                _ => 0,
                                            }),
                                        )
                                    }
                                    _ => {
                                        return err(format!(
                                            "slice binding initializer has type {}, not a slice/array of the annotated element (spell as_slice() / &array)",
                                            v.ty.describe()
                                        ))
                                    }
                                };
                                self.shape("slice-annotation");
                                converted
                            }
                            (None, None) => v,
                        };
                        let upper_val =
                            self.expr_upper_bound(&init.expr, env, 0);
                        let v = self.materialize(v);
                        self.bind_pattern(&pat, &v, env)?;
                        if let (Pat::Ident(id), Some(cv)) = (&pat, const_val) {
                            env.const_locals.insert(id.ident.to_string(), cv);
                        }
                        if let Pat::Ident(id) = &pat {
                            let name = id.ident.to_string();
                            match sound_val {
                                Some(cv) => {
                                    let ty = env
                                        .locals
                                        .get(&name)
                                        .map(|l| l.ty.clone());
                                    if let Some(ty) = ty {
                                        env.const_locals.insert(
                                            name.clone(),
                                            Self::norm_const(cv, &ty),
                                        );
                                    }
                                    env.const_sound.insert(name);
                                }
                                _ => {
                                    env.const_sound.remove(&name);
                                }
                            }
                        }
                        if let (Pat::Ident(id), Some(ub)) = (&pat, upper_val) {
                            env.upper_bounds.insert(id.ident.to_string(), ub);
                        }
                        Ok(())
                    }
                    None => {
                        let ty = ann_ty.ok_or_else(|| {
                            EmitError("uninitialized let without type annotation".into())
                        })?;
                        let dummy = Value::new(int_literal(0, ty.width().max(1)), ty);
                        self.bind_pattern(&pat, &dummy, env)
                    }
                }
            }
            Stmt::Expr(e, _) => {
                self.lower_expr_stmt(e, env)?;
                Ok(())
            }
            Stmt::Macro(m) => {
                let e = Expr::Macro(syn::ExprMacro {
                    attrs: vec![],
                    mac: m.mac.clone(),
                });
                let _ = self.lower_expr(&e, env, None)?;
                Ok(())
            }
            Stmt::Item(_) => err(
                "item declaration inside a synth action body is not lowerable (helpers belong in #[cl_pure])",
            ),
        }
    }

    fn lower_expr_stmt(&mut self, e: &Expr, env: &mut Env) -> Result<(), EmitError> {
        match e {
            Expr::If(i) => self.lower_if_stmt(i, env),
            Expr::Match(m) => {
                let _ = self.lower_match_expr(m, env, Some(&Ty::Unit))?;
                Ok(())
            }
            Expr::While(w) => self.lower_while(w, env),
            Expr::ForLoop(fl) => self.lower_for(fl, env),
            Expr::Loop(l) => self.lower_loop(l, env),
            Expr::Block(b) => {
                let saved = env.locals.clone();
                let saved_c = env.const_locals.clone();
                self.lower_block_stmts(&b.block, env)?;
                env.locals = saved;
                env.const_locals.retain(|k, v| saved_c.get(k) == Some(v));
                Ok(())
            }
            _ => {
                let _ = self.lower_expr(e, env, None)?;
                Ok(())
            }
        }
    }

    fn lower_if_stmt(&mut self, i: &syn::ExprIf, env: &mut Env) -> Result<(), EmitError> {
        if let Expr::Let(let_e) = &*i.cond {
            let scrut = self.lower_expr(&let_e.expr, env, None)?;
            let scrut = self.materialize(scrut);
            let cond = self.pattern_cond(&let_e.pat, &scrut, env)?;
            self.line(format!("if ({cond}) begin"));
            self.indent += 1;
            env.push_const_scope();
            let saved = env.locals.clone();
            self.bind_pattern(&let_e.pat, &scrut, env)?;
            self.lower_block_stmts(&i.then_branch, env)?;
            env.locals = saved;
            env.pop_const_scope();
            self.indent -= 1;
            if let Some((_, els)) = &i.else_branch {
                self.line("end else begin");
                self.indent += 1;
                env.push_const_scope();
                self.lower_expr_stmt(els, env)?;
                env.pop_const_scope();
                self.indent -= 1;
            }
            self.line("end");
            self.shape("if-let");
            return Ok(());
        }
        if let Some(cv) = self.eval_const_sound(&i.cond, env) {
            self.shape("if-stmt");
            if cv != 0 {
                let saved = env.locals.clone();
                self.lower_block_stmts(&i.then_branch, env)?;
                env.locals = saved;
            } else if let Some((_, els)) = &i.else_branch {
                self.lower_expr_stmt(els, env)?;
            }
            return Ok(());
        }
        let cond = self.lower_expr(&i.cond, env, Some(&Ty::Bool))?;
        let cond = self.coerce(cond, &Ty::Bool)?;
        self.line(format!("if ({}) begin", cond.expr));
        self.indent += 1;
        env.push_const_scope();
        let saved = env.locals.clone();
        self.lower_block_stmts(&i.then_branch, env)?;
        env.locals = saved;
        env.pop_const_scope();
        self.indent -= 1;
        if let Some((_, els)) = &i.else_branch {
            if let Expr::If(inner) = &**els {
                self.line("end else begin");
                self.indent += 1;
                env.push_const_scope();
                self.lower_if_stmt(inner, env)?;
                env.pop_const_scope();
                self.indent -= 1;
                self.line("end");
            } else {
                self.line("end else begin");
                self.indent += 1;
                env.push_const_scope();
                self.lower_expr_stmt(els, env)?;
                env.pop_const_scope();
                self.indent -= 1;
                self.line("end");
            }
        } else {
            self.line("end");
        }
        self.shape("if-stmt");
        Ok(())
    }


    /// `loop {}` unroll: bound from a top-level counter assert
    /// in the body (`assert!(s <= n)`, s const-init, incremented
    /// by one each iteration; the magic_params shape). The
    /// assert is lowered every iteration, so running past the
    /// bound faults in SV as in CL; returning sets done and
    /// guards off the remaining unrolled iterations.

    /// Static upper bound of an integer expression, when
    /// derivable: const exprs, if/match branch maxima, helper
    /// return maxima (`booth4_digit_count::<N>(sign)`), and
    /// arithmetic over bounded operands. Used only to bound
    /// while unrolls; `None` keeps the named rejection.
    fn expr_upper_bound(&self, e: &Expr, env: &Env, depth: usize) -> Option<i128> {
        if depth > 6 {
            return None;
        }
        if let Some(c) = self.eval_const(e, env) {
            return Some(c);
        }
        match e {
            Expr::Path(p) if p.path.segments.len() == 1 => {
                env.upper_bounds
                    .get(&p.path.segments[0].ident.to_string())
                    .copied()
            }
            Expr::Paren(x) => self.expr_upper_bound(&x.expr, env, depth + 1),
            Expr::Group(x) => self.expr_upper_bound(&x.expr, env, depth + 1),
            Expr::Cast(c) => self.expr_upper_bound(&c.expr, env, depth + 1),
            Expr::If(i) => {
                let then_v = self.block_upper_bound(&i.then_branch, env, depth + 1)?;
                let (_, else_e) = i.else_branch.as_ref()?;
                let else_v = self.expr_upper_bound(else_e, env, depth + 1)?;
                Some(then_v.max(else_v))
            }
            Expr::Match(m) => {
                let mut best: Option<i128> = None;
                for arm in &m.arms {
                    let v = self.expr_upper_bound(&arm.body, env, depth + 1)?;
                    best = Some(best.map_or(v, |b: i128| b.max(v)));
                }
                best
            }
            Expr::Block(b) => self.block_upper_bound(&b.block, env, depth + 1),
            Expr::Binary(b) => {
                let l = self.expr_upper_bound(&b.left, env, depth + 1);
                let r = self.expr_upper_bound(&b.right, env, depth + 1);
                match b.op {
                    BinOp::Add(_) => Some(l?.checked_add(r?)?),
                    BinOp::Mul(_) => {
                        let (l, r) = (l?, r?);
                        if l >= 0 && r >= 0 { l.checked_mul(r) } else { None }
                    }
                    BinOp::Sub(_) => {
                        // l - r <= l when r >= 0: const r, or r
                        // of unsigned inferred type.
                        let l = l?;
                        let r_nonneg = self
                            .eval_const(&b.right, env)
                            .map(|c| c >= 0)
                            .unwrap_or_else(|| {
                                self.infer_ty(&b.right, env)
                                    .map(|t| !t.is_signed())
                                    .unwrap_or(false)
                            });
                        if r_nonneg { Some(l) } else { None }
                    }
                    BinOp::Div(_) => l,
                    BinOp::Rem(_) => r.map(|r| r - 1),
                    BinOp::Shr(_) => {
                        let l = l?;
                        let sh = self.eval_const(&b.right, env).unwrap_or(0);
                        if l >= 0 && (0..127).contains(&sh) {
                            Some(l >> sh)
                        } else {
                            Some(l)
                        }
                    }
                    BinOp::Shl(_) => {
                        let l = l?;
                        let sh = self.eval_const(&b.right, env)?;
                        if l >= 0 && (0..127).contains(&sh) {
                            l.checked_shl(sh as u32)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            Expr::Call(c) => {
                // Helper return maximum with turbofish seeded
                // and parameter upper bounds from arguments.
                let Expr::Path(p) = &*c.func else { return None };
                let qual = path_string(&p.path);
                let f = self.world.find_fn_in(&qual, &env.body_id)?;
                let mut env2 = env.clone();
                let seed = self.turbofish_seed(&f.sig, Some(&p.path), env);
                env2.subst.types.extend(seed.types);
                env2.subst.consts.extend(seed.consts);
                let params: Vec<Option<String>> = f
                    .sig
                    .inputs
                    .iter()
                    .filter_map(|i| match i {
                        syn::FnArg::Typed(t) => Some(match &*t.pat {
                            Pat::Ident(id) => Some(id.ident.to_string()),
                            _ => None,
                        }),
                        syn::FnArg::Receiver(_) => None,
                    })
                    .collect();
                for (param, arg) in params.iter().zip(c.args.iter()) {
                    if let (Some(pname), Some(ub)) = (
                        param,
                        self.expr_upper_bound(arg, env, depth + 1),
                    ) {
                        env2.upper_bounds.insert(pname.clone(), ub);
                    }
                }
                fn collect_returns(block: &syn::Block, out: &mut Vec<Expr>) {
                    for (idx, stmt) in block.stmts.iter().enumerate() {
                        let is_last = idx + 1 == block.stmts.len();
                        match stmt {
                            Stmt::Expr(Expr::Return(r), _) => {
                                if let Some(e) = &r.expr {
                                    out.push((**e).clone());
                                }
                            }
                            Stmt::Expr(Expr::If(i), _) => {
                                collect_returns(&i.then_branch, out);
                                if let Some((_, els)) = &i.else_branch {
                                    match &**els {
                                        Expr::Block(b) => {
                                            collect_returns(&b.block, out)
                                        }
                                        other => out.push(other.clone()),
                                    }
                                }
                            }
                            Stmt::Expr(Expr::Block(b), _) => {
                                collect_returns(&b.block, out)
                            }
                            Stmt::Expr(e, None) if is_last => {
                                if !matches!(e, Expr::Return(_) | Expr::If(_)) {
                                    out.push(e.clone());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let mut returns = Vec::new();
                collect_returns(&f.block, &mut returns);
                if returns.is_empty() {
                    return None;
                }
                let mut best: Option<i128> = None;
                for r in &returns {
                    let v = self.expr_upper_bound(r, &env2, depth + 1)?;
                    best = Some(best.map_or(v, |b: i128| b.max(v)));
                }
                best
            }
            Expr::MethodCall(mc) => {
                let name = mc.method.to_string();
                match name.as_str() {
                    "wrapping_shr" | "wrapping_div" | "wrapping_rem" => {
                        self.expr_upper_bound(&mc.receiver, env, depth + 1)
                    }
                    "min" => {
                        let a = self.expr_upper_bound(&mc.receiver, env, depth + 1);
                        let b = mc
                            .args
                            .first()
                            .and_then(|x| self.expr_upper_bound(x, env, depth + 1));
                        match (a, b) {
                            (Some(a), Some(b)) => Some(a.min(b)),
                            (Some(a), None) => Some(a),
                            (None, Some(b)) => Some(b),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn block_upper_bound(
        &self,
        block: &syn::Block,
        env: &Env,
        depth: usize,
    ) -> Option<i128> {
        // Straight-line lets feed upper bounds forward; the
        // trailing expression's bound is the block's.
        let mut env2 = env.clone();
        let mut trailing: Option<&Expr> = None;
        for stmt in &block.stmts {
            match stmt {
                Stmt::Local(local) => {
                    if let (Pat::Ident(id), Some(init)) = (&local.pat, &local.init) {
                        if let Some(ub) =
                            self.expr_upper_bound(&init.expr, &env2, depth + 1)
                        {
                            env2.upper_bounds
                                .insert(id.ident.to_string(), ub);
                        }
                        if let Some(cv) = self.eval_const(&init.expr, &env2) {
                            env2.const_locals
                                .insert(id.ident.to_string(), cv);
                        }
                    }
                    trailing = None;
                }
                Stmt::Expr(e, None) => trailing = Some(e),
                _ => trailing = None,
            }
        }
        self.expr_upper_bound(trailing?, &env2, depth + 1)
    }

    /// Body with no break/continue/return: its unrolled
    /// iterations execute unconditionally (the brk/done guards
    /// are constant-false), so sound constants flow through
    /// iterations and a sound-constant while condition can
    /// stop the unroll.
    fn plain_loop_body(block: &syn::Block) -> bool {
        block.stmts.iter().all(|stmt| {
            !stmt_may_return(stmt)
                && stmt_may_break_continue(stmt) == (false, false)
        })
    }

    fn lower_loop(&mut self, l: &syn::ExprLoop, env: &mut Env) -> Result<(), EmitError> {
        let bound = self.loop_bound(l, env).ok_or_else(|| {
            EmitError(
                "unbounded `loop` in synth action: no static unroll bound (data-dependent termination is excluded; a top-level counter assert `assert!(s <= N)` bounds it)"
                    .into(),
            )
        })?;
        let brk = self.flag("brk");
        let cont = self.flag("cont");
        env.loop_flags.push((brk.clone(), cont.clone()));
        let saved_locals = env.locals.clone();
        let plain = Self::plain_loop_body(&l.body);
        for _ in 0..bound {
            if !plain {
                self.line(format!("{cont} = 1'b0;"));
            }
            if plain {
                let iter_saved = env.locals.clone();
                self.lower_block_stmts(&l.body, env)?;
                env.locals = iter_saved;
                continue;
            }
            let done_guard = match &env.done_flag {
                Some(d) => format!(" && (!{d})"),
                None => String::new(),
            };
            self.line(format!("if (!{brk}{done_guard}) begin"));
            self.indent += 1;
            env.push_const_scope();
            let iter_saved = env.locals.clone();
            self.lower_block_stmts(&l.body, env)?;
            env.locals = iter_saved;
            env.pop_const_scope();
            self.indent -= 1;
            self.line("end");
        }
        env.locals = saved_locals;
        env.loop_flags.pop();
        self.shape("loop-unroll");
        Ok(())
    }

    fn loop_bound(&self, l: &syn::ExprLoop, env: &Env) -> Option<usize> {
        if let Some(b) = self.countdown_loop_bound(l, env) {
            return Some(b);
        }
        let mut counter: Option<(String, i128)> = None;
        let mut increments: Vec<String> = Vec::new();
        for stmt in &l.body.stmts {
            match stmt {
                Stmt::Macro(m) => {
                    let name = m.mac.path.segments.last()
                        .map(|s| s.ident.to_string()).unwrap_or_default();
                    if name != "assert" { continue; }
                    let parts = crate::parse::split_top_level_pub(m.mac.tokens.clone());
                    let Some(first) = parts.first() else { continue };
                    let Ok(cond) = syn::parse2::<Expr>(first.clone()) else { continue };
                    if let Expr::Binary(b) = &cond {
                        let var = match &*b.left {
                            Expr::Path(p) if p.path.segments.len() == 1 =>
                                p.path.segments[0].ident.to_string(),
                            _ => continue,
                        };
                        let c = self.eval_const(&b.right, env).or_else(|| {
                            match &*b.right {
                                Expr::Path(q) if q.path.segments.len() == 1 => env
                                    .upper_bounds
                                    .get(&q.path.segments[0].ident.to_string())
                                    .copied(),
                                _ => None,
                            }
                        });
                        if let Some(c) = c {
                            let ub = match b.op {
                                BinOp::Le(_) => Some(c),
                                BinOp::Lt(_) => Some(c - 1),
                                _ => None,
                            };
                            if let Some(ub) = ub { counter = Some((var, ub)); }
                        }
                    }
                }
                Stmt::Expr(Expr::Binary(b), _) => {
                    if matches!(b.op, BinOp::AddAssign(_)) {
                        if let Expr::Path(p) = &*b.left {
                            if p.path.segments.len() == 1
                                && self.eval_const(&b.right, env) == Some(1) {
                                increments.push(p.path.segments[0].ident.to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let (var, ub) = counter?;
        if increments.iter().filter(|v| **v == var).count() != 1 { return None; }
        let init = env.const_locals.get(&var).copied()?;
        // Exactly one assignment to var in the whole body (the
        // increment): count `var =` / `var op=` token patterns
        // in the body token stream, excluding `==`/`<=`/`>=`/`!=`.
        fn flatten(
            ts: proc_macro2::TokenStream,
            out: &mut Vec<proc_macro2::TokenTree>,
        ) {
            for tt in ts {
                match tt {
                    proc_macro2::TokenTree::Group(g) => {
                        flatten(g.stream(), out)
                    }
                    other => out.push(other),
                }
            }
        }
        let mut toks: Vec<proc_macro2::TokenTree> = Vec::new();
        flatten(l.body.to_token_stream(), &mut toks);
        let mut assigns = 0usize;
        for w in toks.windows(3) {
            if let proc_macro2::TokenTree::Ident(id) = &w[0] {
                if id.to_string() != var {
                    continue;
                }
                // Plain `var =` (not `==`: next punct after
                // `=` would be another `=`), or compound
                // `var +=` / `var <<=`.
                match (&w[1], &w[2]) {
                    (proc_macro2::TokenTree::Punct(p), next)
                        if p.as_char() == '='
                            && !matches!(
                                next,
                                proc_macro2::TokenTree::Punct(q)
                                    if q.as_char() == '='
                            ) =>
                    {
                        assigns += 1;
                    }
                    (
                        proc_macro2::TokenTree::Punct(p),
                        proc_macro2::TokenTree::Punct(q),
                    ) if q.as_char() == '='
                        && matches!(
                            p.as_char(),
                            '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^'
                        ) =>
                    {
                        assigns += 1;
                    }
                    _ => {}
                }
            }
        }
        if assigns != 1 { return None; }
        let bound = ub - init + 2;
        if (0..=4096).contains(&bound) { Some(bound as usize) } else { None }
    }


    /// Countdown `loop` bound: a const-initialized local
    /// `pos` with a top-level `if pos == 0 { break; }` before
    /// its single top-level decrement (`pos -= 1` /
    /// `pos = pos.wrapping_sub(1)` / `pos = pos - 1`), no
    /// other assignment to `pos` anywhere in the body, and
    /// no `continue` that could skip the decrement. Every
    /// non-breaking iteration decrements once, so iterations
    /// are at most init + 1 (the unroll adds one guarded
    /// spare). This is the posit regime-run scan shape.
    fn countdown_loop_bound(&self, l: &syn::ExprLoop, env: &Env) -> Option<usize> {
        if l.body
            .stmts
            .iter()
            .any(|stmt| stmt_may_break_continue(stmt).1)
        {
            return None;
        }
        let is_var = |e: &Expr, var: &str| -> bool {
            matches!(e, Expr::Path(p) if p.path.is_ident(var))
        };
        // Candidate decrement statements (top level only).
        let mut found: Option<(String, usize)> = None;
        for (idx, stmt) in l.body.stmts.iter().enumerate() {
            let Stmt::Expr(e, _) = stmt else { continue };
            let var = match e {
                Expr::Binary(b) if matches!(b.op, BinOp::SubAssign(_)) => {
                    match &*b.left {
                        Expr::Path(p) if p.path.segments.len() == 1
                            && self.eval_const(&b.right, env) == Some(1) =>
                        {
                            Some(p.path.segments[0].ident.to_string())
                        }
                        _ => None,
                    }
                }
                Expr::Assign(a) => match &*a.left {
                    Expr::Path(p) if p.path.segments.len() == 1 => {
                        let var = p.path.segments[0].ident.to_string();
                        let dec = match &*a.right {
                            Expr::MethodCall(mc) => {
                                mc.method == "wrapping_sub"
                                    && mc.args.len() == 1
                                    && is_var(&mc.receiver, &var)
                                    && self.eval_const(&mc.args[0], env) == Some(1)
                            }
                            Expr::Binary(b) if matches!(b.op, BinOp::Sub(_)) => {
                                is_var(&b.left, &var)
                                    && self.eval_const(&b.right, env) == Some(1)
                            }
                            _ => false,
                        };
                        if dec {
                            Some(var)
                        } else {
                            None
                        }
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some(var) = var {
                if found.is_some() {
                    return None;
                }
                found = Some((var, idx));
            }
        }
        let (var, dec_idx) = found?;
        // Top-level break-if-zero before the decrement.
        let break_zero = l.body.stmts[..dec_idx].iter().any(|stmt| {
            let Stmt::Expr(Expr::If(i), _) = stmt else {
                return false;
            };
            let cond_zero = match &*i.cond {
                Expr::Binary(b) if matches!(b.op, BinOp::Eq(_)) => {
                    (is_var(&b.left, &var) && self.eval_const(&b.right, env) == Some(0))
                        || (is_var(&b.right, &var)
                            && self.eval_const(&b.left, env) == Some(0))
                }
                _ => false,
            };
            cond_zero
                && i.then_branch.stmts.iter().any(|s| {
                    matches!(s, Stmt::Expr(Expr::Break(_), _))
                })
        });
        if !break_zero {
            return None;
        }
        // Exactly one assignment to var in the whole body
        // (the decrement), and no shadowing `let var`.
        fn flatten(
            ts: proc_macro2::TokenStream,
            out: &mut Vec<proc_macro2::TokenTree>,
        ) {
            for tt in ts {
                match tt {
                    proc_macro2::TokenTree::Group(g) => flatten(g.stream(), out),
                    other => out.push(other),
                }
            }
        }
        let mut toks: Vec<proc_macro2::TokenTree> = Vec::new();
        flatten(l.body.to_token_stream(), &mut toks);
        let mut assigns = 0usize;
        for w in toks.windows(3) {
            if let proc_macro2::TokenTree::Ident(id) = &w[0] {
                if id == "let" {
                    if let proc_macro2::TokenTree::Ident(next) = &w[1] {
                        if next.to_string() == var {
                            return None;
                        }
                    }
                    continue;
                }
                if id.to_string() != var {
                    continue;
                }
                match (&w[1], &w[2]) {
                    (proc_macro2::TokenTree::Punct(p), next)
                        if p.as_char() == '='
                            && !matches!(
                                next,
                                proc_macro2::TokenTree::Punct(q)
                                    if q.as_char() == '='
                            ) =>
                    {
                        assigns += 1;
                    }
                    (
                        proc_macro2::TokenTree::Punct(p),
                        proc_macro2::TokenTree::Punct(q),
                    ) if q.as_char() == '='
                        && matches!(
                            p.as_char(),
                            '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^'
                        ) =>
                    {
                        assigns += 1;
                    }
                    _ => {}
                }
            }
        }
        if assigns != 1 {
            return None;
        }
        // Init value: exact const local, or (unsigned var
        // only) its tracked upper bound — a `let pos = N - 2`
        // under an early-return guard loses its const_local
        // at the guard scope pop but keeps the upper bound.
        let unsigned = matches!(
            env.locals.get(&var).map(|l| &l.ty),
            Some(Ty::Usize) | Some(Ty::Int { signed: false, .. })
        );
        let init = env.const_locals.get(&var).copied().or_else(|| {
            if unsigned {
                env.upper_bounds.get(&var).copied()
            } else {
                None
            }
        })?;
        if init < 0 {
            return None;
        }
        let bound = init + 2;
        if (0..=4096).contains(&bound) {
            Some(bound as usize)
        } else {
            None
        }
    }

    fn lower_while(&mut self, w: &syn::ExprWhile, env: &mut Env) -> Result<(), EmitError> {
        let bound = self.while_bound(w, env)?;
        // Post-loop upper bounds for counters incremented by a
        // constant step exactly once per iteration
        // (`while 1<<i < max { i += 1 }` then `while i > from`):
        // i <= init + bound*step after the loop.
        let mut post_bounds: Vec<(String, i128)> = Vec::new();
        {
            fn scan_assigns(
                block: &syn::Block,
                out: &mut Vec<(String, Option<i128>)>,
                em: &Emitter,
                env: &Env,
            ) {
                for stmt in &block.stmts {
                    match stmt {
                        Stmt::Expr(Expr::Binary(b), _)
                            if matches!(b.op, BinOp::AddAssign(_)) =>
                        {
                            if let Expr::Path(p) = &*b.left {
                                if p.path.segments.len() == 1 {
                                    out.push((
                                        p.path.segments[0].ident.to_string(),
                                        em.eval_const(&b.right, env),
                                    ));
                                }
                            }
                        }
                        Stmt::Expr(Expr::Assign(a), _) => {
                            if let Expr::Path(p) = &*a.left {
                                if p.path.segments.len() == 1 {
                                    out.push((
                                        p.path.segments[0].ident.to_string(),
                                        None,
                                    ));
                                }
                            }
                        }
                        Stmt::Expr(Expr::If(i), _) => {
                            scan_assigns(&i.then_branch, out, em, env);
                            if let Some((_, els)) = &i.else_branch {
                                if let Expr::Block(b) = &**els {
                                    scan_assigns(&b.block, out, em, env);
                                }
                            }
                        }
                        Stmt::Expr(Expr::Block(b), _) => {
                            scan_assigns(&b.block, out, em, env)
                        }
                        _ => {}
                    }
                }
            }
            let mut assigns: Vec<(String, Option<i128>)> = Vec::new();
            scan_assigns(&w.body, &mut assigns, self, env);
            for (var, step) in &assigns {
                if assigns.iter().filter(|(v, _)| v == var).count() != 1 {
                    continue;
                }
                let Some(step) = step.filter(|st| *st > 0) else {
                    continue;
                };
                let base = env
                    .const_locals
                    .get(var)
                    .copied()
                    .or_else(|| env.upper_bounds.get(var).copied());
                if let Some(base) = base {
                    post_bounds.push((var.clone(), base + bound as i128 * step));
                }
            }
        }
        let brk = self.flag("brk");
        let cont = self.flag("cont");
        env.loop_flags.push((brk.clone(), cont.clone()));
        let saved_locals = env.locals.clone();
        let plain = Self::plain_loop_body(&w.body);
        for _ in 0..bound {
            if !plain {
                self.line(format!("{cont} = 1'b0;"));
            }
            if plain {
                if let Some(cv) = self.eval_const_sound(&w.cond, env) {
                    if cv == 0 {
                        break;
                    }
                    let iter_saved = env.locals.clone();
                    self.lower_block_stmts(&w.body, env)?;
                    env.locals = iter_saved;
                    continue;
                }
            }
            let cond = self.lower_expr(&w.cond, env, Some(&Ty::Bool))?;
            let cond = self.coerce(cond, &Ty::Bool)?;
            self.line(format!("if (!{brk} && ({})) begin", cond.expr));
            self.indent += 1;
            env.push_const_scope();
            let iter_saved = env.locals.clone();
            self.lower_block_stmts(&w.body, env)?;
            env.locals = iter_saved;
            env.pop_const_scope();
            self.indent -= 1;
            self.line("end");
        }
        env.locals = saved_locals;
        env.loop_flags.pop();
        for (var, ub) in post_bounds {
            let e = env.upper_bounds.entry(var).or_insert(ub);
            *e = (*e).min(ub);
        }
        self.shape("while-unroll");
        Ok(())
    }

    /// Elaboration-constant evaluation in env: const locals and
    /// early-return upper bounds are not constants, but a const
    /// local's value is (`let n = K; while i < n`, `let v = c`).
    pub fn eval_const(&self, e: &Expr, env: &Env) -> Option<i128> {
        self.eval_const_inner(e, env, false)
    }

    /// Sound-constant evaluation: like `eval_const`, but a
    /// local only counts when its binding is in `const_sound`.
    /// This is the only form allowed to fold reads, prune
    /// branches, or stop a loop unroll.
    pub fn eval_const_sound(&self, e: &Expr, env: &Env) -> Option<i128> {
        self.eval_const_inner(e, env, true)
    }

    fn eval_const_inner(&self, e: &Expr, env: &Env, sound_only: bool) -> Option<i128> {
        match e {
            Expr::Path(p) if p.path.segments.len() == 1 => {
                let name = p.path.segments[0].ident.to_string();
                if let Some(v) = env.const_locals.get(&name) {
                    if !sound_only || env.const_sound.contains(&name) {
                        return Some(*v);
                    }
                    return None;
                }
                self.resolver.const_eval(e, &env.subst)
            }
            Expr::Paren(p) => self.eval_const_inner(&p.expr, env, sound_only),
            Expr::Group(g) => self.eval_const_inner(&g.expr, env, sound_only),
            Expr::Cast(c) => self.eval_const_inner(&c.expr, env, sound_only),
            Expr::Unary(u) => {
                let v = self.eval_const_inner(&u.expr, env, sound_only)?;
                match u.op {
                    UnOp::Neg(_) => v.checked_neg(),
                    // Bool `!` is logical: `!true` const-folded
                    // bitwise to -2 (truthy) made `dw32 = !dw64`
                    // prune to the dw32 branch in rocket alu.
                    UnOp::Not(_) => {
                        // Bool const generics (`!EN_MASK`) have
                        // no inferred type; a subst const of
                        // 0/1 under `!` is the bool case (a
                        // usize `!N` would not fold to -2
                        // either).
                        let bool_generic = match &*u.expr {
                            Expr::Path(p) if p.path.segments.len() == 1 => {
                                let name =
                                    p.path.segments[0].ident.to_string();
                                !env.locals.contains_key(&name)
                                    && env.subst.consts.contains_key(&name)
                                    && (v == 0 || v == 1)
                            }
                            _ => false,
                        };
                        if self.infer_ty(&u.expr, env) == Some(Ty::Bool)
                            || bool_generic
                        {
                            Some((v == 0) as i128)
                        } else {
                            Some(!v)
                        }
                    }
                    _ => None,
                }
            }
            Expr::Binary(b) => {
                let l = self.eval_const_inner(&b.left, env, sound_only)?;
                let r = self.eval_const_inner(&b.right, env, sound_only)?;
                match b.op {
                    BinOp::Add(_) => l.checked_add(r),
                    BinOp::Sub(_) => l.checked_sub(r),
                    BinOp::Mul(_) => l.checked_mul(r),
                    BinOp::Div(_) => l.checked_div(r),
                    BinOp::Rem(_) => l.checked_rem(r),
                    BinOp::Shl(_) => u32::try_from(r).ok().and_then(|r| l.checked_shl(r)),
                    BinOp::Shr(_) => u32::try_from(r).ok().and_then(|r| l.checked_shr(r)),
                    BinOp::BitAnd(_) => Some(l & r),
                    BinOp::BitOr(_) => Some(l | r),
                    BinOp::BitXor(_) => Some(l ^ r),
                    BinOp::Eq(_) => Some((l == r) as i128),
                    BinOp::Ne(_) => Some((l != r) as i128),
                    BinOp::Lt(_) => Some((l < r) as i128),
                    BinOp::Le(_) => Some((l <= r) as i128),
                    BinOp::Gt(_) => Some((l > r) as i128),
                    BinOp::Ge(_) => Some((l >= r) as i128),
                    BinOp::And(_) => Some(((l != 0) && (r != 0)) as i128),
                    BinOp::Or(_) => Some(((l != 0) || (r != 0)) as i128),
                    _ => None,
                }
            }
            Expr::MethodCall(mc) => {
                let recv = self.eval_const_inner(&mc.receiver, env, sound_only)?;
                let arg = mc
                    .args
                    .first()
                    .and_then(|a| self.eval_const_inner(a, env, sound_only));
                match (mc.method.to_string().as_str(), arg) {
                    ("wrapping_shl", Some(a)) => {
                        u32::try_from(a).ok().and_then(|a| recv.checked_shl(a))
                    }
                    ("wrapping_shr", Some(a)) => {
                        u32::try_from(a).ok().and_then(|a| recv.checked_shr(a))
                    }
                    ("wrapping_add", Some(a)) => recv.checked_add(a),
                    ("wrapping_sub", Some(a)) => recv.checked_sub(a),
                    ("wrapping_mul", Some(a)) => recv.checked_mul(a),
                    ("wrapping_div", Some(a)) => recv.checked_div(a),
                    ("wrapping_rem", Some(a)) => recv.checked_rem(a),
                    ("wrapping_neg", None) => recv.checked_neg(),
                    ("min", Some(a)) => Some(recv.min(a)),
                    ("max", Some(a)) => Some(recv.max(a)),
                    _ => self.resolver.const_eval(e, &env.subst),
                }
            }
            _ => self.resolver.const_eval(e, &env.subst),
        }
    }

    /// Wrap a constant to a local's type width/signedness, as
    /// the SV assignment truncates it.
    pub fn norm_const(v: i128, ty: &Ty) -> i128 {
        let w = ty.width();
        if w == 0 || w >= 128 {
            return v;
        }
        let masked = (v as u128) & ((1u128 << w) - 1);
        if ty.is_signed() && masked >= (1u128 << (w - 1)) {
            masked as i128 - (1i128 << w)
        } else {
            masked as i128
        }
    }

    /// Record an upper bound from an early-return guard stmt:
    /// `if i > 64 { return .. }` (no else) bounds i <= 64 for
    /// the rest of the enclosing block.
    fn record_guard(&self, stmt: &Stmt, env: &mut Env) {
        let Stmt::Expr(Expr::If(i), _) = stmt else {
            return;
        };
        if i.else_branch.is_some() {
            return;
        }
        if !i.then_branch.stmts.iter().any(stmt_may_return) {
            return;
        }
        let Expr::Binary(b) = &*i.cond else { return };
        // var > c  /  var >= c  /  c < var  /  c <= var
        fn unwrap<'a>(mut e: &'a Expr) -> &'a Expr {
            loop {
                match e {
                    Expr::Cast(c) => e = &c.expr,
                    Expr::Paren(p) => e = &p.expr,
                    Expr::Group(g) => e = &g.expr,
                    _ => return e,
                }
            }
        }
        let var_of = |e: &Expr| -> Option<String> {
            match unwrap(e) {
                Expr::Path(p) if p.path.segments.len() == 1 => {
                    Some(p.path.segments[0].ident.to_string())
                }
                _ => None,
            }
        };
        let bound = match b.op {
            BinOp::Gt(_) => var_of(&b.left)
                .zip(self.eval_const(&b.right, env))
                .map(|(v, c)| (v, c)),
            BinOp::Ge(_) => var_of(&b.left)
                .zip(self.eval_const(&b.right, env))
                .map(|(v, c)| (v, c - 1)),
            BinOp::Lt(_) => var_of(&b.right)
                .zip(self.eval_const(&b.left, env))
                .map(|(v, c)| (v, c)),
            BinOp::Le(_) => var_of(&b.right)
                .zip(self.eval_const(&b.left, env))
                .map(|(v, c)| (v, c - 1)),
            _ => None,
        };
        if let Some((var, ub)) = bound {
            let e = env.upper_bounds.entry(var).or_insert(ub);
            *e = (*e).min(ub);
        }
    }

    fn while_bound(&mut self, w: &syn::ExprWhile, env: &Env) -> Result<usize, EmitError> {
        if let Some(b) = self.cond_bound(&w.cond, &w.body, env) {
            if b <= 4096 {
                return Ok(b);
            }
        }
        err(format!(
            "while loop `{}` has no derivable static unroll bound (countdown/countup over a const-initialized local only; data-dependent termination is excluded)",
            w.cond.to_token_stream()
        ))
    }

    /// Unroll bound from a while condition. The unrolled body
    /// re-checks the condition each iteration, so the bound
    /// only needs to cover the maximum iteration count under
    /// the subset's countdown/countup discipline (the loop
    /// variable moves at least one step toward exit per
    /// iteration, as the original bound derivation assumed).
    fn cond_bound(&self, cond: &Expr, body: &syn::Block, env: &Env) -> Option<usize> {
        if let Some(b) = self.done_loop_bound(cond, body, env) {
            return Some(b);
        }
        match cond {
            Expr::Binary(b) if matches!(b.op, BinOp::And(_)) => {
                let l = self.cond_bound(&b.left, body, env);
                let r = self.cond_bound(&b.right, body, env);
                match (l, r) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            }
            Expr::Paren(p) => self.cond_bound(&p.expr, body, env),
            Expr::Group(g) => self.cond_bound(&g.expr, body, env),
            Expr::Binary(b) => self.cmp_bound(b, body, env),
            _ => None,
        }
    }


    /// `while !done { if 1<<i >= C { ..; done = true; }
    /// else if .. { done = true; } else { i += 1; } }`:
    /// every leaf either sets done or increments one counter,
    /// and a done leaf is guarded by the counter reaching a
    /// constant threshold, bounding iterations.
    fn done_loop_bound(
        &self,
        cond: &Expr,
        body: &syn::Block,
        env: &Env,
    ) -> Option<usize> {
        fn unwrap(mut e: &Expr) -> &Expr {
            loop {
                match e {
                    Expr::Cast(c) => e = &c.expr,
                    Expr::Paren(p) => e = &p.expr,
                    Expr::Group(g) => e = &g.expr,
                    _ => return e,
                }
            }
        }
        let done_var = match unwrap(cond) {
            Expr::Unary(u) if matches!(u.op, UnOp::Not(_)) => match unwrap(&u.expr) {
                Expr::Path(p) if p.path.segments.len() == 1 => {
                    p.path.segments[0].ident.to_string()
                }
                _ => return None,
            },
            Expr::Binary(b) if matches!(b.op, BinOp::Eq(_) | BinOp::Ne(_)) => {
                match (unwrap(&b.left), unwrap(&b.right)) {
                    (Expr::Path(p), Expr::Lit(l))
                        if p.path.segments.len() == 1 =>
                    {
                        let is_false =
                            matches!(&l.lit, syn::Lit::Bool(x) if !x.value);
                        let is_true =
                            matches!(&l.lit, syn::Lit::Bool(x) if x.value);
                        if (matches!(b.op, BinOp::Eq(_)) && is_false)
                            || (matches!(b.op, BinOp::Ne(_)) && is_true)
                        {
                            p.path.segments[0].ident.to_string()
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        // Collect if/else leaves with their guard conditions.
        fn leaves(
            block: &syn::Block,
            guards: &mut Vec<Expr>,
            out: &mut Vec<(Vec<Expr>, syn::Block)>,
        ) -> bool {
            if block.stmts.len() == 1 {
                if let Stmt::Expr(Expr::If(i), _) = &block.stmts[0] {
                    guards.push((*i.cond).clone());
                    if !leaves(&i.then_branch, guards, out) {
                        return false;
                    }
                    guards.pop();
                    return match &i.else_branch {
                        Some((_, els)) => match &**els {
                            Expr::Block(b) => leaves(&b.block, guards, out),
                            Expr::If(inner) => {
                                let wrap = syn::Block {
                                    brace_token: Default::default(),
                                    stmts: vec![Stmt::Expr(
                                        Expr::If(inner.clone()),
                                        None,
                                    )],
                                };
                                leaves(&wrap, guards, out)
                            }
                            _ => false,
                        },
                        None => {
                            // Implicit else leaf: empty block.
                            out.push((
                                guards.clone(),
                                syn::Block {
                                    brace_token: Default::default(),
                                    stmts: vec![],
                                },
                            ));
                            true
                        }
                    };
                }
            }
            out.push((guards.clone(), block.clone()));
            true
        }
        let mut leaf_list = Vec::new();
        if !leaves(body, &mut Vec::new(), &mut leaf_list) {
            return None;
        }
        let mut counter: Option<String> = None;
        let mut done_guards: Vec<Expr> = Vec::new();
        let mut saw_done = false;
        let mut saw_inc = false;
        for (guards, block) in &leaf_list {
            let mut sets_done = false;
            let mut inc_var: Option<String> = None;
            for stmt in &block.stmts {
                let Stmt::Expr(e, _) = stmt else { continue };
                match e {
                    Expr::Assign(a) => {
                        if let Expr::Path(p) = unwrap(&a.left) {
                            if p.path.segments.len() == 1 {
                                let name =
                                    p.path.segments[0].ident.to_string();
                                if name == done_var {
                                    if let Expr::Lit(l) = unwrap(&a.right) {
                                        if matches!(
                                            &l.lit,
                                            syn::Lit::Bool(x) if x.value
                                        ) {
                                            sets_done = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Expr::Binary(b)
                        if matches!(b.op, BinOp::AddAssign(_)) =>
                    {
                        if let Expr::Path(p) = unwrap(&b.left) {
                            if p.path.segments.len() == 1
                                && self.eval_const(&b.right, env) == Some(1)
                            {
                                inc_var = Some(
                                    p.path.segments[0].ident.to_string(),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            if sets_done {
                saw_done = true;
                done_guards.extend(guards.iter().cloned());
            } else if let Some(v) = inc_var {
                saw_inc = true;
                match &counter {
                    None => counter = Some(v),
                    Some(c) if *c == v => {}
                    _ => return None,
                }
            } else {
                // Leaf neither finishes nor progresses.
                return None;
            }
        }
        if !saw_done || !saw_inc {
            return None;
        }
        let counter = counter?;
        let init = env.const_locals.get(&counter).copied().unwrap_or(0);
        // Threshold from a done guard mentioning the counter.
        for g in &done_guards {
            let Expr::Binary(b) = unwrap(g) else { continue };
            if !matches!(b.op, BinOp::Ge(_) | BinOp::Gt(_) | BinOp::Eq(_)) {
                continue;
            }
            let Some(c) = self.eval_const(&b.right, env) else {
                continue;
            };
            // `1 << i >= C` / `1usize.wrapping_shl(i) >= C`.
            let shl_counter = match unwrap(&b.left) {
                Expr::MethodCall(mc) if mc.method == "wrapping_shl" => {
                    self.eval_const(&mc.receiver, env) == Some(1)
                        && mc.args.first().map(|a| {
                            matches!(unwrap(a), Expr::Path(p)
                                if p.path.segments.len() == 1
                                    && p.path.segments[0].ident == counter)
                        }) == Some(true)
                }
                Expr::Binary(bb) if matches!(bb.op, BinOp::Shl(_)) => {
                    self.eval_const(&bb.left, env) == Some(1)
                        && matches!(unwrap(&bb.right), Expr::Path(p)
                            if p.path.segments.len() == 1
                                && p.path.segments[0].ident == counter)
                }
                _ => false,
            };
            if shl_counter && c > 0 {
                // Smallest i with 2^i >= C (Ge/Eq) or > C (Gt).
                let mut top = 0i128;
                while (1i128 << top) < c
                    || (matches!(b.op, BinOp::Gt(_)) && (1i128 << top) == c)
                {
                    top += 1;
                    if top > 127 {
                        return None;
                    }
                }
                return usize::try_from((top - init + 2).max(0)).ok();
            }
            // `i >= C`.
            if matches!(unwrap(&b.left), Expr::Path(p)
                if p.path.segments.len() == 1
                    && p.path.segments[0].ident == counter)
            {
                let top = if matches!(b.op, BinOp::Gt(_)) { c + 1 } else { c };
                return usize::try_from((top - init + 2).max(0)).ok();
            }
        }
        None
    }

    fn cmp_bound(
        &self,
        b: &syn::ExprBinary,
        body: &syn::Block,
        env: &Env,
    ) -> Option<usize> {
        fn unwrap(mut e: &Expr) -> &Expr {
            loop {
                match e {
                    Expr::Cast(c) => e = &c.expr,
                    Expr::Paren(p) => e = &p.expr,
                    Expr::Group(g) => e = &g.expr,
                    _ => return e,
                }
            }
        }
        // `1 << i < max_size` / `1usize.wrapping_shl(i) < n`:
        // i counts doublings below a constant.
        let shl_var = |e: &Expr| -> Option<String> {
            match unwrap(e) {
                Expr::MethodCall(mc) if mc.method == "wrapping_shl" => {
                    if self.eval_const(&mc.receiver, env) != Some(1) {
                        return None;
                    }
                    match unwrap(mc.args.first()?) {
                        Expr::Path(p) if p.path.segments.len() == 1 => {
                            Some(p.path.segments[0].ident.to_string())
                        }
                        _ => None,
                    }
                }
                Expr::Binary(bb) if matches!(bb.op, BinOp::Shl(_)) => {
                    if self.eval_const(&bb.left, env) != Some(1) {
                        return None;
                    }
                    match unwrap(&bb.right) {
                        Expr::Path(p) if p.path.segments.len() == 1 => {
                            Some(p.path.segments[0].ident.to_string())
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        if matches!(b.op, BinOp::Lt(_) | BinOp::Le(_)) {
            if let (Some(var), Some(rhs)) =
                (shl_var(&b.left), self.eval_const(&b.right, env))
            {
                let init = env.const_locals.get(&var).copied().unwrap_or(0);
                if rhs <= 1 {
                    return Some(0);
                }
                // 2^i < rhs (or <= rhs) fails once i reaches
                // ceil(log2(rhs)) (+1 for <=); count from init.
                let bits = 128 - (rhs as u128).leading_zeros() as i128;
                let top = if matches!(b.op, BinOp::Le(_)) {
                    bits + 1
                } else {
                    bits
                };
                return usize::try_from((top - init).max(0)).ok();
            }
        }
        // `m.wrapping_shr(127) == 0` / `m >> 127 == 0` with a
        // doubling body: at most 127 + 2 iterations.
        if matches!(b.op, BinOp::Eq(_))
            && self.eval_const(&b.right, env) == Some(0)
        {
            let shr_var = match unwrap(&b.left) {
                Expr::MethodCall(mc) if mc.method == "wrapping_shr" => {
                    match unwrap(&mc.receiver) {
                        Expr::Path(p) if p.path.segments.len() == 1 => mc
                            .args
                            .first()
                            .and_then(|a| self.eval_const(a, env))
                            .map(|c| (p.path.segments[0].ident.to_string(), c)),
                        _ => None,
                    }
                }
                Expr::Binary(bb) if matches!(bb.op, BinOp::Shr(_)) => {
                    match unwrap(&bb.left) {
                        Expr::Path(p) if p.path.segments.len() == 1 => self
                            .eval_const(&bb.right, env)
                            .map(|c| (p.path.segments[0].ident.to_string(), c)),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some((var, c)) = shr_var {
                if c >= 0 && self.body_doubles(body, &var, env) {
                    return usize::try_from(c + 2).ok();
                }
            }
        }
        // Identify (var, offset, op, const) with var on the left:
        // `var + c < rhs`, `var - c < rhs`, plain `var < rhs`,
        // or flipped `rhs > var`.
        let var_offset = |e: &Expr| -> Option<(String, i128)> {
            match unwrap(e) {
                Expr::Path(p) if p.path.segments.len() == 1 => {
                    Some((p.path.segments[0].ident.to_string(), 0))
                }
                Expr::Binary(bb) if matches!(bb.op, BinOp::Add(_)) => {
                    if let Expr::Path(p) = unwrap(&bb.left) {
                        if p.path.segments.len() == 1 {
                            let c = self.eval_const(&bb.right, env).or_else(|| {
                                // var + other where other is an
                                // unsigned local (>= 0): offset 0
                                // is a sound lower offset.
                                match unwrap(&bb.right) {
                                    Expr::Path(q) if q.path.segments.len() == 1 => {
                                        let n = q.path.segments[0].ident.to_string();
                                        match env.locals.get(&n) {
                                            Some(l) if !l.ty.is_signed() => Some(0),
                                            _ => None,
                                        }
                                    }
                                    _ => None,
                                }
                            })?;
                            return Some((p.path.segments[0].ident.to_string(), c));
                        }
                    }
                    None
                }
                Expr::Binary(bb) if matches!(bb.op, BinOp::Sub(_)) => {
                    if let Expr::Path(p) = unwrap(&bb.left) {
                        if p.path.segments.len() == 1 {
                            let c = self.eval_const(&bb.right, env)?;
                            return Some((p.path.segments[0].ident.to_string(), -c));
                        }
                    }
                    None
                }
                _ => None,
            }
        };
        let flip = |op: BinOp| -> Option<BinOp> {
            match op {
                BinOp::Lt(_) => Some(BinOp::Gt(Default::default())),
                BinOp::Le(_) => Some(BinOp::Ge(Default::default())),
                BinOp::Gt(_) => Some(BinOp::Lt(Default::default())),
                BinOp::Ge(_) => Some(BinOp::Le(Default::default())),
                BinOp::Ne(_) => Some(BinOp::Ne(Default::default())),
                BinOp::Eq(_) => Some(BinOp::Eq(Default::default())),
                _ => None,
            }
        };
        let (var, offset, op, rhs) =
            if let (Some((v, o)), Some(r)) =
                (var_offset(&b.left), self.eval_const(&b.right, env))
            {
                (v, o, b.op, r)
            } else if let (Some((v, o)), Some(r)) =
                (var_offset(&b.right), self.eval_const(&b.left, env))
            {
                (v, o, flip(b.op)?, r)
            } else {
                // var < other_var with an early-return upper
                // bound on other_var (`while k < i` after
                // `if i > 64 { return }`).
                let (v, o) = var_offset(&b.left)?;
                let other = match unwrap(&b.right) {
                    Expr::Path(p) if p.path.segments.len() == 1 => {
                        p.path.segments[0].ident.to_string()
                    }
                    _ => return None,
                };
                let ub = env.upper_bounds.get(&other).copied()?;
                (v, o, b.op, ub)
            };
        let init = env
            .const_locals
            .get(&var)
            .copied()
            .map(|v| v + offset);
        let unsigned = env
            .locals
            .get(&var)
            .map(|l| !l.ty.is_signed())
            .unwrap_or(false);
        let upper = env.upper_bounds.get(&var).copied().map(|v| v + offset);
        // Halving body over an unsigned variable: value < 2^w
        // and at least halves per iteration, so w + 2 iterations
        // always suffice regardless of init (`span >= 1` with
        // `span >>= 1`, `v != 0` CSD recoding).
        if matches!(op, BinOp::Gt(_) | BinOp::Ge(_) | BinOp::Ne(_))
            && rhs >= 0
            && unsigned
            && self.body_halves(body, &var, env)
        {
            let w = env.locals.get(&var).map(|l| l.ty.width()).unwrap_or(32);
            let mut best = w as usize + 2;
            // Tighter: bit-length of a known init / upper
            // bound (`span` after the up-sweep is <= 2*N).
            for cand in [init, upper].into_iter().flatten() {
                if cand > 0 {
                    let bits =
                        128 - (cand as u128).leading_zeros() as usize;
                    best = best.min(bits + 2);
                }
            }
            return Some(best);
        }
        // Doubling body: `sig < 2^MAN` with `sig <<= 1`
        // finishes within bit-length(rhs) + 2 iterations.
        if matches!(op, BinOp::Lt(_) | BinOp::Le(_))
            && rhs > 0
            && unsigned
            && offset == 0
            && self.body_doubles(body, &var, env)
        {
            if let Some(i) = init {
                if i > 0 {
                    // Smallest k with i*2^k >= rhs (Lt) / > rhs
                    // (Le); one extra iteration of slack.
                    let mut k = 0usize;
                    let mut v = i;
                    while v < rhs
                        || (matches!(op, BinOp::Le(_)) && v == rhs)
                    {
                        v = v.saturating_mul(2);
                        k += 1;
                        if k > 130 {
                            break;
                        }
                    }
                    return Some(k + 1);
                }
            }
            let bits = 128 - (rhs as u128).leading_zeros() as usize;
            return Some(bits + 1);
        }
        let bound: i128 = match op {
            BinOp::Lt(_) => match init {
                Some(i) => rhs - i,
                None if unsigned => rhs - offset.max(0),
                None => return None,
            },
            BinOp::Le(_) => match init {
                Some(i) => rhs - i + 1,
                None if unsigned => rhs - offset.max(0) + 1,
                None => return None,
            },
            BinOp::Gt(_) => match init.or(upper) {
                Some(i) => {
                    if self.body_halves(body, &var, env) && rhs >= 0 && i > rhs {
                        return Some((128 - (i as u128).leading_zeros() as usize) + 2);
                    }
                    i - rhs
                }
                None => return None,
            },
            BinOp::Ge(_) => match init.or(upper) {
                Some(i) => i - rhs + 1,
                None => return None,
            },
            BinOp::Ne(_) => {
                let i = init?;
                if rhs == 0 && i > 0 && self.body_halves(body, &var, env) {
                    return Some((128 - (i as u128).leading_zeros() as usize) + 2);
                }
                (rhs - i).abs()
            }
            _ => return None,
        };
        usize::try_from(bound.max(0)).ok()
    }


    /// Every assignment to `var` at least doubles it
    /// (`sig = sig.wrapping_shl(1)`, `sig <<= 1`, `sig *= 2`):
    /// a `var < C` loop then finishes within bit-length(C) + 2
    /// iterations for any nonzero start (the subnormal
    /// normalize shape; a zero start never terminates in CL
    /// either and is outside the subset discipline).
    fn body_doubles(&self, body: &syn::Block, var: &str, env: &Env) -> bool {
        fn contains(e: &Expr, var: &str) -> bool {
            match e {
                Expr::Path(p) => {
                    p.path.segments.len() == 1 && p.path.segments[0].ident == var
                }
                Expr::Binary(b) => contains(&b.left, var) || contains(&b.right, var),
                Expr::Unary(u) => contains(&u.expr, var),
                Expr::Cast(c) => contains(&c.expr, var),
                Expr::Paren(p) => contains(&p.expr, var),
                Expr::Group(g) => contains(&g.expr, var),
                Expr::MethodCall(mc) => {
                    contains(&mc.receiver, var)
                        || mc.args.iter().any(|a| contains(a, var))
                }
                _ => false,
            }
        }
        fn is_doubling(e: &Expr, var: &str, em: &Emitter, env: &Env) -> bool {
            match e {
                Expr::Binary(b) if matches!(b.op, BinOp::Shl(_)) => {
                    contains(&b.left, var)
                        && em.eval_const(&b.right, env).map(|c| c >= 1).unwrap_or(false)
                }
                Expr::Binary(b) if matches!(b.op, BinOp::Mul(_)) => {
                    (contains(&b.left, var)
                        && em.eval_const(&b.right, env).map(|c| c >= 2).unwrap_or(false))
                        || (contains(&b.right, var)
                            && em.eval_const(&b.left, env).map(|c| c >= 2).unwrap_or(false))
                }
                Expr::MethodCall(mc)
                    if mc.method == "wrapping_shl" || mc.method == "wrapping_mul" =>
                {
                    contains(&mc.receiver, var)
                        && mc
                            .args
                            .first()
                            .and_then(|a| em.eval_const(a, env))
                            .map(|c| c >= 1)
                            .unwrap_or(false)
                }
                Expr::Paren(p) => is_doubling(&p.expr, var, em, env),
                Expr::Group(g) => is_doubling(&g.expr, var, em, env),
                Expr::Cast(c) => is_doubling(&c.expr, var, em, env),
                _ => false,
            }
        }
        let mut assigns: Vec<bool> = Vec::new();
        fn scan_block(
            block: &syn::Block,
            var: &str,
            em: &Emitter,
            env: &Env,
            assigns: &mut Vec<bool>,
        ) {
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Local(l) => {
                        if let Some(init) = &l.init {
                            scan_expr(&init.expr, var, em, env, assigns);
                        }
                    }
                    Stmt::Expr(e, _) => scan_expr(e, var, em, env, assigns),
                    _ => {}
                }
            }
        }
        fn scan_expr(
            e: &Expr,
            var: &str,
            em: &Emitter,
            env: &Env,
            assigns: &mut Vec<bool>,
        ) {
            match e {
                Expr::Assign(a) => {
                    if let Expr::Path(p) = &*a.left {
                        if p.path.segments.len() == 1
                            && p.path.segments[0].ident == var
                        {
                            assigns.push(is_doubling(&a.right, var, em, env));
                        }
                    }
                    scan_expr(&a.right, var, em, env, assigns);
                }
                Expr::Binary(b) => {
                    let compound = matches!(
                        b.op,
                        BinOp::AddAssign(_)
                            | BinOp::SubAssign(_)
                            | BinOp::MulAssign(_)
                            | BinOp::DivAssign(_)
                            | BinOp::RemAssign(_)
                            | BinOp::BitAndAssign(_)
                            | BinOp::BitOrAssign(_)
                            | BinOp::BitXorAssign(_)
                            | BinOp::ShlAssign(_)
                            | BinOp::ShrAssign(_)
                    );
                    if compound {
                        if let Expr::Path(p) = &*b.left {
                            if p.path.segments.len() == 1
                                && p.path.segments[0].ident == var
                            {
                                let ok = match b.op {
                                    BinOp::ShlAssign(_) => em
                                        .eval_const(&b.right, env)
                                        .map(|c| c >= 1)
                                        .unwrap_or(false),
                                    BinOp::MulAssign(_) => em
                                        .eval_const(&b.right, env)
                                        .map(|c| c >= 2)
                                        .unwrap_or(false),
                                    _ => false,
                                };
                                assigns.push(ok);
                            }
                        }
                    }
                    scan_expr(&b.left, var, em, env, assigns);
                    scan_expr(&b.right, var, em, env, assigns);
                }
                Expr::If(i) => {
                    scan_block(&i.then_branch, var, em, env, assigns);
                    if let Some((_, els)) = &i.else_branch {
                        scan_expr(els, var, em, env, assigns);
                    }
                }
                Expr::Block(b) => scan_block(&b.block, var, em, env, assigns),
                Expr::While(w) => scan_block(&w.body, var, em, env, assigns),
                Expr::ForLoop(f) => scan_block(&f.body, var, em, env, assigns),
                Expr::Match(m) => {
                    for arm in &m.arms {
                        scan_expr(&arm.body, var, em, env, assigns);
                    }
                }
                _ => {}
            }
        }
        scan_block(body, var, self, env, &mut assigns);
        !assigns.is_empty() && assigns.iter().all(|a| *a)
    }

    /// Does every assignment to `var` in the loop body at
    /// least halve it (`var >>= 1`, `var = var >> 1`,
    /// `var = next` where `next` destructures a helper call
    /// whose corresponding return element shifts its argument
    /// right)? Then a `var != 0` / `var > c` loop from a
    /// constant init finishes within bit-length + 2 iterations
    /// (the CSD recoding shape: `v = (v +/- 1) >> 1`).
    fn body_halves(&self, body: &syn::Block, var: &str, env: &Env) -> bool {
        fn expr_contains_var(e: &Expr, var: &str) -> bool {
            match e {
                Expr::Path(p) => {
                    p.path.segments.len() == 1
                        && p.path.segments[0].ident == var
                }
                Expr::Binary(b) => {
                    expr_contains_var(&b.left, var) || expr_contains_var(&b.right, var)
                }
                Expr::Unary(u) => expr_contains_var(&u.expr, var),
                Expr::Cast(c) => expr_contains_var(&c.expr, var),
                Expr::Paren(p) => expr_contains_var(&p.expr, var),
                Expr::Group(g) => expr_contains_var(&g.expr, var),
                Expr::MethodCall(mc) => {
                    expr_contains_var(&mc.receiver, var)
                        || mc.args.iter().any(|a| expr_contains_var(a, var))
                }
                Expr::Call(c) => c.args.iter().any(|a| expr_contains_var(a, var)),
                _ => false,
            }
        }
        fn is_halving(e: &Expr, var: &str, em: &Emitter, env: &Env) -> bool {
            match e {
                Expr::Binary(b) if matches!(b.op, BinOp::Shr(_)) => {
                    expr_contains_var(&b.left, var)
                        && em.eval_const(&b.right, env).map(|c| c >= 1).unwrap_or(false)
                }
                Expr::Binary(b) if matches!(b.op, BinOp::Div(_)) => {
                    expr_contains_var(&b.left, var)
                        && em.eval_const(&b.right, env).map(|c| c >= 2).unwrap_or(false)
                }
                Expr::MethodCall(mc)
                    if mc.method == "wrapping_shr" || mc.method == "wrapping_div" =>
                {
                    expr_contains_var(&mc.receiver, var)
                }
                Expr::Paren(p) => is_halving(&p.expr, var, em, env),
                Expr::Group(g) => is_halving(&g.expr, var, em, env),
                Expr::Cast(c) => is_halving(&c.expr, var, em, env),
                _ => false,
            }
        }
        // Collect assignments to var and destructure sources.
        let mut assigns: Vec<Option<Expr>> = Vec::new(); // None = compound halving
        let mut destructure: Vec<(String, Expr, usize)> = Vec::new();
        fn scan_block(
            block: &syn::Block,
            var: &str,
            assigns: &mut Vec<Option<Expr>>,
            destructure: &mut Vec<(String, Expr, usize)>,
        ) {
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Local(l) => {
                        if let Some(init) = &l.init {
                            if let Pat::Tuple(t) = &l.pat {
                                for (idx, pat) in t.elems.iter().enumerate() {
                                    if let Pat::Ident(id) = pat {
                                        destructure.push((
                                            id.ident.to_string(),
                                            (*init.expr).clone(),
                                            idx,
                                        ));
                                    }
                                }
                            }
                            scan_expr(&init.expr, var, assigns, destructure);
                        }
                    }
                    Stmt::Expr(e, _) => scan_expr(e, var, assigns, destructure),
                    _ => {}
                }
            }
        }
        fn scan_expr(
            e: &Expr,
            var: &str,
            assigns: &mut Vec<Option<Expr>>,
            destructure: &mut Vec<(String, Expr, usize)>,
        ) {
            match e {
                Expr::Assign(a) => {
                    if let Expr::Path(p) = &*a.left {
                        if p.path.segments.len() == 1
                            && p.path.segments[0].ident == var
                        {
                            assigns.push(Some((*a.right).clone()));
                        }
                    }
                    scan_expr(&a.right, var, assigns, destructure);
                }
                Expr::Binary(b) => {
                    let compound = matches!(
                        b.op,
                        BinOp::AddAssign(_)
                            | BinOp::SubAssign(_)
                            | BinOp::MulAssign(_)
                            | BinOp::DivAssign(_)
                            | BinOp::RemAssign(_)
                            | BinOp::BitAndAssign(_)
                            | BinOp::BitOrAssign(_)
                            | BinOp::BitXorAssign(_)
                            | BinOp::ShlAssign(_)
                            | BinOp::ShrAssign(_)
                    );
                    if compound {
                        if let Expr::Path(p) = &*b.left {
                            if p.path.segments.len() == 1
                                && p.path.segments[0].ident == var
                            {
                                if matches!(b.op, BinOp::ShrAssign(_) | BinOp::DivAssign(_)) {
                                    assigns.push(None);
                                } else {
                                    assigns.push(Some(Expr::Path(syn::ExprPath {
                                        attrs: vec![],
                                        qself: None,
                                        path: syn::parse_str("__not_halving").unwrap(),
                                    })));
                                }
                            }
                        }
                    }
                    scan_expr(&b.left, var, assigns, destructure);
                    scan_expr(&b.right, var, assigns, destructure);
                }
                Expr::If(i) => {
                    scan_block(&i.then_branch, var, assigns, destructure);
                    if let Some((_, els)) = &i.else_branch {
                        scan_expr(els, var, assigns, destructure);
                    }
                }
                Expr::Block(b) => scan_block(&b.block, var, assigns, destructure),
                Expr::While(w) => scan_block(&w.body, var, assigns, destructure),
                Expr::ForLoop(f) => scan_block(&f.body, var, assigns, destructure),
                Expr::Match(m) => {
                    for arm in &m.arms {
                        scan_expr(&arm.body, var, assigns, destructure);
                    }
                }
                _ => {}
            }
        }
        scan_block(body, var, &mut assigns, &mut destructure);
        if assigns.is_empty() {
            return false;
        }
        assigns.iter().all(|a| match a {
            None => true,
            Some(e) => {
                if is_halving(e, var, self, env) {
                    return true;
                }
                // var = next, next destructured from helper(var)
                if let Expr::Path(p) = e {
                    if p.path.segments.len() == 1 {
                        let name = p.path.segments[0].ident.to_string();
                        for (dname, src, idx) in &destructure {
                            if *dname == name {
                                if let Expr::Call(c) = src {
                                    if c.args.iter().any(|a| expr_contains_var(a, var)) {
                                        if let Expr::Path(fp) = &*c.func {
                                            let qual = fp
                                                .path
                                                .segments
                                                .iter()
                                                .map(|s| s.ident.to_string())
                                                .collect::<Vec<_>>()
                                                .join("::");
                                            if let Some(f) = self.world.find_fn_in(&qual, &env.body_id) {
                                                return self.helper_elem_halves(f, *idx);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                false
            }
        })
    }

    /// Every return expression of helper `f` has tuple element
    /// `idx` in halving form (shift/divide of an expression
    /// mentioning some parameter).
    fn helper_elem_halves(&self, f: &FnDef, idx: usize) -> bool {
        fn collect_returns(block: &syn::Block, out: &mut Vec<Expr>) {
            for (idx, stmt) in block.stmts.iter().enumerate() {
                let is_last = idx + 1 == block.stmts.len();
                match stmt {
                    Stmt::Expr(Expr::Return(r), _) => {
                        if let Some(e) = &r.expr {
                            out.push((**e).clone());
                        }
                    }
                    Stmt::Expr(Expr::If(i), _) => {
                        collect_returns(&i.then_branch, out);
                        if let Some((_, els)) = &i.else_branch {
                            match &**els {
                                Expr::Block(b) => collect_returns(&b.block, out),
                                Expr::If(inner) => {
                                    let wrap = syn::Block {
                                        brace_token: Default::default(),
                                        stmts: vec![Stmt::Expr(
                                            Expr::If(inner.clone()),
                                            None,
                                        )],
                                    };
                                    collect_returns(&wrap, out);
                                }
                                other => out.push(other.clone()),
                            }
                        }
                    }
                    Stmt::Expr(Expr::Block(b), _) => collect_returns(&b.block, out),
                    // Trailing value of a branch block.
                    Stmt::Expr(e, None) if is_last => out.push(e.clone()),
                    _ => {}
                }
            }
        }
        let mut rets = Vec::new();
        collect_returns(&f.block, &mut rets);
        if let Some(Stmt::Expr(e, None)) = f.block.stmts.last() {
            // Trailing value, unless it is itself a return/if
            // already collected.
            if !matches!(e, Expr::Return(_) | Expr::If(_)) {
                rets.push(e.clone());
            }
        }
        if rets.is_empty() {
            return false;
        }
        rets.iter().all(|r| {
            let elem = match r {
                Expr::Tuple(t) => t.elems.iter().nth(idx),
                _ => None,
            };
            match elem {
                Some(Expr::Binary(b)) => {
                    matches!(b.op, BinOp::Shr(_) | BinOp::Div(_))
                }
                _ => false,
            }
        })
    }

    fn lower_for(&mut self, fl: &syn::ExprForLoop, env: &mut Env) -> Result<(), EmitError> {
        if let Expr::Range(r) = &*fl.expr {
            let start = match &r.start {
                Some(s) => self
                    .eval_const(s, env)
                    .ok_or_else(|| EmitError("for range start not constant".into()))?,
                None => 0,
            };
            let (end, inclusive) = match &r.end {
                Some(e) => {
                    let v = self.eval_const(e, env).ok_or_else(|| {
                        EmitError(
                            "for range end is not constant (data-dependent bound is a named P1 hole unless over batch drain/len)"
                                .into(),
                        )
                    })?;
                    (v, matches!(r.limits, syn::RangeLimits::Closed(_)))
                }
                None => return err("open-ended for range in synth action"),
            };
            let count = if inclusive {
                end - start + 1
            } else {
                end - start
            };
            if count < 0 || count > 4096 {
                return err("for range unroll bound out of range");
            }
            let brk = self.flag("brk");
            let cont = self.flag("cont");
            env.loop_flags.push((brk.clone(), cont.clone()));
            let plain = Self::plain_loop_body(&fl.body);
            for i in 0..count {
                if !plain {
                    self.line(format!("{cont} = 1'b0;"));
                }
                if !plain {
                    self.line(format!("if (!{brk}) begin"));
                    self.indent += 1;
                    env.push_const_scope();
                }
                let saved = env.locals.clone();
                let v = Value::new(int_literal(start + i, 32), Ty::Usize);
                self.bind_pattern(&fl.pat, &v, env)?;
                if let Pat::Ident(id) = &*fl.pat {
                    let name = id.ident.to_string();
                    env.const_locals.insert(name.clone(), start + i);
                    if plain {
                        env.const_sound.insert(name);
                    }
                }
                self.lower_block_stmts(&fl.body, env)?;
                env.locals = saved;
                if !plain {
                    env.pop_const_scope();
                    self.indent -= 1;
                    self.line("end");
                }
            }
            env.loop_flags.pop();
            self.shape("for-range-unroll");
            return Ok(());
        }
        if let Expr::MethodCall(mc) = &*fl.expr {
            let method = mc.method.to_string();
            if matches!(method.as_str(), "drain" | "as_slice" | "iter") {
                if let Some((field_name, idx_expr)) = receiver_field(&mc.receiver, env) {
                    if let Some(field) = self.field_clone(&field_name) {
                        if field.is_batch() {
                            let idx = match idx_expr {
                                Some(e) => {
                                    let v = self.lower_expr(&e, env, Some(&Ty::Usize))?;
                                    Some(self.coerce(v, &Ty::Usize)?)
                                }
                                None => match &*mc.receiver {
                                    Expr::Path(p) if p.path.segments.len() == 1 => {
                                        match env.aliases.get(
                                            &p.path.segments[0].ident.to_string(),
                                        ) {
                                            Some(Alias::Field(_, Some(v))) => {
                                                Some(v.clone())
                                            }
                                            _ => None,
                                        }
                                    }
                                    _ => None,
                                },
                            };
                            let view = self.batch_op(&field, idx, &method, &[], env)?;
                            return self.lower_for_view(view, fl, env, None);
                        }
                    }
                }
            }
            if method == "iter" || method == "into_iter" {
                let base = self.lower_expr(&mc.receiver, env, None)?;
                if let Ty::Array(elem, len) = &base.ty {
                    let (elem, len) = ((**elem).clone(), *len);
                    let base = self.materialize(base);
                    return self.lower_for_array(&base, &elem, len, fl, env);
                }
                if matches!(base.ty, Ty::Slice(..)) && method == "iter" {
                    let view = Value::new(
                        base.expr.clone(),
                        match &base.ty {
                            Ty::Slice(e, cap) => Ty::Iter(e.clone(), *cap),
                            _ => unreachable!(),
                        },
                    );
                    return self.lower_for_view(view, fl, env, None);
                }
            }
        }
        // Drain/Iter/Slice value (local or temporary). A local
        // Drain/Iter is consumed by the loop, including the
        // partially-consumed state after `break`.
        let consume_place = {
            let inner = match &*fl.expr {
                Expr::Reference(r) => &*r.expr,
                other => other,
            };
            match inner {
                Expr::Path(_) => match self.place_ty(inner, env) {
                    Some(Ty::Drain(..) | Ty::Iter(..)) => Some(inner.clone()),
                    _ => None,
                },
                _ => None,
            }
        };
        let base = self.lower_expr(&fl.expr, env, None)?;
        if matches!(base.ty, Ty::Drain(..) | Ty::Slice(..) | Ty::Iter(..)) {
            return self.lower_for_view(base, fl, env, consume_place);
        }
        if let Ty::Array(elem, len) = &base.ty {
            let (elem, len) = ((**elem).clone(), *len);
            let base = self.materialize(base);
            return self.lower_for_array(&base, &elem, len, fl, env);
        }
        err(format!(
            "for loop over `{}` is a named P1 hole (range, batch drain/as_slice, or fixed array only)",
            fl.expr.to_token_stream()
        ))
    }

    fn lower_for_array(
        &mut self,
        base: &Value,
        elem: &Ty,
        len: usize,
        fl: &syn::ExprForLoop,
        env: &mut Env,
    ) -> Result<(), EmitError> {
        let brk = self.flag("brk");
        let cont = self.flag("cont");
        env.loop_flags.push((brk.clone(), cont.clone()));
        for i in 0..len {
            self.line(format!("{cont} = 1'b0;"));
            self.line(format!("if (!{brk}) begin"));
            self.indent += 1;
            env.push_const_scope();
            let saved = env.locals.clone();
            let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
            let sel = self.elem_select(&base.expr, &idx, elem, len);
            let v = Value::new(sel, elem.clone());
            let v = self.materialize(v);
            self.bind_pattern(&fl.pat, &v, env)?;
            self.lower_block_stmts(&fl.body, env)?;
            env.locals = saved;
            env.pop_const_scope();
            self.indent -= 1;
            self.line("end");
        }
        env.loop_flags.pop();
        self.shape("for-array-unroll");
        Ok(())
    }

    fn lower_for_view(
        &mut self,
        view: Value,
        fl: &syn::ExprForLoop,
        env: &mut Env,
        consume_place: Option<Expr>,
    ) -> Result<(), EmitError> {
        let (elem, cap) = match &view.ty {
            Ty::Drain(e, cap) | Ty::Slice(e, cap) | Ty::Iter(e, cap) => {
                ((**e).clone(), *cap)
            }
            _ => unreachable!(),
        };
        let view = self.materialize(view);
        let cw = Ty::count_width(cap);
        let snap_count = self.new_var(
            "snap_count",
            &Ty::Int {
                w: cw,
                signed: false,
            },
        );
        let count = self.view_count(&view, cap);
        self.line(format!("{snap_count} = {count};"));
        let snap_entries = self.view_entries(&view, &elem, cap);
        let consumed = self.new_var(
            "consumed",
            &Ty::Int {
                w: cw + 1,
                signed: false,
            },
        );
        let brk = self.flag("brk");
        let cont = self.flag("cont");
        env.loop_flags.push((brk.clone(), cont.clone()));
        for i in 0..cap {
            self.line(format!("{cont} = 1'b0;"));
            self.line(format!(
                "if (!{brk} && ({snap_count} > {})) begin",
                int_literal(i as i128, cw)
            ));
            self.indent += 1;
            env.push_const_scope();
            self.line(format!(
                "{consumed} = ({consumed} + {});",
                int_literal(1, cw + 1)
            ));
            let saved = env.locals.clone();
            let v = match &snap_entries {
                Some(sv) => {
                    let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                    let sel = self.elem_select(sv, &idx, &elem, cap);
                    Value::new(sel, elem.clone())
                }
                None => Value::new("1'b0", elem.clone()),
            };
            let v = self.materialize(v);
            self.bind_pattern(&fl.pat, &v, env)?;
            self.lower_block_stmts(&fl.body, env)?;
            env.locals = saved;
            env.pop_const_scope();
            self.indent -= 1;
            self.line("end");
        }
        env.loop_flags.pop();
        if let Some(place) = consume_place {
            // Write back the partially-consumed iterator.
            let remaining = self.temp(
                &Ty::Int {
                    w: cw,
                    signed: false,
                },
                None,
            );
            let snap_r = self.resize_value(&snap_count, cw, false, cw + 1);
            let diff = self.temp(
                &Ty::Int {
                    w: cw + 1,
                    signed: false,
                },
                Some(&format!("({snap_r} - {consumed})")),
            );
            let diff_r = self.resize_value(&diff.expr, cw + 1, false, cw);
            self.line(format!("{} = {diff_r};", remaining.expr));
            let updated = self.temp(&view.ty.clone(), None);
            match &snap_entries {
                Some(sv) => {
                    let w = elem.width();
                    let total = w * cap as u32;
                    let shift = self.temp(&Ty::Usize, None);
                    let consumed_r = self.resize_value(&consumed, cw + 1, false, 32);
                    self.line(format!(
                        "{} = ({consumed_r} * {});",
                        shift.expr,
                        int_literal(w as i128, 32)
                    ));
                    let shifted = self.temp(
                        &Ty::Array(Box::new(elem.clone()), cap),
                        Some(&format!("({sv} >> {})", shift.expr)),
                    );
                    let _ = total;
                    self.line(format!(
                        "{} = {{{}, {}}};",
                        updated.expr, remaining.expr, shifted.expr
                    ));
                }
                None => {
                    self.line(format!("{} = {};", updated.expr, remaining.expr));
                }
            }
            self.assign_place(&place, updated, env)?;
        }
        self.shape("for-batch-unroll");
        Ok(())
    }
}

// ============================ type inference ============================
//
// Lightweight result-type inference for let/match/if without an
// annotation or expected type. Covers the corpus shapes (const
// items with declared types, tuples, struct literals, casts,
// field reads, slot/caller method results); anything else returns
// None and the caller falls back to unit / a named error at the
// use site. This is inference for lowering only — rustc remains
// the type checker of record.

impl<'w> Emitter<'w> {
    pub fn infer_block_ty(&self, block: &syn::Block, env: &Env) -> Option<Ty> {
        // Bind let-pattern locals from inferred initializer
        // types first: an else block `{ let (e, m, ..) = f(..);
        // (e, m) }` otherwise infers nothing and the if-join
        // falls back to the literal branch's i32 tuple.
        let mut env2 = env.clone();
        fn bind(pat: &Pat, ty: &Ty, env: &mut Env) {
            match pat {
                Pat::Ident(id) => {
                    env.locals.insert(
                        id.ident.to_string(),
                        Local { sv: String::new(), ty: ty.clone() },
                    );
                }
                Pat::Tuple(t) => {
                    if let Ty::Tuple(es) = ty {
                        for (p, e) in t.elems.iter().zip(es.iter()) {
                            bind(p, e, env);
                        }
                    }
                }
                Pat::Type(pt) => bind(&pt.pat, ty, env),
                Pat::Paren(p) => bind(&p.pat, ty, env),
                Pat::Reference(r) => bind(&r.pat, ty, env),
                _ => {}
            }
        }
        for stmt in &block.stmts {
            if let Stmt::Local(l) = stmt {
                if let Some(init) = &l.init {
                    if let Some(ty) = self.infer_ty(&init.expr, &env2) {
                        bind(&l.pat, &ty, &mut env2);
                    }
                }
            }
        }
        match block.stmts.last() {
            Some(Stmt::Expr(e, None)) => self.infer_ty(e, &env2),
            _ => None,
        }
    }

    /// Result type of an adapter closure with its parameter
    /// bound to the item type (inference for lowering only).
    fn infer_closure_ty(&self, arg: &Expr, item: &Ty, env: &Env) -> Option<Ty> {
        let closure = match arg {
            Expr::Closure(c) => c,
            _ => return None,
        };
        let mut env2 = Env {
            locals: env.locals.clone(),
            aliases: env.aliases.clone(),
            const_locals: env.const_locals.clone(),
            const_sound: env.const_sound.clone(),
            cond_depth: env.cond_depth,
            const_stack: env.const_stack.clone(),
            upper_bounds: env.upper_bounds.clone(),
            return_var: env.return_var.clone(),
            return_const: None,
            inline_id: env.inline_id,
            done_flag: env.done_flag.clone(),
            loop_flags: env.loop_flags.clone(),
            body_id: env.body_id.clone(),
            action: env.action.clone(),
            family_idx: env.family_idx,
            assert_gate: env.assert_gate.clone(),
            subst: env.subst.clone(),
            self_type: env.self_type.clone(),
        };
        fn bind_infer(pat: &Pat, ty: &Ty, env: &mut Env) {
            match pat {
                Pat::Ident(id) => {
                    env.locals.insert(
                        id.ident.to_string(),
                        Local {
                            sv: String::new(),
                            ty: ty.clone(),
                        },
                    );
                }
                Pat::Tuple(t) => {
                    if let Ty::Tuple(elems) = ty {
                        for (p, e) in t.elems.iter().zip(elems.iter()) {
                            bind_infer(p, e, env);
                        }
                    }
                }
                Pat::Reference(r) => bind_infer(&r.pat, ty, env),
                Pat::Type(pt) => bind_infer(&pt.pat, ty, env),
                _ => {}
            }
        }
        if let Some(input) = closure.inputs.first() {
            bind_infer(input, item, &mut env2);
        }
        match &*closure.body {
            Expr::Block(b) => self.infer_block_ty(&b.block, &env2),
            body => self.infer_ty(body, &env2),
        }
    }

    /// Declared return type of a helper/associated fn, with the
    /// substitution seeded by the call turbofish and unified
    /// from inferred argument types. Without this, a value
    /// produced by a helper call inside an if/match/let with no
    /// annotation inferred as unit and its branch assignments
    /// were silently dropped (fp_round overflow-to-inf).
    fn infer_sig_ret(
        &self,
        sig: &syn::Signature,
        path: Option<&syn::Path>,
        args: &[Expr],
        env: &Env,
    ) -> Option<Ty> {
        let mut subst = env.subst.clone();
        for g in sig_generic_names(sig) {
            subst.types.remove(&g);
            subst.consts.remove(&g);
        }
        let seed = self.turbofish_seed(sig, path, env);
        subst.types.extend(seed.types);
        subst.consts.extend(seed.consts);
        let params: Vec<&Type> = sig
            .inputs
            .iter()
            .filter_map(|i| match i {
                syn::FnArg::Typed(t) => Some(&*t.ty),
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        for (pty, arg) in params.iter().zip(args.iter()) {
            if let Some(at) = self.infer_ty(arg, env) {
                unify_type(pty, &at, &mut subst, self);
            }
        }
        match &sig.output {
            syn::ReturnType::Default => Some(Ty::Unit),
            syn::ReturnType::Type(_, t) => self.resolver.resolve_type(t, &subst).ok(),
        }
    }

    pub fn infer_ty(&self, e: &Expr, env: &Env) -> Option<Ty> {
        match e {
            Expr::Lit(l) => match &l.lit {
                syn::Lit::Bool(_) => Some(Ty::Bool),
                syn::Lit::Int(i) => int_suffix(i).or(Some(Ty::Int {
                    w: 32,
                    signed: true,
                })),
                syn::Lit::Float(f) => Some(Ty::Float {
                    w: if f.suffix() == "f32" { 32 } else { 64 },
                }),
                _ => None,
            },
            Expr::Paren(p) => self.infer_ty(&p.expr, env),
            Expr::Group(g) => self.infer_ty(&g.expr, env),
            Expr::Reference(r) => self.infer_ty(&r.expr, env),
            Expr::Path(p) => {
                let segs: Vec<String> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                if matches!(segs.last().map(|s| s.as_str()), Some("ZERO") | Some("ONES"))
                    && segs.iter().any(|s| s == "Bits")
                {
                    return self
                        .resolver
                        .bits_width(&p.path, &env.subst)
                        .map(|w| Ty::Bits { w });
                }
                if segs.len() >= 2 {
                    if let Some((w, _)) = float_assoc_const(&segs, None) {
                        return Some(Ty::Float { w });
                    }
                    let type_name = if segs[segs.len() - 2] == "Self" {
                        env.self_type.clone().unwrap_or_default()
                    } else {
                        segs[segs.len() - 2].clone()
                    };
                    if let Some((ty, _)) = self.world.consts.get(&format!(
                        "{type_name}::{}",
                        segs.last().cloned().unwrap_or_default()
                    ))
                    {
                        // `Self` declared type resolves to the
                        // owning type.
                        if let Type::Path(tp) = ty {
                            if tp.path.is_ident("Self") {
                                let owner = if segs[segs.len() - 2] == "Self" {
                                    env.self_type.clone().unwrap_or_default()
                                } else {
                                    segs[segs.len() - 2].clone()
                                };
                                let t: Type = syn::parse_str(&owner).ok()?;
                                return self.resolver.resolve_type(&t, &env.subst).ok();
                            }
                        }
                        return self.resolver.resolve_type(ty, &env.subst).ok();
                    }
                }
                if segs.len() == 1 {
                    let name = &segs[0];
                    if let Some(local) = env.locals.get(name) {
                        return Some(local.ty.clone());
                    }
                    if let Some((ty, _)) = self.world.consts.get(name) {
                        return self.resolver.resolve_type(ty, &env.subst).ok();
                    }
                    if env.subst.consts.contains_key(name) {
                        return Some(Ty::Usize);
                    }
                }
                None
            }
            Expr::Tuple(t) => {
                let mut es = Vec::new();
                for e in &t.elems {
                    es.push(self.infer_ty(e, env)?);
                }
                Some(Ty::Tuple(es))
            }
            Expr::Struct(s) => {
                let name = path_last(&s.path);
                let ty: Type = syn::parse_str(&name).ok()?;
                // Generic parameters bind from field values, not
                // from same-named caller subst entries:
                // `PacketBeat { payload: self.chunks, .. }` is
                // PacketBeat<[Option<T>; N], P> inside PackCL<T,P>.
                if let Some(sd) = self.world.structs.get(&name) {
                    let (type_params, const_params) =
                        crate::parse::generic_params(&sd.generics);
                    if !type_params.is_empty() || !const_params.is_empty() {
                        let mut subst = env.subst.clone();
                        for tp in &type_params {
                            subst.types.remove(tp);
                        }
                        for cp in &const_params {
                            subst.consts.remove(cp);
                        }
                        for fd in &sd.fields {
                            if let Some(fv) = s.fields.iter().find(|f| {
                                matches!(&f.member, syn::Member::Named(id) if id.to_string() == fd.name)
                            }) {
                                if let Some(ft) = self.infer_ty(&fv.expr, env) {
                                    unify_type(&fd.ty, &ft, &mut subst, self);
                                }
                            }
                        }
                        if let Ok(t) = self.resolver.resolve_type(&ty, &subst) {
                            return Some(t);
                        }
                    }
                }
                self.resolver.resolve_type(&ty, &env.subst).ok()
            }
            Expr::Cast(c) => self.resolver.resolve_type(&c.ty, &env.subst).ok(),
            Expr::Unary(u) => match u.op {
                UnOp::Not(_) => match self.infer_ty(&u.expr, env) {
                    Some(Ty::Bool) => Some(Ty::Bool),
                    other => other,
                },
                _ => self.infer_ty(&u.expr, env),
            },
            Expr::Binary(b) => match b.op {
                BinOp::Eq(_)
                | BinOp::Ne(_)
                | BinOp::Lt(_)
                | BinOp::Le(_)
                | BinOp::Gt(_)
                | BinOp::Ge(_)
                | BinOp::And(_)
                | BinOp::Or(_) => Some(Ty::Bool),
                _ => self
                    .infer_ty(&b.left, env)
                    .or_else(|| self.infer_ty(&b.right, env)),
            },
            Expr::Field(f) => {
                let member = match &f.member {
                    syn::Member::Named(id) => id.to_string(),
                    syn::Member::Unnamed(i) => i.index.to_string(),
                };
                if let Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") {
                        if let Some(field) = self.model.field(&member) {
                            return match &field.shape {
                                Shape::State { ty, .. } => Some(match ty {
                                    Ty::Poison(e) => (**e).clone(),
                                    t => t.clone(),
                                }),
                                Shape::Plain { ty, .. } => Some(ty.clone()),
                                // Bare batch/next (array) value:
                                // per-element snapshots (P5).
                                Shape::Batch { .. } | Shape::Next { .. } => {
                                    Some(field_full_ty(field))
                                }
                                _ => None,
                            };
                        }
                        return None;
                    }
                }
                let base = self.infer_ty(&f.base, env)?;
                if let Ok(idx) = member.parse::<usize>() {
                    base.tuple_slice(idx).map(|(_, t)| t)
                } else {
                    base.field_slice(&member).map(|(_, t)| t)
                }
            }
            Expr::Index(ix) => {
                if let Some((member, _)) = receiver_field(&ix.expr, env) {
                    if let Some(field) = self.model.field(&member) {
                        // State/plain array field: apply one
                        // index step per nesting level
                        // (`self.lanes[i][a]`, `self.lane_valid[a]`).
                        if let Shape::State { ty, .. } | Shape::Plain { ty, .. } =
                            &field.shape
                        {
                            let mut steps = 1usize;
                            let mut base = &*ix.expr;
                            while let Expr::Index(inner) = base {
                                steps += 1;
                                base = &inner.expr;
                            }
                            let mut t = ty.clone();
                            for _ in 0..steps {
                                t = match t {
                                    Ty::Array(elem, _) => match *elem {
                                        Ty::Poison(inner) => *inner,
                                        other => other,
                                    },
                                    _ => return None,
                                };
                            }
                            return Some(t);
                        }
                        return match &field.shape {
                            // Bare batch-array element snapshot
                            // (P5); batches[i][j] entry read and
                            // single-batch entry read are elem.
                            Shape::Batch { elem, cap, single, .. }
                                if !single
                                    && !matches!(&*ix.expr, Expr::Index(_)) =>
                            {
                                Some(Ty::Batch(
                                    Box::new(elem.clone()),
                                    *cap,
                                ))
                            }
                            Shape::Pending { elem, .. }
                            | Shape::Batch { elem, .. }
                            | Shape::Next { elem, .. } => Some(elem.clone()),
                            _ => None,
                        };
                    }
                }
                match self.infer_ty(&ix.expr, env) {
                    Some(Ty::Array(elem, _)) => Some(match *elem {
                        Ty::Poison(inner) => *inner,
                        other => other,
                    }),
                    Some(
                        Ty::Slice(elem, _)
                        | Ty::Drain(elem, _)
                        | Ty::Iter(elem, _)
                        | Ty::Batch(elem, _),
                    ) => Some(*elem),
                    _ => None,
                }
            }
            Expr::Array(a) => {
                let elem = a.elems.first().and_then(|e| self.infer_ty(e, env))?;
                Some(Ty::Array(Box::new(elem), a.elems.len()))
            }
            Expr::Repeat(r) => {
                let elem = self.infer_ty(&r.expr, env)?;
                let len = self.resolver.const_eval(&r.len, &env.subst)? as usize;
                Some(Ty::Array(Box::new(elem), len))
            }
            Expr::If(i) => {
                let then_ty = self.infer_block_ty(&i.then_branch, env);
                let else_ty = i
                    .else_branch
                    .as_ref()
                    .and_then(|(_, e)| self.infer_ty(e, env));
                // Branch types join: an unsuffixed literal branch
                // (`if c { 0 } else { v }`, `(0, 0)` vs `(e, m)`)
                // takes the other branch's type in Rust; taking
                // the literal branch's i32 default truncated the
                // u128 mantissa in fp_addmul's `(ea, ma)` select.
                match (then_ty, else_ty) {
                    (Some(a), Some(b)) => Some(join_ty(&a, &b)),
                    (then_ty, else_ty) => then_ty.or(else_ty),
                }
            }
            Expr::Match(m) => m
                .arms
                .iter()
                .filter_map(|a| self.infer_ty(&a.body, env))
                .reduce(|a, b| join_ty(&a, &b)),
            Expr::Block(b) => self.infer_block_ty(&b.block, env),
            Expr::Call(c) => {
                if let Expr::Path(p) = &*c.func {
                    if p.path.is_ident("Some") {
                        let arg = c.args.first()?;
                        return Some(Ty::Option(Box::new(self.infer_ty(arg, env)?)));
                    }
                    let segs: Vec<&syn::PathSegment> =
                        p.path.segments.iter().collect();
                    if segs.len() >= 2 {
                        let last = segs[segs.len() - 1].ident.to_string();
                        let prev = segs[segs.len() - 2];
                        let prev_name = prev.ident.to_string();
                        if (prev_name == "PendingBatch"
                            && matches!(last.as_str(), "new" | "default"))
                            || (prev_name == "Poison" && last == "uninit")
                        {
                            let mut path = syn::Path {
                                leading_colon: None,
                                segments: syn::punctuated::Punctuated::new(),
                            };
                            path.segments.push((*prev).clone());
                            return self
                                .resolver
                                .resolve_type(
                                    &Type::Path(syn::TypePath { qself: None, path }),
                                    &env.subst,
                                )
                                .ok();
                        }
                    }
                    let args: Vec<Expr> = c.args.iter().cloned().collect();
                    let last = segs.last().map(|s| s.ident.to_string()).unwrap_or_default();
                    // Bits::<N>::from_u64/zero/ones constructors.
                    if matches!(
                        last.as_str(),
                        "from_u64" | "from_u128" | "from_bool" | "zero" | "ones"
                    ) && segs.iter().any(|s| s.ident == "Bits")
                    {
                        return self
                            .resolver
                            .bits_width(&p.path, &env.subst)
                            .map(|w| Ty::Bits { w });
                    }
                    // Enum tuple variant (unique enum containing it).
                    {
                        let mut cands: Vec<String> = Vec::new();
                        if segs.len() >= 2 {
                            let ename = segs[segs.len() - 2].ident.to_string();
                            if self.world.enums.contains_key(&ename) {
                                cands.push(ename);
                            }
                        }
                        if cands.is_empty() {
                            for (ename, ed) in &self.world.enums {
                                if ed.variants.iter().any(|(n, _)| *n == last) {
                                    cands.push(ename.clone());
                                }
                            }
                        }
                        if cands.len() == 1 {
                            let ty: Type = syn::parse_str(&cands[0]).ok()?;
                            if let Ok(t) = self.resolver.resolve_type(&ty, &env.subst) {
                                return Some(t);
                            }
                        }
                    }
                    // Tuple struct construction.
                    if segs.len() == 1 && self.world.structs.contains_key(&last) {
                        let ty: Type = syn::parse_str(&last).ok()?;
                        if let Ok(t) = self.resolver.resolve_type(&ty, &env.subst) {
                            return Some(t);
                        }
                    }
                    // Associated helper Type::f / Self::f.
                    if segs.len() >= 2 {
                        let type_name = if segs[segs.len() - 2].ident == "Self" {
                            env.self_type.clone().unwrap_or_default()
                        } else {
                            segs[segs.len() - 2].ident.to_string()
                        };
                        if let Some(m) = self
                            .world
                            .methods_of(&type_name)
                            .into_iter()
                            .find(|m| m.name == last && matches!(m.kind, MethodKind::Plain))
                        {
                            return self.infer_sig_ret(&m.sig, Some(&p.path), &args, env);
                        }
                    }
                    // Free helper fn (incl. cross-module pure call).
                    let qual = segs
                        .iter()
                        .map(|s| s.ident.to_string())
                        .collect::<Vec<_>>()
                        .join("::");
                    if let Some(f) = self.world.find_fn_in(&qual, &env.body_id) {
                        return self.infer_sig_ret(&f.sig, Some(&p.path), &args, env);
                    }
                }
                None
            }
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                match method.as_str() {
                    "valid" | "consumed" | "is_some" | "is_none" | "is_empty" | "is_full"
                    | "is_init" | "rdy" | "is_nan" | "is_infinite" | "is_finite"
                    | "is_normal" | "is_sign_positive" | "is_sign_negative" => {
                        return Some(Ty::Bool)
                    }
                    "len" | "capacity" | "count" => return Some(Ty::Usize),
                    _ => {}
                }
                // collect::<Target>() infers the target; a bare
                // collect() infers nothing (annotation decides).
                if method == "collect" {
                    return mc.turbofish.as_ref().and_then(|tf| {
                        tf.args.iter().find_map(|a| match a {
                            syn::GenericArgument::Type(t)
                                if !matches!(t, Type::Infer(_)) =>
                            {
                                self.resolver
                                    .resolve_type(t, &env.subst)
                                    .ok()
                            }
                            _ => None,
                        })
                    });
                }
                // Poison state/plain field get/is_init
                // (`self.param_state.get()`, `self.mem[a].get()`).
                if matches!(method.as_str(), "get" | "is_init") {
                    if let Some((member, _)) = receiver_field(&mc.receiver, env) {
                        if let Some(field) = self.model.field(&member) {
                            if let Shape::State { ty, .. } | Shape::Plain { ty, .. } =
                                &field.shape
                            {
                                let inner = match ty {
                                    Ty::Poison(e) => Some((**e).clone()),
                                    Ty::Array(elem, _) => match &**elem {
                                        Ty::Poison(e) => Some((**e).clone()),
                                        _ => None,
                                    },
                                    _ => None,
                                };
                                if let Some(inner) = inner {
                                    return Some(if method == "is_init" {
                                        Ty::Bool
                                    } else {
                                        inner
                                    });
                                }
                            }
                        }
                    }
                }
                // self.<field>[i].<method>(..) mechanism results.
                if let Some((member, _)) = receiver_field(&mc.receiver, env) {
                    if let Some(field) = self.model.field(&member) {
                        return match (&field.shape, method.as_str()) {
                            (Shape::Pending { elem, .. }, "peek")
                            | (Shape::Pending { elem, .. }, "consume")
                            | (Shape::Pending { elem, .. }, "peek_mut") => {
                                Some(elem.clone())
                            }
                            (Shape::Pending { elem, .. }, "try_consume") => {
                                Some(Ty::Option(Box::new(elem.clone())))
                            }
                            (Shape::Next { elem, .. }, "peek")
                            | (Shape::Next { elem, .. }, "take") => Some(elem.clone()),
                            (Shape::Batch { elem, cap, .. }, "drain") => {
                                Some(Ty::Drain(Box::new(elem.clone()), *cap))
                            }
                            (Shape::Batch { elem, cap, single, .. }, "as_slice")
                                if *single
                                    || !matches!(
                                        &*mc.receiver,
                                        Expr::Field(_)
                                    ) =>
                            {
                                Some(Ty::Slice(Box::new(elem.clone()), *cap))
                            }
                            (Shape::Batch { elem, cap, single, .. }, "iter")
                                if *single
                                    || !matches!(
                                        &*mc.receiver,
                                        Expr::Field(_)
                                    ) =>
                            {
                                Some(Ty::Iter(Box::new(elem.clone()), *cap))
                            }
                            // Whole-array batch/next snapshot
                            // reads (P5): receiver is the array
                            // field itself, not an element.
                            (Shape::Batch { elem, cap, len, single }, m)
                                if !single
                                    && matches!(
                                        &*mc.receiver,
                                        Expr::Field(_)
                                    ) =>
                            {
                                let batch_ty = Ty::Batch(
                                    Box::new(elem.clone()),
                                    *cap,
                                );
                                match m {
                                    "iter" | "into_iter" => Some(Ty::Iter(
                                        Box::new(batch_ty),
                                        *len,
                                    )),
                                    "as_slice" => Some(Ty::Slice(
                                        Box::new(batch_ty),
                                        *len,
                                    )),
                                    "first" | "last" | "get" => {
                                        Some(Ty::Option(Box::new(batch_ty)))
                                    }
                                    _ => None,
                                }
                            }
                            (Shape::Next { elem, len, single, .. }, m)
                                if !single
                                    && matches!(
                                        &*mc.receiver,
                                        Expr::Field(_)
                                    ) =>
                            {
                                let next_ty =
                                    Ty::Next(Box::new(elem.clone()));
                                match m {
                                    "iter" | "into_iter" => Some(Ty::Iter(
                                        Box::new(next_ty),
                                        *len,
                                    )),
                                    "as_slice" => Some(Ty::Slice(
                                        Box::new(next_ty),
                                        *len,
                                    )),
                                    "first" | "last" | "get" => {
                                        Some(Ty::Option(Box::new(next_ty)))
                                    }
                                    _ => None,
                                }
                            }
                            (Shape::Caller { ret, .. }, "call") => Some(ret.clone()),
                            (Shape::Caller { ret, .. }, "try_call") => {
                                Some(Ty::Option(Box::new(ret.clone())))
                            }
                            _ => None,
                        };
                    }
                }
                // Drain/Slice/Iter/Batch/Poison/Array value
                // methods and iterator adapters. Infer the
                // receiver type once and reuse it below:
                // re-inferring per fallthrough arm makes
                // long method chains exponential (3^n).
                let receiver_ty = self.infer_ty(&mc.receiver, env);
                if let Some(rt) = &receiver_ty {
                    let seq = match &rt {
                        Ty::Slice(elem, cap)
                        | Ty::Drain(elem, cap)
                        | Ty::Iter(elem, cap)
                        | Ty::Batch(elem, cap) => Some(((**elem).clone(), *cap)),
                        Ty::Array(elem, len) => Some(((**elem).clone(), *len)),
                        _ => None,
                    };
                    if let Some((elem, cap)) = seq {
                        match method.as_str() {
                            "next" | "first" | "last" | "get" | "find" => {
                                return Some(Ty::Option(Box::new(elem)));
                            }
                            "iter" | "into_iter" | "copied" | "cloned" => {
                                return Some(Ty::Iter(Box::new(elem), cap));
                            }
                            "as_slice" => {
                                return Some(Ty::Slice(Box::new(elem), cap));
                            }
                            "drain" => {
                                return Some(Ty::Drain(Box::new(elem), cap));
                            }
                            "size_hint" => {
                                return Some(Ty::Tuple(vec![Ty::Usize, Ty::Usize]));
                            }
                            "contains" | "any" | "all" => return Some(Ty::Bool),
                            "position" => {
                                return Some(Ty::Option(Box::new(Ty::Usize)));
                            }
                            "filter"
                            | "take"
                            | "skip"
                            | "rev"
                            | "take_while"
                            | "skip_while"
                            | "chain" => {
                                return Some(Ty::Iter(Box::new(elem), cap));
                            }
                            "enumerate" => {
                                return Some(Ty::Iter(
                                    Box::new(Ty::Tuple(vec![Ty::Usize, elem])),
                                    cap,
                                ));
                            }
                            "zip" => {
                                let other = mc
                                    .args
                                    .first()
                                    .and_then(|a| self.infer_ty(a, env));
                                let other_elem = match other {
                                    Some(
                                        Ty::Slice(e, _)
                                        | Ty::Drain(e, _)
                                        | Ty::Iter(e, _)
                                        | Ty::Batch(e, _)
                                        | Ty::Array(e, _),
                                    ) => *e,
                                    _ => Ty::Usize,
                                };
                                return Some(Ty::Iter(
                                    Box::new(Ty::Tuple(vec![elem, other_elem])),
                                    cap,
                                ));
                            }
                            "map" | "filter_map" | "scan" => {
                                let arg = mc.args.first()?;
                                let out = if method == "scan" {
                                    let init = self.infer_ty(arg, env)?;
                                    let closure = mc.args.iter().nth(1)?;
                                    let item =
                                        Ty::Tuple(vec![init, elem.clone()]);
                                    self.infer_closure_ty(closure, &item, env)?
                                } else if method == "filter_map" {
                                    let closure = arg;
                                    match self.infer_closure_ty(closure, &elem, env)? {
                                        Ty::Option(inner) => *inner,
                                        other => other,
                                    }
                                } else {
                                    self.infer_closure_ty(arg, &elem, env)?
                                };
                                if matches!(rt, Ty::Array(..)) && method == "map" {
                                    return Some(Ty::Array(Box::new(out), cap));
                                }
                                return Some(Ty::Iter(Box::new(out), cap));
                            }
                            "fold" => {
                                let init = mc.args.first()?;
                                return self.infer_ty(init, env).or(Some(elem));
                            }
                            "for_each" => return Some(Ty::Unit),
                            _ => {}
                        }
                    }
                    if let Ty::Poison(inner) = &rt {
                        match method.as_str() {
                            "get" => return Some((**inner).clone()),
                            "is_init" => return Some(Ty::Bool),
                            _ => {}
                        }
                    }
                }
                // Value methods with obvious result types.
                match method.as_str() {
                    "unwrap" | "unwrap_or" | "expect" => {
                        match receiver_ty.clone() {
                            Some(Ty::Option(elem)) => Some(*elem),
                            _ => None,
                        }
                    }
                    "to_u64" => Some(Ty::Int {
                        w: 64,
                        signed: false,
                    }),
                    "to_u128" => Some(Ty::Int {
                        w: 128,
                        signed: false,
                    }),
                    "to_i128" => Some(Ty::Int {
                        w: 128,
                        signed: true,
                    }),
                    "to_bool" | "is_zero" => Some(Ty::Bool),
                    "to_bits" => match receiver_ty.clone() {
                        Some(Ty::Float { w }) => Some(Ty::Bits { w }),
                        _ => None,
                    },
                    "width" => Some(Ty::Usize),
                    // Bits width-changing methods: turbofish M
                    // (literal or bare const ident).
                    "zext" | "sext" | "sign_extend" | "slice" => mc
                        .turbofish
                        .as_ref()
                        .and_then(|tf| tf.args.first())
                        .and_then(|a| match a {
                            syn::GenericArgument::Const(e) => {
                                self.resolver.const_eval(e, &env.subst)
                            }
                            syn::GenericArgument::Type(Type::Path(tp))
                                if tp.path.segments.len() == 1 =>
                            {
                                let name = tp.path.segments[0].ident.to_string();
                                env.subst
                                    .consts
                                    .get(&name)
                                    .or_else(|| self.cfg.const_params.get(&name))
                                    .map(|v| *v as i128)
                            }
                            _ => None,
                        })
                        .map(|m| Ty::Bits { w: m as u32 }),
                    "concat" => {
                        let a = receiver_ty.clone()?;
                        let b = mc.args.first().and_then(|x| self.infer_ty(x, env))?;
                        match (a, b) {
                            (Ty::Bits { w: x }, Ty::Bits { w: y }) => {
                                Some(Ty::Bits { w: x + y })
                            }
                            _ => None,
                        }
                    }
                    "get" => match receiver_ty.clone() {
                        Some(Ty::Bits { .. }) => Some(Ty::Bool),
                        Some(Ty::Array(elem, _)) => Some(Ty::Option(elem)),
                        _ => None,
                    },
                    // Plain method on a struct/enum value:
                    // declared return type.
                    _ => {
                        if let Some(rt) = &receiver_ty {
                            let tname = match &rt {
                                Ty::Struct { name, .. } | Ty::Enum { name, .. } => {
                                    Some(name.clone())
                                }
                                _ => None,
                            };
                            if let Some(tname) = tname {
                                if let Some(m) = self
                                    .world
                                    .methods_of(&tname)
                                    .into_iter()
                                    .find(|m| {
                                        m.name == method
                                            && matches!(m.kind, MethodKind::Plain)
                                    })
                                {
                                    let args: Vec<Expr> =
                                        mc.args.iter().cloned().collect();
                                    return self.infer_sig_ret(&m.sig, None, &args, env);
                                }
                            }
                        }
                        receiver_ty
                    }
                }
            }
            _ => None,
        }
    }
}

/// Init-tracking width for a Poison state field: one bit per
/// element for an array of Poison, one bit otherwise.
/// Register payload type of a state/config field: a Poison
/// field's register is payload-only (init bits tracked
/// separately, D5), while a local Poison value packs
/// `{init, payload}`. Converts at the field boundary.
pub fn state_payload_ty(ty: &Ty) -> Ty {
    match ty {
        Ty::Poison(e) => (**e).clone(),
        Ty::Array(e, n) => match &**e {
            Ty::Poison(p) => Ty::Array(p.clone(), *n),
            _ => ty.clone(),
        },
        _ => ty.clone(),
    }
}

pub fn state_payload_width(ty: &Ty) -> u32 {
    state_payload_ty(ty).width()
}

pub fn poison_init_width(ty: &Ty) -> u32 {
    match ty {
        Ty::Array(e, n) if matches!(**e, Ty::Poison(_)) => *n as u32,
        _ => 1,
    }
}

// ============================ schedule ============================

pub struct Node<'w> {
    pub name: String,
    pub method: &'w MethodDef,
    pub is_callee: bool,
    pub family_idx: Option<usize>,
    pub summary: BodySummary,
}

pub fn callee_params(
    resolver: &Resolver,
    m: &MethodDef,
    subst: &Subst,
) -> Result<Vec<(String, Ty)>, EmitError> {
    let mut params = Vec::new();
    for input in &m.sig.inputs {
        if let syn::FnArg::Typed(t) = input {
            let name = match &*t.pat {
                Pat::Ident(id) => id.ident.to_string(),
                _ => return err(format!("callee {} parameter pattern", m.name)),
            };
            let ty = resolver.resolve_type(&t.ty, subst)?;
            params.push((name, ty));
        }
    }
    Ok(params)
}

pub fn callee_arg_ret(
    resolver: &Resolver,
    m: &MethodDef,
    subst: &Subst,
    family: bool,
) -> Result<(Ty, Ty), EmitError> {
    let params = callee_params(resolver, m, subst)?;
    let data_params: Vec<Ty> = if family {
        params.iter().skip(1).map(|(_, t)| t.clone()).collect()
    } else {
        params.iter().map(|(_, t)| t.clone()).collect()
    };
    let arg = match data_params.len() {
        0 => Ty::Unit,
        1 => data_params.into_iter().next().unwrap(),
        _ => Ty::Tuple(data_params),
    };
    let ret = match &m.sig.output {
        syn::ReturnType::Default => Ty::Unit,
        syn::ReturnType::Type(_, t) => resolver.resolve_type(t, subst)?,
    };
    check_no_usize(&arg, &format!("callee {} argument", m.name))?;
    check_no_usize(&ret, &format!("callee {} return", m.name))?;
    Ok((arg, ret))
}

pub fn family_len(
    world: &World,
    cfg: &EmitConfig,
    model: &CompModel,
    m: &MethodDef,
) -> Result<usize, EmitError> {
    if let Some(n) = cfg.field_lengths.get(&m.name) {
        return Ok(*n);
    }
    let scanner = Scanner {
        world,
        comp_name: model.def.name.clone(),
        depth: 0,
    };
    let params = callee_params(&Resolver { world, cfg }, m, &model.subst)?;
    let idx_param = params.first().map(|(n, _)| n.clone());
    let mut sum = scanner.scan_block(&m.block, &HashMap::new(), idx_param.as_deref());
    class_filter(&mut sum, model);
    for (field, elems) in &sum.set_elems {
        if elems.iter().any(|e| *e == ElemKind::Family) {
            if let Some(f) = model.field(field) {
                match f.shape {
                    Shape::Pending { len, .. }
                    | Shape::Batch { len, .. }
                    | Shape::Next { len, .. } => return Ok(len),
                    _ => {}
                }
            }
        }
    }
    err(format!(
        "family callee {}: family length not derivable (supply field_lengths[\"{}\"])",
        m.name, m.name
    ))
}

pub fn build_nodes<'w>(
    world: &'w World,
    cfg: &'w EmitConfig,
    model: &CompModel<'w>,
    resolver: &Resolver<'w>,
) -> Result<Vec<Node<'w>>, EmitError> {
    let scanner = Scanner {
        world,
        comp_name: model.def.name.clone(),
        depth: 0,
    };
    let mut nodes = Vec::new();
    for m in &model.callees {
        let (guard, family) = match &m.kind {
            MethodKind::Callee { guard, family, .. } => (guard, *family),
            _ => unreachable!(),
        };
        let params = callee_params(resolver, m, &model.subst)?;
        let idx_param = if family {
            params.first().map(|(n, _)| n.clone())
        } else {
            None
        };
        let mut sum = scanner.scan_block(&m.block, &HashMap::new(), idx_param.as_deref());
        if let Some(g) = guard {
            let mut gsum = BodySummary::default();
            scanner.scan_expr(g, &HashMap::new(), idx_param.as_deref(), false, &mut gsum);
            sum.merge(&gsum);
        }
        class_filter(&mut sum, model);
        if family {
            let n = family_len(world, cfg, model, m)?;
            for i in 0..n {
                nodes.push(Node {
                    name: format!("{}[{i}]", m.name),
                    method: m,
                    is_callee: true,
                    family_idx: Some(i),
                    summary: sum.clone(),
                });
            }
        } else {
            nodes.push(Node {
                name: m.name.clone(),
                method: m,
                is_callee: true,
                family_idx: None,
                summary: sum,
            });
        }
    }
    for m in &model.onces {
        let mut sum = scanner.scan_block(&m.block, &HashMap::new(), None);
        class_filter(&mut sum, model);
        nodes.push(Node {
            name: m.name.clone(),
            method: m,
            is_callee: false,
            family_idx: None,
            summary: sum,
        });
    }
    Ok(nodes)
}

/// Element overlap for schedule checks: Whole (dynamic index)
/// overlaps everything; Family resolves through the node's
/// family index when known.
fn elem_overlaps(a: ElemKind, a_fam: Option<usize>, b: ElemKind, b_fam: Option<usize>) -> bool {
    let resolve = |e: ElemKind, fam: Option<usize>| match e {
        ElemKind::Family => fam.map(ElemKind::Lit).unwrap_or(ElemKind::Whole),
        other => other,
    };
    match (resolve(a, a_fam), resolve(b, b_fam)) {
        (ElemKind::Whole, _) | (_, ElemKind::Whole) => true,
        (x, y) => x == y,
    }
}

pub fn derive_schedule(
    cfg: &EmitConfig,
    model: &CompModel,
    nodes: &[Node],
    commit_summaries: &[(String, BodySummary)],
) -> Result<Vec<usize>, EmitError> {
    let n = nodes.len();
    let mut edges: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    let add_edge = |edges: &mut Vec<HashSet<usize>>, a: usize, b: usize| {
        if a != b {
            edges[a].insert(b);
        }
    };
    for field in &model.fields {
        if field.class != FieldClass::Pending {
            continue;
        }
        let mut vis = field.vis;
        for node in nodes {
            if node.is_callee {
                if let Some(ops) = node.summary.ops.get(&field.name) {
                    if ops.set || ops.push {
                        if let MethodKind::Callee { vis: mvis, .. } = &node.method.kind {
                            if let Some(mv) = mvis {
                                match vis {
                                    None => vis = Some(*mv),
                                    Some(v) if v != *mv => {
                                        return err(format!(
                                            "pending field {}: conflicting vis declarations (field vs callee {})",
                                            field.name, node.method.name
                                        ))
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }
        let vis = match vis {
            Some(v) => {
                if cfg.mutations.break_vis {
                    match v {
                        Vis::Bypass => Vis::Pipe,
                        Vis::Pipe => Vis::Bypass,
                    }
                } else {
                    v
                }
            }
            None => continue,
        };
        let setters: Vec<usize> = (0..n)
            .filter(|&i| {
                nodes[i]
                    .summary
                    .ops
                    .get(&field.name)
                    .map(|o| o.set || o.push)
                    .unwrap_or(false)
            })
            .collect();
        let others: Vec<usize> = (0..n)
            .filter(|&i| {
                !setters.contains(&i)
                    && nodes[i]
                        .summary
                        .ops
                        .get(&field.name)
                        .map(|o| o.touches_pending())
                        .unwrap_or(false)
            })
            .collect();
        for &s in &setters {
            for &o in &others {
                match vis {
                    Vis::Bypass => add_edge(&mut edges, s, o),
                    Vis::Pipe => add_edge(&mut edges, o, s),
                }
            }
        }
    }
    for field in &model.fields {
        if field.class != FieldClass::Next {
            continue;
        }
        let writers: Vec<usize> = (0..n)
            .filter(|&i| {
                nodes[i]
                    .summary
                    .ops
                    .get(&field.name)
                    .map(|o| o.next_set)
                    .unwrap_or(false)
            })
            .collect();
        // Single writer per element: distinct literal elements of
        // a next array may have distinct writers (CL SlotKey).
        for (x, &a) in writers.iter().enumerate() {
            for &b in &writers[x + 1..] {
                let ea: Vec<ElemKind> = nodes[a]
                    .summary
                    .op_seq
                    .iter()
                    .filter(|e| e.field == field.name && e.op == SeqOp::Set)
                    .map(|e| e.elem)
                    .collect();
                let eb: Vec<ElemKind> = nodes[b]
                    .summary
                    .op_seq
                    .iter()
                    .filter(|e| e.field == field.name && e.op == SeqOp::Set)
                    .map(|e| e.elem)
                    .collect();
                let overlap = ea.is_empty()
                    || eb.is_empty()
                    || ea.iter().any(|x| {
                        eb.iter().any(|y| {
                            elem_overlaps(*x, nodes[a].family_idx, *y, nodes[b].family_idx)
                        })
                    });
                if overlap {
                    return err(format!(
                        "next field {} has overlapping writers ({} and {}); single writer per element per cycle is an elaboration rule",
                        field.name, nodes[a].name, nodes[b].name
                    ));
                }
            }
        }
        for &w in &writers {
            for i in 0..n {
                if i != w
                    && nodes[i]
                        .summary
                        .ops
                        .get(&field.name)
                        .map(|o| o.next_read || o.next_take)
                        .unwrap_or(false)
                {
                    add_edge(&mut edges, w, i);
                }
            }
        }
    }
    for (a_name, b_name) in &cfg.order_before {
        let a_idx: Vec<usize> = (0..n)
            .filter(|&i| nodes[i].name == *a_name || nodes[i].method.name == *a_name)
            .collect();
        let b_idx: Vec<usize> = (0..n)
            .filter(|&i| nodes[i].name == *b_name || nodes[i].method.name == *b_name)
            .collect();
        if a_idx.is_empty() || b_idx.is_empty() {
            return err(format!(
                "order_before({a_name}, {b_name}): action not found"
            ));
        }
        for &a in &a_idx {
            for &b in &b_idx {
                add_edge(&mut edges, a, b);
            }
        }
    }
    for field in &model.fields {
        if field.class != FieldClass::Pending {
            continue;
        }
        // Unique consumer per element: distinct literal elements
        // of a slot/batch array may drain in distinct actions.
        let mut consumers: Vec<(String, ElemKind, Option<usize>)> = Vec::new();
        for node in nodes {
            for e in &node.summary.op_seq {
                if e.field == field.name
                    && matches!(e.op, SeqOp::Consume | SeqOp::TryConsume | SeqOp::Drain)
                {
                    consumers.push((node.method.name.clone(), e.elem, node.family_idx));
                }
            }
        }
        for (name, sum) in commit_summaries {
            for e in &sum.op_seq {
                if e.field == field.name
                    && matches!(e.op, SeqOp::Consume | SeqOp::TryConsume | SeqOp::Drain)
                {
                    consumers.push((name.clone(), e.elem, None));
                }
            }
        }
        for (x, (na, ea, fa)) in consumers.iter().enumerate() {
            for (nb, eb, fb) in &consumers[x + 1..] {
                if na != nb && elem_overlaps(*ea, *fa, *eb, *fb) {
                    return err(format!(
                        "pending field {} has overlapping consume/drain actions ({na} and {nb}); unique consumer per element is an elaboration rule",
                        field.name
                    ));
                }
            }
        }
    }
    let reach = reachability(&edges);
    // Observable-pair ambiguity (§5), per element: CL rejects an
    // observable touch pair on overlapping elements with no
    // sequencing edge; distinct literal elements never alias.
    fn observable(a: TouchKind, b: TouchKind, is_batch: bool) -> bool {
        use TouchKind::*;
        match (a, b) {
            (Set, _) | (_, Set) => true,
            (Payload, Peek) | (Peek, Payload) => true,
            (Payload, Payload) => true,
            (Payload, Consume) | (Consume, Payload) => true,
            (Consume, ConsumedTest) | (ConsumedTest, Consume) => true,
            (Consume, ControlTest) | (ControlTest, Consume) => true,
            (Consume, Peek) | (Peek, Consume) if is_batch => true,
            _ => false,
        }
    }
    for field in &model.fields {
        if field.class != FieldClass::Pending {
            continue;
        }
        for a in 0..n {
            for b in (a + 1)..n {
                if reach[a].contains(&b) || reach[b].contains(&a) {
                    continue;
                }
                let family_siblings = nodes[a].method.name == nodes[b].method.name
                    && nodes[a].family_idx.is_some()
                    && nodes[a].family_idx != nodes[b].family_idx;
                if family_siblings {
                    continue;
                }
                let hit = nodes[a].summary.touches.iter().any(|(fa, ea, ka)| {
                    fa == &field.name
                        && nodes[b].summary.touches.iter().any(|(fb, eb, kb)| {
                            fb == &field.name
                                && elem_overlaps(
                                    *ea,
                                    nodes[a].family_idx,
                                    *eb,
                                    nodes[b].family_idx,
                                )
                                && observable(*ka, *kb, field.is_batch())
                        })
                });
                if hit {
                    return err(format!(
                        "ambiguous ordering on pending field {} between {} and {}: observable pair witnessed by no vis class or order_before assertion (CL elaboration rejects this; declare vis or supply order_before in EmitConfig)",
                        field.name, nodes[a].name, nodes[b].name
                    ));
                }
            }
        }
    }
    let mut indeg = vec![0usize; n];
    for a in 0..n {
        for &b in &edges[a] {
            indeg[b] += 1;
        }
    }
    let mut order = Vec::new();
    let mut done = vec![false; n];
    for _ in 0..n {
        let next = (0..n).find(|&i| !done[i] && indeg[i] == 0);
        match next {
            Some(i) => {
                done[i] = true;
                order.push(i);
                for &b in &edges[i] {
                    indeg[b] -= 1;
                }
            }
            None => {
                let remaining: Vec<String> = (0..n)
                    .filter(|&i| !done[i])
                    .map(|i| nodes[i].name.clone())
                    .collect();
                return err(format!(
                    "schedule cycle (combinational loop) among: {}",
                    remaining.join(", ")
                ));
            }
        }
    }
    Ok(order)
}

fn reachability(edges: &[HashSet<usize>]) -> Vec<HashSet<usize>> {
    let n = edges.len();
    let mut reach: Vec<HashSet<usize>> = edges.to_vec();
    for k in 0..n {
        for i in 0..n {
            if reach[i].contains(&k) {
                let rk = reach[k].clone();
                reach[i].extend(rk);
            }
        }
    }
    reach
}


/// Derived-rdy slot/batch checks for one callee body, mirroring
/// the CL derivation exactly (ratchet-derive `finalize` + the
/// helper descriptor rule):
/// - slot set: excluded iff a top-level `try_consume` of the same
///   element precedes a set (direct body), or a top-level
///   `consume` precedes it and the guard tests that element's
///   `valid()`; inside a helper expansion the free must precede
///   every set and only `try_consume` frees.
/// - batch pushes (direct): pushes before the first top-level
///   drain need room as found; each later drain-separated segment
///   needs only capacity. Inside a helper: capacity iff a
///   top-level drain precedes every push, else room for all.
/// Returns (field, elem, check) where check is SlotFree /
/// BatchRoom(n) / BatchCapacity(n); a freed slot yields no check.
pub enum RdyCheck {
    SlotFree,
    BatchRoom(usize),
    BatchCapacity(usize),
}

pub fn derived_rdy_checks(
    sum: &BodySummary,
    guard_valid: &[(String, ElemKind)],
    is_batch: &dyn Fn(&str) -> bool,
) -> Vec<(String, ElemKind, RdyCheck)> {
    let mut keys: Vec<(String, ElemKind, usize)> = Vec::new();
    for e in &sum.op_seq {
        if matches!(e.op, SeqOp::Set | SeqOp::Push) {
            let k = (e.field.clone(), e.elem, e.group);
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    let mut out = Vec::new();
    for (field, elem, group) in keys {
        let seq: Vec<&SeqEntry> = sum
            .op_seq
            .iter()
            .filter(|e| e.field == field && e.elem == elem && e.group == group)
            .collect();
        if is_batch(&field) {
            let pushes = seq.iter().filter(|e| e.op == SeqOp::Push).count();
            if pushes == 0 {
                continue;
            }
            if group != 0 {
                // Helper descriptor rule.
                let first_push = seq.iter().position(|e| e.op == SeqOp::Push).unwrap();
                let freed = seq[..first_push]
                    .iter()
                    .any(|e| e.op == SeqOp::Drain && e.top);
                out.push((
                    field,
                    elem,
                    if freed {
                        RdyCheck::BatchCapacity(pushes)
                    } else {
                        RdyCheck::BatchRoom(pushes)
                    },
                ));
            } else {
                let mut initial = 0usize;
                let mut segment = 0usize;
                let mut segment_max = 0usize;
                let mut drained = false;
                for e in &seq {
                    match (e.op, e.top) {
                        (SeqOp::Drain, true) => {
                            if drained {
                                segment_max = segment_max.max(segment);
                                segment = 0;
                            }
                            drained = true;
                        }
                        (SeqOp::Push, _) => {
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
                if initial > 0 {
                    out.push((field.clone(), elem, RdyCheck::BatchRoom(initial)));
                }
                if segment_max > 0 {
                    out.push((field, elem, RdyCheck::BatchCapacity(segment_max)));
                }
            }
        } else {
            // Slot set (next/state sets are filtered by the caller
            // through the field class).
            if !seq.iter().any(|e| e.op == SeqOp::Set) {
                continue;
            }
            let freed = if group != 0 {
                let first_set = seq.iter().position(|e| e.op == SeqOp::Set).unwrap();
                seq[..first_set]
                    .iter()
                    .any(|e| e.op == SeqOp::TryConsume && e.top)
            } else {
                let guard_tests = guard_valid
                    .iter()
                    .any(|(f, e)| *f == field && *e == elem);
                seq.iter().enumerate().any(|(i, e)| {
                    e.op == SeqOp::Set
                        && seq[..i].iter().any(|f| {
                            f.top
                                && (f.op == SeqOp::TryConsume
                                    || (f.op == SeqOp::Consume && guard_tests))
                        })
                })
            };
            if !freed {
                out.push((field, elem, RdyCheck::SlotFree));
            }
        }
    }
    out
}

// ============================ action lowering ============================

impl<'w> Emitter<'w> {
    fn lower_callee(&mut self, node: &Node, prefix: &str) -> Result<(), EmitError> {
        let m = node.method;
        let (guard, family) = match &m.kind {
            MethodKind::Callee { guard, family, .. } => (guard.clone(), *family),
            _ => unreachable!(),
        };
        let params = callee_params(&self.resolver, m, &self.model.subst)?;
        let (arg_ty, ret_ty) = callee_arg_ret(&self.resolver, m, &self.model.subst, family)?;
        let mut env = Env::new(&m.name, &m.name, self.model.subst.clone());
        env.family_idx = node.family_idx;
        self.comment(&format!(
            "callee {} (schedule point; ready versioned here)",
            node.name
        ));
        let data_params: Vec<(String, Ty)> = if family {
            if let Some((idx_name, idx_ty)) = params.first() {
                let sv = self.new_var(idx_name, idx_ty);
                self.line(format!(
                    "{sv} = {};",
                    int_literal(node.family_idx.unwrap_or(0) as i128, idx_ty.width())
                ));
                env.locals.insert(
                    idx_name.clone(),
                    Local {
                        sv,
                        ty: idx_ty.clone(),
                    },
                );
                env.const_locals
                    .insert(idx_name.clone(), node.family_idx.unwrap_or(0) as i128);
            }
            params.iter().skip(1).cloned().collect()
        } else {
            params.clone()
        };
        match data_params.len() {
            0 => {}
            1 => {
                let (pname, pty) = &data_params[0];
                let sv = self.new_var(pname, pty);
                if pty.width() > 0 {
                    self.line(format!("{sv} = {prefix}_arg;"));
                }
                env.locals.insert(
                    pname.clone(),
                    Local {
                        sv,
                        ty: pty.clone(),
                    },
                );
            }
            _ => {
                let arg_val = Value::new(format!("{prefix}_arg"), arg_ty.clone());
                let arg_val = self.materialize(arg_val);
                let mut off = 0;
                for (pname, pty) in &data_params {
                    let sv = self.new_var(pname, pty);
                    if pty.width() > 0 {
                        self.line(format!(
                            "{sv} = {};",
                            slice_msb(&arg_val.expr, arg_val.width(), off, pty.width())
                        ));
                    }
                    off += pty.width();
                    env.locals.insert(
                        pname.clone(),
                        Local {
                            sv,
                            ty: pty.clone(),
                        },
                    );
                }
            }
        }
        let mut ready_parts: Vec<String> = Vec::new();
        if let Some(g) = &guard {
            env.assert_gate = Some(format!("{prefix}_valid"));
            let gv = self.lower_expr(g, &mut env, Some(&Ty::Bool))?;
            let gv = self.coerce(gv, &Ty::Bool)?;
            env.assert_gate = None;
            ready_parts.push(format!("({})", gv.expr));
            self.shape("callee-guard");
        }
        let scanner = Scanner {
            world: self.world,
            comp_name: self.model.def.name.clone(),
            depth: 0,
        };
        let idx_param = if family {
            params.first().map(|(n, _)| n.clone())
        } else {
            None
        };
        let mut sum = scanner.scan_block(&m.block, &HashMap::new(), idx_param.as_deref());
        class_filter(&mut sum, &self.model);
        for (field_name, ops) in &sum.ops {
            if ops.next_set {
                return err(format!(
                    "callee {} writes #[next] field {field_name}: phase violation (callee may not write next; CL elaboration rejects this)",
                    m.name
                ));
            }
            if ops.state_write && !field_name.starts_with("__lat_") {
                // __lat_* queue fields are latency-unit state
                // injected by World::expand_latency; accept/resp
                // callees write them as next-state versions.
                return err(format!(
                    "callee {} writes #[state] field {field_name}: phase violation (callee may not write state; CL elaboration rejects this)",
                    m.name
                ));
            }
        }
        // Derived rdy (§3): slot-free / batch room / batch
        // capacity conjuncts per element, with consume-before-set
        // and drain-separated segment arithmetic mirroring CL.
        let guard_valid: Vec<(String, ElemKind)> = match &guard {
            Some(g) => {
                let mut gsum = BodySummary::default();
                scanner.scan_expr(g, &HashMap::new(), idx_param.as_deref(), false, &mut gsum);
                gsum.valid_elems
            }
            None => Vec::new(),
        };
        let model_fields = self.model.fields.clone();
        let checks = derived_rdy_checks(&sum, &guard_valid, &|name| {
            model_fields
                .iter()
                .find(|f| f.name == name)
                .map(|f| f.is_batch())
                .unwrap_or(false)
        });
        // Shape tags for the freed forms actually exercised.
        {
            let checked: std::collections::BTreeSet<(&str, ElemKind)> = checks
                .iter()
                .map(|(f, e, _)| (f.as_str(), *e))
                .collect();
            for e in &sum.op_seq {
                if e.op == SeqOp::Set && !checked.contains(&(e.field.as_str(), e.elem)) {
                    if let Some(f) = self.field_clone(&e.field) {
                        if f.class == FieldClass::Pending && !f.is_batch() {
                            self.shape("consume-before-set");
                        }
                    }
                }
            }
        }
        for (field_name, elem, check) in checks {
            let field = match self.field_clone(&field_name) {
                Some(f) => f,
                None => continue,
            };
            if field.class != FieldClass::Pending {
                continue;
            }
            match check {
                RdyCheck::SlotFree => {
                    let len = field.elem_len();
                    ready_parts.push(self.slot_free_expr(&field, elem, node.family_idx, len));
                    self.shape("derived-rdy-slot");
                }
                RdyCheck::BatchRoom(n) => {
                    let cap = match &field.shape {
                        Shape::Batch { cap, .. } => *cap,
                        _ => continue,
                    };
                    ready_parts.push(self.batch_room_expr(&field, elem, node.family_idx, cap, n));
                    self.shape("derived-rdy-batch");
                }
                RdyCheck::BatchCapacity(n) => {
                    let cap = match &field.shape {
                        Shape::Batch { cap, .. } => *cap,
                        _ => continue,
                    };
                    if n > cap {
                        ready_parts.push("1'b0".to_string());
                    }
                    self.shape("drain-before-push");
                    self.shape("derived-rdy-batch");
                }
            }
        }
        let ready_expr = if ready_parts.is_empty() {
            "1'b1".to_string()
        } else {
            ready_parts.join(" && ")
        };
        let ready_temp = self.new_var("rdy", &Ty::Bool);
        self.line(format!("{ready_temp} = {ready_expr};"));
        self.register_port_assign(&format!("{prefix}_ready"), &ready_temp);
        let ret_var = self.new_var("ret", &ret_ty);
        if ret_ty.width() > 0 {
            self.register_port_assign(&format!("{prefix}_ret"), &ret_var);
        }
        let done = self.flag("done");
        env.return_var = Some((ret_var.clone(), ret_ty.clone()));
        env.done_flag = Some(done.clone());
        self.line(format!("if ({prefix}_valid && {ready_temp}) begin"));
        self.indent += 1;
        self.lower_block_stmts_inner(&m.block, &mut env, false)?;
        if let Some(last) = m.block.stmts.last() {
            if let Stmt::Expr(e, None) = last {
                self.line(format!("if (!{done}) begin"));
                self.indent += 1;
                let v = self.lower_expr(e, &mut env, Some(&ret_ty))?;
                if ret_ty.width() > 0 {
                    let v = self.coerce(v, &ret_ty)?;
                    self.line(format!("{ret_var} = {};", v.expr));
                }
                self.indent -= 1;
                self.line("end");
            }
        }
        self.indent -= 1;
        self.line("end");
        self.shape("callee-port-group");
        if family {
            self.shape("callee-family");
        }
        Ok(())
    }

    /// `count + n <= cap` for the addressed batch element(s):
    /// a Whole (dynamic-index) push needs room in every element,
    /// matching CL `SlotCheck` on the whole array.
    fn batch_room_expr(
        &mut self,
        field: &Field,
        elem: ElemKind,
        family_idx: Option<usize>,
        cap: usize,
        n: usize,
    ) -> String {
        let (count_var, _) = self.batch_vars(field);
        let cw = Ty::count_width(cap) + 1;
        let len = field.elem_len();
        if len == 0 {
            // Zero-length batch array: a whole-array room check
            // is vacuously true (CL SlotCheck over no elements;
            // the element access itself bounds-asserts), a
            // literal element can never be ready.
            return match elem {
                ElemKind::Lit(_) | ElemKind::Family => "1'b0".to_string(),
                ElemKind::Whole => "1'b1".to_string(),
            };
        }
        let one = |sel: String| {
            format!(
                "(({} + {}) <= {})",
                resize(&sel, cw, false, cw + 1),
                int_literal(n as i128, cw + 1),
                int_literal(cap as i128, cw + 1)
            )
        };
        match elem {
            ElemKind::Lit(i) if len > 1 => {
                let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                let sel = self.elem_select(
                    &count_var,
                    &idx,
                    &Ty::Int {
                        w: cw,
                        signed: false,
                    },
                    len,
                );
                one(sel)
            }
            ElemKind::Family if len > 1 => {
                let i = family_idx.unwrap_or(0);
                let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                let sel = self.elem_select(
                    &count_var,
                    &idx,
                    &Ty::Int {
                        w: cw,
                        signed: false,
                    },
                    len,
                );
                one(sel)
            }
            _ if len > 1 => {
                let parts: Vec<String> = (0..len)
                    .map(|i| {
                        let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                        let sel = self.elem_select(
                            &count_var,
                            &idx,
                            &Ty::Int {
                                w: cw,
                                signed: false,
                            },
                            len,
                        );
                        one(sel)
                    })
                    .collect();
                format!("({})", parts.join(" && "))
            }
            _ => one(count_var),
        }
    }

    fn slot_free_expr(
        &mut self,
        field: &Field,
        elem: ElemKind,
        family_idx: Option<usize>,
        len: usize,
    ) -> String {
        if len == 0 {
            // Zero-length slot array: whole-array free check is
            // vacuously true, a literal element never ready.
            return match elem {
                ElemKind::Lit(_) | ElemKind::Family => "1'b0".to_string(),
                ElemKind::Whole => "1'b1".to_string(),
            };
        }
        if self.cfg.mutations.break_refill_bubble {
            let valid_q = format!("{}_valid_q", field.name);
            let consumed_final = format!("{}_consumed_final", field.name);
            return match elem {
                ElemKind::Lit(i) => {
                    if len == 1 {
                        format!("(!{valid_q} || {consumed_final})")
                    } else {
                        format!("(!{valid_q}[{i}] || {consumed_final}[{i}])")
                    }
                }
                ElemKind::Family => {
                    let i = family_idx.unwrap_or(0);
                    if len == 1 {
                        format!("(!{valid_q} || {consumed_final})")
                    } else {
                        format!("(!{valid_q}[{i}] || {consumed_final}[{i}])")
                    }
                }
                ElemKind::Whole => {
                    if len == 1 {
                        format!("(!{valid_q} || {consumed_final})")
                    } else {
                        format!("(&(~{valid_q} | {consumed_final}))")
                    }
                }
            };
        }
        let (valid_var, consumed_var, _) = self.slot_vars(field);
        match elem {
            ElemKind::Lit(i) => {
                if len == 1 {
                    format!("(!{valid_var} || {consumed_var})")
                } else {
                    format!("(!{valid_var}[{i}] || {consumed_var}[{i}])")
                }
            }
            ElemKind::Family => {
                let i = family_idx.unwrap_or(0);
                if len == 1 {
                    format!("(!{valid_var} || {consumed_var})")
                } else {
                    format!("(!{valid_var}[{i}] || {consumed_var}[{i}])")
                }
            }
            ElemKind::Whole => {
                if len == 1 {
                    format!("(!{valid_var} || {consumed_var})")
                } else {
                    format!("(&(~{valid_var} | {consumed_var}))")
                }
            }
        }
    }

    fn lower_once(&mut self, node: &Node) -> Result<(), EmitError> {
        let m = node.method;
        let mut env = Env::new(&m.name, &m.name, self.model.subst.clone());
        self.comment(&format!("once {}", m.name));
        let done = self.flag("done");
        env.done_flag = Some(done.clone());
        env.return_var = Some((self.new_var("ret", &Ty::Unit), Ty::Unit));
        self.lower_block_stmts_inner(&m.block, &mut env, false)?;
        if let Some(last) = m.block.stmts.last() {
            if let Stmt::Expr(e, None) = last {
                self.line(format!("if (!{done}) begin"));
                self.indent += 1;
                let _ = self.lower_expr(e, &mut env, None)?;
                self.indent -= 1;
                self.line("end");
            }
        }
        self.shape("once-block");
        Ok(())
    }

    fn lower_commit(&mut self, m: &MethodDef) -> Result<(), EmitError> {
        let mut env = Env::new(&m.name, &m.name, self.model.subst.clone());
        if self.phase == Phase::ResetCommit {
            self.comment(&format!("commit {} (initial COMMIT, reset inputs)", m.name));
        } else {
            self.comment(&format!("commit {}", m.name));
        }
        let done = self.flag("done");
        env.done_flag = Some(done.clone());
        env.return_var = Some((self.new_var("ret", &Ty::Unit), Ty::Unit));
        self.lower_block_stmts_inner(&m.block, &mut env, false)?;
        if let Some(last) = m.block.stmts.last() {
            if let Stmt::Expr(e, None) = last {
                self.line(format!("if (!{done}) begin"));
                self.indent += 1;
                let _ = self.lower_expr(e, &mut env, None)?;
                self.indent -= 1;
                self.line("end");
            }
        }
        self.shape("commit-block");
        Ok(())
    }
}

// ============================ module assembly ============================

/// One extra output port beyond the ready/valid groups
/// (formal-observation `obs_*`, probe ports): name, width, and
/// an optional trailing comment (SV) / preceding comment (VPP).
pub(crate) type ExtraPort = (String, u32, Option<String>);

/// Port-group items in declaration order: (suffix, width,
/// is_input). A `rdy`-only caller site has only `ready`.
pub(crate) fn group_items(g: &PortGroup) -> Vec<(&'static str, u32, bool)> {
    let mut items = Vec::new();
    match g.kind {
        PortKind::Callee => {
            items.push(("valid", 1, true));
            items.push(("ready", 1, false));
            if g.arg_width > 0 {
                items.push(("arg", g.arg_width, true));
            }
            if g.ret_width > 0 {
                items.push(("ret", g.ret_width, false));
            }
        }
        PortKind::Caller => {
            if g.rdy_only {
                items.push(("ready", 1, true));
            } else {
                items.push(("valid", 1, false));
                items.push(("ready", 1, true));
                if g.arg_width > 0 {
                    items.push(("arg", g.arg_width, false));
                }
                if g.ret_width > 0 {
                    items.push(("ret", g.ret_width, true));
                }
            }
        }
    }
    items
}

/// One VPP `defsl` block: items are (name, width, is_input)
/// with baked integer widths (no `let`/`defpl`).
pub(crate) fn vpp_defsl(sl_name: &str, items: &[(String, u32, bool)]) -> String {
    let mut out = format!("`defsl {sl_name}\n");
    for (name, width, is_input) in items {
        out.push_str(&format!(
            "    `item {name}, {width}, io={}\n",
            if *is_input { "i" } else { "o" }
        ));
    }
    out
}

/// Shared module-header renderer for leaf, blackbox shell, and
/// hierarchy wrapper. SV: plain port list. VPP: one
/// module-qualified `defsl` per port group
/// (`<module>__<prefix>_if`, items valid/ready/arg/ret, cloned
/// with `pfx="<prefix>_"` so port names are unchanged), a
/// clk/rst list, one synthetic one-item list per extra output,
/// and `PPIO` lines (`last=1` on the final list) inside a
/// backtick-`module` header so `PPINST` can find the module.
pub(crate) fn render_module_header(
    module_name: &str,
    groups: &[PortGroup],
    extras: &[ExtraPort],
    dialect: Dialect,
) -> String {
    match dialect {
        Dialect::Sv => {
            let mut ports: Vec<String> = vec![
                "    input logic clk".to_string(),
                "    input logic rst".to_string(),
            ];
            for g in groups {
                for (suffix, width, is_input) in group_items(g) {
                    ports.push(format!(
                        "    {} {} {}_{suffix}",
                        if is_input { "input" } else { "output" },
                        logic_decl(width),
                        g.prefix
                    ));
                }
            }
            for (i, (name, width, comment)) in extras.iter().enumerate() {
                let mut decl = format!("    output {} {name}", logic_decl(*width));
                if let Some(comment) = comment {
                    if i + 1 == extras.len() {
                        decl.push_str(&format!(" // {comment}"));
                    } else {
                        // A line comment would comment out the
                        // join comma before the next port.
                        decl.push_str(&format!(" /* {comment} */"));
                    }
                }
                ports.push(decl);
            }
            format!("module {module_name} (\n{}\n);\n", ports.join(",\n"))
        }
        Dialect::Vpp => {
            // (defsl name, items, clone prefix, comment)
            let mut sections: Vec<(String, Vec<(String, u32, bool)>, String, Option<String>)> =
                Vec::new();
            sections.push((
                format!("{module_name}__clk_rst_if"),
                vec![
                    ("clk".to_string(), 1, true),
                    ("rst".to_string(), 1, true),
                ],
                String::new(),
                None,
            ));
            for g in groups {
                sections.push((
                    format!("{module_name}__{}_if", g.prefix),
                    group_items(g)
                        .into_iter()
                        .map(|(suffix, width, is_input)| {
                            (suffix.to_string(), width, is_input)
                        })
                        .collect(),
                    format!("{}_", g.prefix),
                    None,
                ));
            }
            for (name, width, comment) in extras {
                sections.push((
                    format!("{module_name}__{name}_xif"),
                    vec![(name.clone(), *width, false)],
                    String::new(),
                    comment.clone(),
                ));
            }
            let mut out = String::new();
            for (sl_name, items, _, comment) in &sections {
                if let Some(comment) = comment {
                    out.push_str(&format!("// {comment}\n"));
                }
                out.push_str(&vpp_defsl(sl_name, items));
            }
            out.push_str(&format!("`module {module_name} (\n"));
            let last = sections.len() - 1;
            for (i, (sl_name, _, pfx, _)) in sections.iter().enumerate() {
                if i == last {
                    out.push_str(&format!(
                        "`PPIO({sl_name}._clone(pfx=\"{pfx}\"), last=1)\n"
                    ));
                } else {
                    out.push_str(&format!("`PPIO({sl_name}._clone(pfx=\"{pfx}\"))\n"));
                }
            }
            out.push_str(");\n");
            out
        }
    }
}

/// Verilog-2001 register declaration fragment for a width.
pub(crate) fn reg_decl(w: u32) -> String {
    if w <= 1 {
        "reg".to_string()
    } else {
        format!("reg [{}:0]", w - 1)
    }
}

impl<'w> Emitter<'w> {
    fn declare_fields(&mut self) {
        for field in &self.model.fields.clone() {
            match &field.shape {
                Shape::State { ty, poison, .. } => {
                    let w = state_payload_width(ty);
                    self.decl(&format!("{}_q", field.name), w);
                    self.decl(&format!("{}_d", field.name), w);
                    self.decl(&format!("{}_c", field.name), w);
                    if self.reset_comb {
                        self.decl(&format!("{}_rc", field.name), w);
                        self.decl(&format!("{}_rd", field.name), w);
                    }
                    if *poison {
                        let iw = poison_init_width(ty);
                        self.decl(&format!("{}_init_q", field.name), iw);
                        self.decl(&format!("{}_init_d", field.name), iw);
                        self.decl(&format!("{}_init_c", field.name), iw);
                        if self.reset_comb {
                            self.decl(&format!("{}_init_rc", field.name), iw);
                            self.decl(&format!("{}_init_rd", field.name), iw);
                        }
                        self.shape("poison-no-reset");
                    }
                    self.shape("state-register");
                }
                Shape::Pending { elem, len, .. } => {
                    let lw = *len as u32;
                    self.decl(&format!("{}_valid_q", field.name), lw);
                    self.decl(&format!("{}_valid_d", field.name), lw);
                    self.decl(&format!("{}_valid_v", field.name), lw);
                    self.decl(&format!("{}_valid_c", field.name), lw);
                    self.decl(&format!("{}_consumed_v", field.name), lw);
                    self.decl(&format!("{}_consumed_c", field.name), lw);
                    self.decl(&format!("{}_consumed_final", field.name), lw);
                    let w = elem.width() * lw;
                    self.decl(&format!("{}_payload_q", field.name), w);
                    self.decl(&format!("{}_payload_d", field.name), w);
                    self.decl(&format!("{}_payload_v", field.name), w);
                    self.decl(&format!("{}_payload_c", field.name), w);
                    if self.reset_comb {
                        self.decl(&format!("{}_valid_rc", field.name), lw);
                        self.decl(&format!("{}_valid_rd", field.name), lw);
                        self.decl(&format!("{}_consumed_rc", field.name), lw);
                        self.decl(&format!("{}_payload_rc", field.name), w);
                        self.decl(&format!("{}_payload_rd", field.name), w);
                    }
                    self.shape("pending-slot");
                    if *len > 1 {
                        self.shape("pending-slot-array");
                    }
                }
                Shape::Batch {
                    elem,
                    cap,
                    len,
                    single,
                } => {
                    let cw = Ty::count_width(*cap);
                    let lw = *len as u32;
                    self.decl(&format!("{}_count_q", field.name), cw * lw);
                    self.decl(&format!("{}_count_d", field.name), cw * lw);
                    self.decl(&format!("{}_count_v", field.name), (cw + 1) * lw);
                    self.decl(&format!("{}_count_c", field.name), (cw + 1) * lw);
                    let w = elem.width() * (*cap as u32) * lw;
                    self.decl(&format!("{}_entries_q", field.name), w);
                    self.decl(&format!("{}_entries_d", field.name), w);
                    self.decl(&format!("{}_entries_v", field.name), w);
                    self.decl(&format!("{}_entries_c", field.name), w);
                    if self.reset_comb {
                        self.decl(&format!("{}_count_rc", field.name), (cw + 1) * lw);
                        self.decl(&format!("{}_count_rd", field.name), cw * lw);
                        self.decl(&format!("{}_entries_rc", field.name), w);
                        self.decl(&format!("{}_entries_rd", field.name), w);
                    }
                    self.shape("pending-batch");
                    if !single {
                        self.shape("pending-batch-array");
                    }
                }
                Shape::Next {
                    elem,
                    paired,
                    len,
                    single,
                    ..
                } => {
                    let lw = *len as u32;
                    self.decl(&format!("{}_valid_v", field.name), lw);
                    self.decl(&format!("{}_valid_c", field.name), lw);
                    self.decl(&format!("{}_value_v", field.name), elem.width() * lw);
                    self.decl(&format!("{}_value_c", field.name), elem.width() * lw);
                    if self.reset_comb {
                        self.decl(&format!("{}_valid_rc", field.name), lw);
                        self.decl(&format!("{}_value_rc", field.name), elem.width() * lw);
                    }
                    if paired.is_some() {
                        self.shape("next-auto-commit");
                    } else {
                        self.shape("next-standalone");
                    }
                    if !single {
                        self.shape("next-array");
                    }
                }
                Shape::Plain { .. } => {
                    self.shape("config-specialized");
                }
                Shape::Caller { .. } => {}
                // Tier 2 ghost state declares no SV signal and
                // records no shape: emission is byte-identical
                // with/without ghost fields.
                Shape::Ghost { .. } => {}
                Shape::Probe { ty, layer, rw, state, .. } => {
                    if *rw {
                        self.shape("probe-rw");
                    }
                    if *state {
                        // Stateful accumulator: CL-sim only,
                        // always stripped whatever the layer
                        // policy (no SV storage to observe).
                        self.shape("probe-state-strip");
                    } else {
                        match self.probe_policy(layer) {
                            crate::ProbePolicy::Strip => {
                                self.shape("probe-strip")
                            }
                            crate::ProbePolicy::Ports => {
                                self.shape("probe-ports");
                                if self.is_vpp() && ty.width() > 0 {
                                    // PPIO output is a wire: comb
                                    // probe value lands in a shadow
                                    // reg, continuous-assign to port.
                                    self.decl(
                                        &format!("probe_{}_w", field.name),
                                        ty.width(),
                                    );
                                }
                            }
                            crate::ProbePolicy::Bind => {
                                self.shape("probe-bind");
                                if ty.width() > 0 {
                                    self.decl(
                                        &format!("probe_{}_w", field.name),
                                        ty.width(),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn once_prologue(&mut self) {
        for field in &self.model.fields.clone() {
            match &field.shape {
                Shape::Pending { elem, len, .. } => {
                    if *len > 0 {
                        self.line(format!("{}_valid_v = {}_valid_q;", field.name, field.name));
                        let z = self.zero_lit(*len as u32);
                        self.line(format!("{}_consumed_v = {z};", field.name));
                    }
                    if elem.width() > 0 && *len > 0 {
                        self.line(format!(
                            "{}_payload_v = {}_payload_q;",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Batch { elem, cap, len, .. } => {
                    let cw = Ty::count_width(*cap);
                    let count_q = format!("{}_count_q", field.name);
                    // Widen each packed count cw -> cw+1 bits.
                    let parts: Vec<String> = (0..*len)
                        .rev()
                        .map(|i| {
                            let idx = Value::new(int_literal(i as i128, 32), Ty::Usize);
                            let sel = self.elem_select(
                                &count_q,
                                &idx,
                                &Ty::Int {
                                    w: cw,
                                    signed: false,
                                },
                                *len,
                            );
                            resize(&sel, cw, false, cw + 1)
                        })
                        .collect();
                    let count_r = concat_parts(&parts);
                    if *len > 0 {
                        self.line(format!("{}_count_v = {count_r};", field.name));
                    }
                    if elem.width() > 0 && *cap > 0 && *len > 0 {
                        self.line(format!(
                            "{}_entries_v = {}_entries_q;",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Next { elem, len, .. } => {
                    if *len > 0 {
                        let z = self.zero_lit(*len as u32);
                        self.line(format!("{}_valid_v = {z};", field.name));
                    }
                    if elem.width() > 0 && *len > 0 {
                        let z = self.zero_lit(elem.width() * *len as u32);
                        self.line(format!("{}_value_v = {z};", field.name));
                    }
                }
                _ => {}
            }
        }
    }

    fn commit_prologue(&mut self) {
        // Next _c copies first: the state auto-commit mux reads
        // them (driven-after-use in one always_comb otherwise).
        for field in &self.model.fields.clone() {
            if let Shape::Next { elem, len, .. } = &field.shape {
                if *len > 0 {
                    self.line(format!("{}_valid_c = {}_valid_v;", field.name, field.name));
                }
                if elem.width() > 0 && *len > 0 {
                    self.line(format!("{}_value_c = {}_value_v;", field.name, field.name));
                }
            }
        }
        for field in &self.model.fields.clone() {
            match &field.shape {
                Shape::Pending { elem, len, .. } => {
                    if *len > 0 {
                        self.line(format!("{}_valid_c = {}_valid_v;", field.name, field.name));
                        self.line(format!(
                            "{}_consumed_c = {}_consumed_v;",
                            field.name, field.name
                        ));
                    }
                    if elem.width() > 0 && *len > 0 {
                        self.line(format!(
                            "{}_payload_c = {}_payload_v;",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Batch { elem, cap, len, .. } => {
                    if *len > 0 {
                        self.line(format!("{}_count_c = {}_count_v;", field.name, field.name));
                    }
                    if elem.width() > 0 && *cap > 0 && *len > 0 {
                        self.line(format!(
                            "{}_entries_c = {}_entries_v;",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Next { .. } => {}
                Shape::State { ty, poison, .. } => {
                    if state_payload_width(ty) > 0 {
                        let paired_next = self.model.fields.iter().find(|f| {
                            matches!(&f.shape, Shape::Next { paired: Some(p), .. } if p == &field.name)
                        });
                        match paired_next {
                            Some(next_field) => {
                                if next_field.is_single() {
                                    self.line(format!(
                                        "{}_c = {}_valid_c ? {}_value_c : {}_q;",
                                        field.name,
                                        next_field.name,
                                        next_field.name,
                                        field.name
                                    ));
                                } else {
                                    // Elementwise auto-commit:
                                    // [Next<T>; N] -> [T; N].
                                    let (elem, len) = match &next_field.shape {
                                        Shape::Next { elem, len, .. } => {
                                            (elem.clone(), *len)
                                        }
                                        _ => unreachable!(),
                                    };
                                    let valid_c = format!("{}_valid_c", next_field.name);
                                    let value_c = format!("{}_value_c", next_field.name);
                                    let state_q = format!("{}_q", field.name);
                                    let parts: Vec<String> = (0..len)
                                        .rev()
                                        .map(|i| {
                                            let idx = Value::new(
                                                int_literal(i as i128, 32),
                                                Ty::Usize,
                                            );
                                            let vbit = self.elem_select(
                                                &valid_c,
                                                &idx,
                                                &Ty::Bool,
                                                len,
                                            );
                                            let vval = self.elem_select(
                                                &value_c,
                                                &idx,
                                                &elem,
                                                len,
                                            );
                                            let qval = self.elem_select(
                                                &state_q,
                                                &idx,
                                                &elem,
                                                len,
                                            );
                                            format!("({vbit} ? {vval} : {qval})")
                                        })
                                        .collect();
                                    let mux = concat_parts(&parts);
                                    self.line(format!("{}_c = {mux};", field.name));
                                }
                                self.shape("next-auto-commit-mux");
                            }
                            None => {
                                self.line(format!("{}_c = {}_q;", field.name, field.name));
                            }
                        }
                    }
                    if *poison && poison_init_width(ty) > 0 {
                        self.line(format!("{}_init_c = {}_init_q;", field.name, field.name));
                    }
                }
                _ => {}
            }
        }
    }

    /// Reset-commit prologue: the `*_rc` versions start at the
    /// construct/reset values the initial CL COMMIT sees — state
    /// defaults (auto-commit is a no-op: every next field is
    /// invalid), empty pending slots and batches, invalid next
    /// fields. Payload/entry/value versions are tied to zero
    /// rather than left x: CL has no payload there (peek/consume
    /// on an empty slot faults, asserted in the reset block), and
    /// a known-zero input keeps the `*_rd` reset values
    /// constant-foldable for synthesis.
    fn reset_prologue(&mut self) -> Result<(), EmitError> {
        self.comment("initial COMMIT inputs: defaults, empty slots/batches, invalid next");
        for field in &self.model.fields.clone() {
            match &field.shape {
                Shape::State { ty, poison, .. } => {
                    if state_payload_width(ty) > 0 {
                        let lit = self.state_default_literal(field)?;
                        self.line(format!("{}_rc = {};", field.name, lit));
                    }
                    if *poison && poison_init_width(ty) > 0 {
                        let z = self.zero_lit(poison_init_width(ty));
                        self.line(format!("{}_init_rc = {z};", field.name));
                    }
                }
                Shape::Pending { elem, len, .. } => {
                    if *len > 0 {
                        let z = self.zero_lit(*len as u32);
                        self.line(format!("{}_valid_rc = {z};", field.name));
                        self.line(format!("{}_consumed_rc = {z};", field.name));
                    }
                    if elem.width() > 0 && *len > 0 {
                        let z = self.zero_lit(elem.width() * *len as u32);
                        self.line(format!("{}_payload_rc = {z};", field.name));
                    }
                }
                Shape::Batch { elem, cap, len, .. } => {
                    if *len > 0 {
                        let z = self.zero_lit((Ty::count_width(*cap) + 1) * *len as u32);
                        self.line(format!("{}_count_rc = {z};", field.name));
                    }
                    if elem.width() > 0 && *cap > 0 && *len > 0 {
                        let z = self.zero_lit(elem.width() * *cap as u32 * *len as u32);
                        self.line(format!("{}_entries_rc = {z};", field.name));
                    }
                }
                Shape::Next { elem, len, .. } => {
                    if *len > 0 {
                        let z = self.zero_lit(*len as u32);
                        self.line(format!("{}_valid_rc = {z};", field.name));
                    }
                    if elem.width() > 0 && *len > 0 {
                        let z = self.zero_lit(elem.width() * *len as u32);
                        self.line(format!("{}_value_rc = {z};", field.name));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn commit_finalize(&mut self) {
        // (current version, destination version) suffixes: the
        // ordinary commit comb finalizes _c -> _d (next register
        // values); the reset-commit comb finalizes _rc -> _rd
        // (async-reset values).
        let (cur, dst) = match self.phase {
            Phase::ResetCommit => ("rc", "rd"),
            _ => ("c", "d"),
        };
        self.comment("finalize next state");
        for field in &self.model.fields.clone() {
            match &field.shape {
                Shape::State { ty, poison, .. } => {
                    if state_payload_width(ty) > 0 {
                        self.line(format!("{}_{dst} = {}_{cur};", field.name, field.name));
                    }
                    if *poison && poison_init_width(ty) > 0 {
                        self.line(format!(
                            "{}_init_{dst} = {}_init_{cur};",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Pending { elem, len, .. } => {
                    if *len == 0 {
                        // Zero-length slot array: no registers.
                    } else if self.cfg.mutations.break_slot_equation {
                        self.line(format!(
                            "{}_valid_{dst} = {}_valid_{cur};",
                            field.name, field.name
                        ));
                    } else {
                        self.line(format!(
                            "{}_valid_{dst} = {}_valid_{cur} & ~{}_consumed_{cur};",
                            field.name, field.name, field.name
                        ));
                    }
                    if elem.width() > 0 && *len > 0 {
                        self.line(format!(
                            "{}_payload_{dst} = {}_payload_{cur};",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Batch {
                    elem, cap, len, ..
                } => {
                    let cw = Ty::count_width(*cap);
                    let count_cur = format!("{}_count_{cur}", field.name);
                    // Direct range per element: a chained
                    // part-select (`x[5:3][1:0]`) is rejected by
                    // Icarus.
                    let parts: Vec<String> = (0..*len)
                        .rev()
                        .map(|i| {
                            if *len == 1 {
                                format!("{count_cur}[{}:0]", cw - 1)
                            } else {
                                let lo = i as u32 * (cw + 1);
                                format!("{count_cur}[{}:{lo}]", lo + cw - 1)
                            }
                        })
                        .collect();
                    let count_d = concat_parts(&parts);
                    if *len > 0 {
                        self.line(format!("{}_count_{dst} = {count_d};", field.name));
                    }
                    if elem.width() > 0 && *cap > 0 && *len > 0 {
                        self.line(format!(
                            "{}_entries_{dst} = {}_entries_{cur};",
                            field.name, field.name
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    fn config_literal(&mut self, field: &Field) -> Result<String, EmitError> {
        match &field.shape {
            Shape::Plain { ty, value } => {
                if value.contains('\'') {
                    // Raw SV packed literal (ROM/array config).
                    Ok(value.clone())
                } else {
                    let expr: Expr = syn::parse_str(value).map_err(|e| {
                        EmitError(format!(
                            "config field {}: value `{value}` is not a Rust constant expression: {e}",
                            field.name
                        ))
                    })?;
                    let subst = self.model.subst.clone();
                    self.const_lower(&expr, &state_payload_ty(ty), &subst)
                }
            }
            _ => err(format!("field {} is not a config field", field.name)),
        }
    }

    fn state_default_literal(&mut self, field: &Field) -> Result<String, EmitError> {
        match &field.shape {
            Shape::State { ty, default, .. } => match default {
                Some(expr) => {
                    let subst = self.model.subst.clone();
                    // Poison<T> state: default (if any) is for the
                    // payload type.
                    let inner = state_payload_ty(ty);
                    self.const_lower(expr, &inner, &subst)
                }
                None => Ok(int_literal(0, state_payload_width(ty))),
            },
            _ => err(format!("field {} is not a state field", field.name)),
        }
    }

    pub fn probe_policy(&self, layer: &str) -> crate::ProbePolicy {
        let policy = self
            .cfg
            .probe_policy
            .get(layer)
            .copied()
            .unwrap_or_default();
        // VPP/Verilog has no bind equivalent: Bind degrades to
        // Ports (named deviation, noted in assemble).
        if self.is_vpp() && policy == crate::ProbePolicy::Bind {
            crate::ProbePolicy::Ports
        } else {
            policy
        }
    }

    /// Lower probe observation assigns at the end of the ONCE
    /// comb (Q8 ports/bind): the computed expr over settled
    /// field versions — state registers (post-COMMIT), final
    /// slot/next versions, config localparams — matching CL
    /// end-of-tick sampling. An `rw` probe (Q7) observes its
    /// target's settled payload version directly (no peek/get
    /// fault assertion: an invalid slot / uninit Poison shows
    /// its stale payload register, where the CL handle samples
    /// `None`); force itself is a CL-sim testbench action and
    /// emits no SV force input (named exclusion). Stripped
    /// layers emit nothing.
    fn lower_probes(&mut self) -> Result<(), EmitError> {
        let fields = self.model.fields.clone();
        for field in &fields {
            let Shape::Probe {
                ty,
                layer,
                expr,
                rw,
                target: rw_target,
                state,
            } = &field.shape
            else {
                continue;
            };
            if *state {
                continue;
            }
            let policy = self.probe_policy(layer);
            if policy == crate::ProbePolicy::Strip {
                continue;
            }
            if ty.width() == 0 {
                self.notes.push(format!(
                    "probe {} (layer {layer}): zero-width value, no observation port",
                    field.name
                ));
                continue;
            }
            let mut env = Env::new(
                &format!("probe_{}", field.name),
                &format!("probe {}", field.name),
                self.model.subst.clone(),
            );
            env.self_type = Some(self.model.def.name.clone());
            let v = match (expr, rw_target) {
                (Some(expr), _) => self.lower_expr(expr, &mut env, Some(ty))?,
                (None, Some((tname, tidx))) => {
                    self.rw_probe_value(tname, *tidx, ty, &env)?
                }
                (None, None) => {
                    return err(format!(
                        "probe {}: neither expr nor rw target (probe layers)",
                        field.name
                    ))
                }
            };
            let v = self.coerce(v, ty)?;
            let target = match policy {
                crate::ProbePolicy::Ports if !self.is_vpp() => {
                    format!("probe_{}", field.name)
                }
                crate::ProbePolicy::Ports | crate::ProbePolicy::Bind => {
                    format!("probe_{}_w", field.name)
                }
                crate::ProbePolicy::Strip => unreachable!(),
            };
            let target_disp = rw_target.as_ref().map(|(tname, tidx)| match tidx {
                Some(i) => format!("{tname}[{i}]"),
                None => tname.clone(),
            });
            if *rw {
                self.comment(&format!(
                    "probe {} layer={layer} policy={policy:?} rw target={} (force: CL-sim only, no SV force input)",
                    field.name,
                    target_disp.as_deref().unwrap_or("?")
                ));
            } else {
                self.comment(&format!(
                    "probe {} layer={layer} policy={policy:?}",
                    field.name
                ));
            }
            self.line(format!("{target} = {};", v.expr));
            self.probe_ports.push(crate::ProbePort {
                name: format!("probe_{}", field.name),
                field: field.name.clone(),
                layer: layer.clone(),
                width: ty.width(),
                policy,
                rw: *rw,
                target: target_disp,
            });
        }
        Ok(())
    }

    /// Settled payload version of an `rw` probe target (Q7),
    /// read without the peek/get fault assertion.
    fn rw_probe_value(
        &mut self,
        tname: &str,
        tidx: Option<usize>,
        ty: &Ty,
        env: &Env,
    ) -> Result<Value, EmitError> {
        let f = self
            .field_clone(tname)
            .ok_or_else(|| EmitError(format!("rw probe target field {tname} gone")))?;
        let idx = Value::new(
            int_literal(tidx.unwrap_or(0) as i128, 32),
            Ty::Usize,
        );
        match &f.shape {
            Shape::State { ty: sty, .. } => match (sty, tidx) {
                (Ty::Array(elem, len), Some(_)) => {
                    let (elem, len) = ((**elem).clone(), *len);
                    let inner = match &elem {
                        Ty::Poison(e) => (**e).clone(),
                        _ => elem,
                    };
                    let var = self.state_var(&f);
                    Ok(Value::new(
                        self.elem_select(&var, &idx, &inner, len),
                        inner,
                    ))
                }
                (Ty::Poison(e), None) => {
                    Ok(Value::new(self.state_var(&f), (**e).clone()))
                }
                _ => Ok(self.read_state_field(&f, env)),
            },
            Shape::Pending { elem, len, .. } => {
                let (elem, len) = (elem.clone(), *len);
                let (_, _, payload) = self.slot_vars(&f);
                match payload {
                    Some(pv) => Ok(Value::new(
                        self.elem_select(&pv, &idx, &elem, len),
                        elem,
                    )),
                    None => Ok(Value::new("1'b0", ty.clone())),
                }
            }
            Shape::Next { elem, len, .. } => {
                let (elem, len) = (elem.clone(), *len);
                let (_, value) = self.next_vars(&f);
                match value {
                    Some(vv) => Ok(Value::new(
                        self.elem_select(&vv, &idx, &elem, len),
                        elem,
                    )),
                    None => Ok(Value::new("1'b0", ty.clone())),
                }
            }
            _ => err(format!(
                "rw probe target {tname} is not state/pending/next storage (probe force/release Q7)"
            )),
        }
    }

    /// Explicit sensitivity list for a VPP comb phase block,
    /// matching `always_comb` semantics in Verilog-2001 event
    /// simulation: every candidate signal (input ports, decls,
    /// config localparams) the phase reads but does not assign,
    /// plus `ratchet_vpp_init`, whose initial assignment
    /// triggers each block once at time zero. Plain `always @*`
    /// is not enough: it never fires for the reset phase (all
    /// inputs constant, so `*_rd` would stay x and async reset
    /// would load x), and its implicit list is simulator-defined
    /// for signals written in the block. Synthesis ignores the
    /// list (it is complete by construction).
    fn vpp_sensitivity(&self, defaults: &[String], lines: &[String]) -> String {
        let mut candidates: Vec<String> = vec!["clk".to_string(), "rst".to_string()];
        for g in &self.ports {
            for (suffix, _, is_input) in group_items(g) {
                if is_input {
                    candidates.push(format!("{}_{suffix}", g.prefix));
                }
            }
        }
        for (name, _) in &self.decls {
            candidates.push(name.clone());
        }
        for field in &self.model.fields {
            if let Shape::Plain { ty, .. } = &field.shape {
                if state_payload_width(ty) > 0 {
                    candidates.push(format!("cfg_{}", field.name));
                }
            }
        }
        let cand_set: HashSet<&str> = candidates.iter().map(|c| c.as_str()).collect();
        let tokens = |line: &str| -> Vec<String> {
            line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|t| !t.is_empty())
                .map(|t| t.to_string())
                .collect()
        };
        let mut assigned: HashSet<String> = HashSet::new();
        for line in defaults.iter().chain(lines.iter()) {
            let t = line.trim();
            let lhs_end = [" = ", " += ", " -= ", " &= ", " |= ", " ^= ", " <<= ", " >>= "]
                .iter()
                .filter_map(|op| t.find(op))
                .min();
            if let Some(end) = lhs_end {
                for tok in tokens(&t[..end]) {
                    if cand_set.contains(tok.as_str()) {
                        assigned.insert(tok);
                    }
                }
            }
        }
        let mut read: HashSet<String> = HashSet::new();
        for line in defaults.iter().chain(lines.iter()) {
            for tok in tokens(line) {
                if cand_set.contains(tok.as_str()) && !assigned.contains(&tok) {
                    read.insert(tok);
                }
            }
        }
        let mut sens: Vec<String> = candidates
            .into_iter()
            .filter(|c| read.contains(c))
            .collect();
        sens.push("ratchet_vpp_init".to_string());
        sens.join(" or ")
    }

    fn assemble(
        &mut self,
        module_name: &str,
        schedule_names: &[String],
        once_lines: &[String],
        commit_lines: &[String],
        reset_lines: &[String],
        cost: &CostReport,
    ) -> Result<String, EmitError> {
        if self.is_vpp() {
            self.shape("vpp-dialect");
            if self
                .cfg
                .probe_policy
                .values()
                .any(|p| *p == crate::ProbePolicy::Bind)
            {
                self.shape("probe-bind-degraded-ports");
                let note = "probe Bind policy degraded to Ports in VPP dialect (no Verilog bind equivalent)".to_string();
                if !self.notes.contains(&note) {
                    self.notes.push(note);
                }
            }
        }
        // VPP continuous port/probe assigns live in assembly, not
        // in the phase lines: seed the dead-temp read scan with
        // them or the version temps they read look dead.
        let vpp_assign_lines: Vec<String> = if self.is_vpp() {
            let mut lines: Vec<String> = self
                .port_assigns
                .iter()
                .map(|(port, _, _)| format!("assign {port} = {port}_w;"))
                .collect();
            for pp in &self.probe_ports {
                if pp.policy == crate::ProbePolicy::Ports {
                    lines.push(format!("assign {} = {}_w;", pp.name, pp.name));
                }
            }
            lines
        } else {
            Vec::new()
        };
        // Dead-temp elimination: emitter temps/locals/flags
        // (names ending _<counter>) that no emitted line reads
        // — sound-constant locals whose reads substituted to
        // literals, ret vars of constant-returning helpers,
        // never-set done/brk/cont flags, temps feeding only
        // dead assigns — lose their decl, phase defaults, and
        // simple assign lines, iterated to a fixpoint. Assert
        // temps (a_*) are kept: the sampling block reads them.
        // State/version/port signals never end in _<digits>
        // and are not candidates; partial (bit-select) assigns
        // count as reads, so a var written that way stays.
        let mut once_lines: Vec<String> = once_lines.to_vec();
        let mut commit_lines: Vec<String> = commit_lines.to_vec();
        let mut reset_lines: Vec<String> = reset_lines.to_vec();
        {
            let is_candidate = |name: &str| -> bool {
                !name.starts_with("a_")
                    && name
                        .rsplit('_')
                        .next()
                        .is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
                    && name.contains('_')
            };
            let simple_assign_lhs = |line: &str| -> Option<String> {
                let t = line.trim();
                let (lhs, _) = t.split_once(" = ")?;
                let lhs = lhs.rsplit(' ').next()?;
                if lhs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    Some(lhs.to_string())
                } else {
                    None
                }
            };
            loop {
                let mut reads: HashMap<String, usize> = HashMap::new();
                let scan = |line: &str, reads: &mut HashMap<String, usize>| {
                    let lhs = simple_assign_lhs(line);
                    let mut lhs_skipped = false;
                    for tok in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                        if tok.is_empty() {
                            continue;
                        }
                        if !lhs_skipped && lhs.as_deref() == Some(tok) {
                            lhs_skipped = true;
                            continue;
                        }
                        if is_candidate(tok) {
                            *reads.entry(tok.to_string()).or_insert(0) += 1;
                        }
                    }
                };
                for line in once_lines
                    .iter()
                    .chain(&commit_lines)
                    .chain(&reset_lines)
                    .chain(&vpp_assign_lines)
                {
                    scan(line, &mut reads);
                }
                let dead: HashSet<String> = self
                    .decls
                    .iter()
                    .map(|(n, _)| n.clone())
                    .filter(|n| is_candidate(n) && reads.get(n).copied().unwrap_or(0) == 0)
                    .collect();
                if dead.is_empty() {
                    break;
                }
                self.shape("dead-temp-elimination");
                let keep_line = |line: &String| -> bool {
                    match simple_assign_lhs(line) {
                        Some(lhs) => !dead.contains(&lhs),
                        None => true,
                    }
                };
                once_lines.retain(keep_line);
                commit_lines.retain(keep_line);
                reset_lines.retain(keep_line);
                self.once_defaults.retain(keep_line);
                self.commit_defaults.retain(keep_line);
                self.reset_defaults.retain(keep_line);
                self.decls.retain(|(n, _)| !dead.contains(n));
            }
        }
        let once_lines = &once_lines;
        let commit_lines = &commit_lines;
        let reset_lines = &reset_lines;
        let mut out = String::new();
        out.push_str(&format!(
            "// Generated by ratchet-sv from component {}.\n",
            self.model.def.name
        ));
        if self.latency_sim_used {
            out.push_str(
                "// NON-SYNTHESIZABLE SIMULATION MODEL: float latency compute\n// uses Verilog real arithmetic at accept (see note below);\n// queue/countdown/handshake and cycle contract are exact,\n// f64 ports/storage are packed 64-bit IEEE patterns.\n",
            );
        }
        if self.is_vpp() {
            out.push_str(
                "// VPP dialect (.vpp): DO NOT EDIT -- re-emit from the Ratchet\n// source to reconfigure (widths/topology are baked per\n// specialization; editing a defsl desyncs the body). Run\n// through VPP to obtain Verilog.\n// Ready/valid paths between explicit-sensitivity phase blocks\n// form block-level combinational cycles that are logically\n// acyclic (ready at a schedule point does not depend on the\n// valid it gates; the CL schedule is a DAG, and the SV\n// SV comb form lints clean), so Verilator UNOPTFLAT is\n// suppressed for this module and it settles by iteration.\n/*verilator lint_off UNOPTFLAT*/\n",
            );
        }
        out.push_str(&format!(
            "// Schedule (ONCE order): {}\n",
            schedule_names.join(" -> ")
        ));
        if self.is_vpp() {
            out.push_str(
                "// Async active-high rst (D9b): CL runs COMMIT before the first\n// ONCE, so reset values are the commit transform of the defaults\n// (reset_phase computes *_rd from defaults / empty slots / invalid\n// next; state no commit writes resets to its default, Poison\n// payload and slot payload registers are otherwise not reset, D5).\n// Equivalence is stated under edge-aligned reset.\n//\n// Fault assertions (D3/D5): define RATCHET_SV_ASSERT for\n// simulation/formal. Each CL fault site drives a bool temp\n// a_<class>_<action>_<n> (pass condition, default pass) at its\n// program point; the sampling block at the end of the module\n// checks every temp at the posedge (reset-phase temps while rst\n// is held: initial-COMMIT faults), grouped by fault class,\n// $fatal naming [class] and site. Without the define there is\n// no sampling block: the temps are dead combinational logic\n// synthesis prunes, and arithmetic wraps/truncates. Callee ret\n// is meaningful when the site fires (valid && ready) and is\n// driven 0 otherwise.\n",
            );
        } else {
        out.push_str(
            "// Async active-high rst (D9b): CL runs COMMIT before the first\n// ONCE, so reset values are the commit transform of the defaults\n// (reset_phase computes *_rd from defaults / empty slots / invalid\n// next; state no commit writes resets to its default, Poison\n// payload and slot payload registers are otherwise not reset, D5).\n// Equivalence is stated under edge-aligned reset.\n//\n// Fault assertions (D3/D5): define RATCHET_SV_ASSERT for\n// simulation/formal. Each CL fault site drives a bool temp\n// a_<class>_<action>_<n> (pass condition, default pass) at its\n// program point; the ifdef'd sampling block at the end of the\n// module asserts every temp at the posedge (reset-phase temps\n// while rst is held: initial-COMMIT faults), grouped by fault\n// class, $fatal naming [class] and site (an if/$fatal pair\n// beside each assert, so simulation fires without a tool\n// assertion-enable flag). Without the define\n// there is no sampling block: the temps are dead combinational\n// logic synthesis prunes, and arithmetic wraps/truncates. Callee ret is meaningful when the site fires\n// (valid && ready) and is driven 0 otherwise.\n",
        );
        }
        out.push_str(&cost_comment(cost));
        for note in &self.notes {
            out.push_str(&format!("// note: {note}\n"));
        }
        if !self.is_vpp() {
            out.push_str("`timescale 1ns/1ps\n`default_nettype none\n\n");
        } else {
            out.push('\n');
        }
        let mut extras: Vec<ExtraPort> = Vec::new();
        for sig in &self.signals {
            for slot in [&sig.q, &sig.v, &sig.c, &sig.d] {
                if let Some(ps) = slot {
                    if let Some(obs) = &ps.obs {
                        extras.push((obs.clone(), ps.width, None));
                    }
                }
            }
        }
        for pp in &self.probe_ports {
            if pp.policy == crate::ProbePolicy::Ports {
                extras.push((
                    pp.name.clone(),
                    pp.width,
                    Some(format!("probe layer={}", pp.layer)),
                ));
            }
        }
        out.push_str(&render_module_header(
            module_name,
            &self.ports,
            &extras,
            self.dialect(),
        ));
        out.push('\n');
        for field in &self.model.fields.clone() {
            if let Shape::Plain { ty, .. } = &field.shape {
                if state_payload_width(ty) > 0 {
                    let lit = self.config_literal(field)?;
                    if self.is_vpp() {
                        let w = state_payload_width(ty);
                        if w > 1 {
                            out.push_str(&format!(
                                "    localparam [{}:0] cfg_{} = {};\n",
                                w - 1,
                                field.name,
                                lit
                            ));
                        } else {
                            out.push_str(&format!(
                                "    localparam cfg_{} = {};\n",
                                field.name, lit
                            ));
                        }
                    } else {
                        out.push_str(&format!(
                            "    localparam {} cfg_{} = {};\n",
                            logic_decl(state_payload_width(ty)),
                            field.name,
                            lit
                        ));
                    }
                }
            }
        }
        out.push('\n');
        if !self.decls.is_empty() {
            // Internal version temps (schedule versions, done
            // flags, final-version probe points) and assert
            // temps (read only by the RATCHET_SV_ASSERT sampling
            // block) may be unread in a given specialization;
            // synthesis prunes them. They are not an
            // unused-signal lint finding in generated RTL.
            out.push_str("    /*verilator lint_off UNUSEDSIGNAL*/\n");
            for (name, width) in &self.decls {
                if self.is_vpp() {
                    out.push_str(&format!("    {} {};\n", reg_decl(*width), name));
                } else {
                    out.push_str(&format!("    {} {};\n", logic_decl(*width), name));
                }
            }
            out.push_str("    /*verilator lint_on UNUSEDSIGNAL*/\n");
        }
        if self.is_vpp() {
            // Shadow regs for comb port outputs (see
            // emit_port_assigns) and the time-zero comb trigger
            // (see vpp_sensitivity).
            let mut widths: HashMap<String, u32> = HashMap::new();
            for g in &self.ports {
                for (suffix, width, _) in group_items(g) {
                    widths.insert(format!("{}_{suffix}", g.prefix), width);
                }
            }
            for (port, _, _) in &self.port_assigns {
                let w = widths.get(port).copied().unwrap_or(1);
                out.push_str(&format!("    {} {port}_w;\n", reg_decl(w)));
            }
            out.push_str("    reg ratchet_vpp_init;\n");
            out.push_str("    initial ratchet_vpp_init = 1'b0;\n");
        }
        out.push('\n');
        // Formal-observation assigns (C3): each obs port is a
        // direct alias of its version signal expression.
        for sig in &self.signals {
            for slot in [&sig.q, &sig.v, &sig.c, &sig.d] {
                if let Some(ps) = slot {
                    if let Some(obs) = &ps.obs {
                        out.push_str(&format!(
                            "    assign {obs} = {}; // leaf {}\n",
                            ps.expr, sig.leaf
                        ));
                    }
                }
            }
        }
        if self.signals.iter().any(|sig| {
            [&sig.q, &sig.v, &sig.c, &sig.d]
                .iter()
                .any(|slot| slot.as_ref().is_some_and(|ps| ps.obs.is_some()))
        }) {
            out.push('\n');
            self.shape("expose-versions");
        }
        if self.is_vpp() {
            // Comb outputs: PPIO outputs are wires, driven by
            // continuous assign from the version temps (the
            // in-phase end-of-phase assigns are skipped).
            if !self.port_assigns.is_empty() {
                out.push_str("    // port outputs from shadow regs (end-of-phase assigns)\n");
                for (port, _, _) in &self.port_assigns {
                    out.push_str(&format!("    assign {port} = {port}_w;\n"));
                }
            }
            for pp in &self.probe_ports {
                if pp.policy == crate::ProbePolicy::Ports {
                    out.push_str(&format!("    assign {} = {}_w;\n", pp.name, pp.name));
                }
            }
            if !self.port_assigns.is_empty()
                || self
                    .probe_ports
                    .iter()
                    .any(|pp| pp.policy == crate::ProbePolicy::Ports)
            {
                out.push('\n');
            }
        }
        if self.is_vpp() {
            out.push_str(&format!(
                "    always @({}) begin : once_phase\n",
                self.vpp_sensitivity(&self.once_defaults, once_lines)
            ));
        } else {
            out.push_str("    always_comb begin : once_phase\n");
        }
        for line in &self.once_defaults {
            out.push_str("        ");
            out.push_str(line);
            out.push('\n');
        }
        for line in once_lines {
            out.push_str("        ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("    end\n\n");
        if self.is_vpp() {
            out.push_str(&format!(
                "    always @({}) begin : commit_phase\n",
                self.vpp_sensitivity(&self.commit_defaults, commit_lines)
            ));
        } else {
            out.push_str("    always_comb begin : commit_phase\n");
        }
        for line in &self.commit_defaults {
            out.push_str("        ");
            out.push_str(line);
            out.push('\n');
        }
        for line in commit_lines {
            out.push_str("        ");
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("    end\n\n");
        if self.reset_comb {
            out.push_str(
                "    // Initial COMMIT over reset inputs: *_rd are the async-reset\n    // values (all inputs constant, so *_rd constant-folds).\n",
            );
            if self.is_vpp() {
                out.push_str(&format!(
                    "    always @({}) begin : reset_phase\n",
                    self.vpp_sensitivity(&self.reset_defaults, reset_lines)
                ));
            } else {
                out.push_str("    always_comb begin : reset_phase\n");
            }
            for line in &self.reset_defaults {
                out.push_str("        ");
                out.push_str(line);
                out.push('\n');
            }
            for line in reset_lines {
                out.push_str("        ");
                out.push_str(line);
                out.push('\n');
            }
            out.push_str("    end\n\n");
        }
        out.push_str(if self.is_vpp() {
            "    always @(posedge clk or posedge rst) begin\n        if (rst) begin\n"
        } else {
            "    always_ff @(posedge clk or posedge rst) begin\n        if (rst) begin\n"
        });
        for field in &self.model.fields.clone() {
            match &field.shape {
                Shape::State {
                    ty, poison, uninit, ..
                } => {
                    if self.reset_comb && self.commit_state_writes.contains(&field.name) {
                        // Commit-transformed default (initial COMMIT).
                        if state_payload_width(ty) > 0 {
                            out.push_str(&format!(
                                "            {}_q <= {}_rd;\n",
                                field.name, field.name
                            ));
                        }
                        if *poison && poison_init_width(ty) > 0 {
                            out.push_str(&format!(
                                "            {}_init_q <= {}_init_rd;\n",
                                field.name, field.name
                            ));
                        }
                    } else if *poison && poison_init_width(ty) > 0 {
                        let z = self.zero_lit(poison_init_width(ty));
                        out.push_str(&format!("            {}_init_q <= {z};\n", field.name));
                    } else if !uninit && state_payload_width(ty) > 0 {
                        let lit = self.state_default_literal(field)?;
                        out.push_str(&format!("            {}_q <= {};\n", field.name, lit));
                    }
                }
                Shape::Pending { elem, len, .. } => {
                    if *len == 0 {
                        // Zero-length slot array: no registers.
                    } else if self.reset_comb {
                        out.push_str(&format!(
                            "            {}_valid_q <= {}_valid_rd;\n",
                            field.name, field.name
                        ));
                        if elem.width() > 0 && self.commit_payload_writes.contains(&field.name) {
                            out.push_str(&format!(
                                "            {}_payload_q <= {}_payload_rd;\n",
                                field.name, field.name
                            ));
                        }
                    } else {
                        let z = self.zero_lit(*len as u32);
                        out.push_str(&format!("            {}_valid_q <= {z};\n", field.name));
                    }
                }
                Shape::Batch { elem, cap, len, .. } => {
                    if *len == 0 {
                        // Zero-length batch array: no registers.
                    } else if self.reset_comb {
                        out.push_str(&format!(
                            "            {}_count_q <= {}_count_rd;\n",
                            field.name, field.name
                        ));
                        if elem.width() > 0 && *cap > 0 && self.commit_payload_writes.contains(&field.name) {
                            out.push_str(&format!(
                                "            {}_entries_q <= {}_entries_rd;\n",
                                field.name, field.name
                            ));
                        }
                    } else {
                        let z = self.zero_lit(Ty::count_width(*cap) * *len as u32);
                        out.push_str(&format!("            {}_count_q <= {z};\n", field.name));
                    }
                }
                _ => {}
            }
        }
        out.push_str("        end else begin\n");
        for field in &self.model.fields {
            match &field.shape {
                Shape::State { ty, poison, .. } => {
                    if state_payload_width(ty) > 0 {
                        out.push_str(&format!(
                            "            {}_q <= {}_d;\n",
                            field.name, field.name
                        ));
                    }
                    if *poison && poison_init_width(ty) > 0 {
                        out.push_str(&format!(
                            "            {}_init_q <= {}_init_d;\n",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Pending { elem, len, .. } => {
                    if *len > 0 {
                        out.push_str(&format!(
                            "            {}_valid_q <= {}_valid_d;\n",
                            field.name, field.name
                        ));
                    }
                    if elem.width() > 0 && *len > 0 {
                        out.push_str(&format!(
                            "            {}_payload_q <= {}_payload_d;\n",
                            field.name, field.name
                        ));
                    }
                }
                Shape::Batch { elem, cap, len, .. } => {
                    if *len > 0 {
                        out.push_str(&format!(
                            "            {}_count_q <= {}_count_d;\n",
                            field.name, field.name
                        ));
                    }
                    if elem.width() > 0 && *cap > 0 && *len > 0 {
                        out.push_str(&format!(
                            "            {}_entries_q <= {}_entries_d;\n",
                            field.name, field.name
                        ));
                    }
                }
                _ => {}
            }
        }
        out.push_str("        end\n    end\n");
        if !self.assert_temps.is_empty() || !self.reset_assert_temps.is_empty() {
            // Sampling block, grouped by fault class (stable
            // within a class: program/lowering order). Grouping
            // only reorders which simultaneous fault $fatals
            // first; every temp is asserted every cycle.
            fn grouped(temps: &[AssertTemp]) -> Vec<&AssertTemp> {
                let mut idx: Vec<usize> = (0..temps.len()).collect();
                idx.sort_by(|&a, &b| {
                    temps[a]
                        .class
                        .cmp(&temps[b].class)
                        .then_with(|| a.cmp(&b))
                });
                idx.into_iter().map(|i| &temps[i]).collect()
            }
            // VPP: double backtick escapes to a native Verilog
            // ifdef in the preprocessed output.
            out.push_str(if self.is_vpp() {
                "\n``ifdef RATCHET_SV_ASSERT\n"
            } else {
                "\n`ifdef RATCHET_SV_ASSERT\n"
            });
            // rst is the async reset of the register block and
            // the synchronous sample gate here (edge-aligned
            // reset); that dual use is the design, not a bug.
            out.push_str("    /*verilator lint_off SYNCASYNCNET*/\n");
            if !self.assert_temps.is_empty() {
                out.push_str(if self.is_vpp() {
                    "    always @(posedge clk) begin\n        if (!rst) begin\n"
                } else {
                    "    always_ff @(posedge clk) begin\n        if (!rst) begin\n"
                });
                let mut cur_class = "";
                for t in grouped(&self.assert_temps) {
                    if t.class != cur_class {
                        cur_class = &t.class;
                        out.push_str(&format!("            // fault class: {cur_class}\n"));
                    }
                    // A backtick in a $fatal string is a VPP
                    // directive, not text: sanitize in VPP only.
                    let label = if self.is_vpp() {
                        t.label.replace('"', "'").replace('`', "'")
                    } else {
                        t.label.replace('"', "'")
                    };
                    if self.is_vpp() {
                        out.push_str(&format!(
                            "            if (!{}) $fatal(1, \"ratchet-sv fault [{}]: {label}\");\n",
                            t.name, t.class
                        ));
                    } else {
                        out.push_str(&format!(
                            "            assert ({}) else $fatal(1, \"ratchet-sv fault [{}]: {label}\");\n            if (!{}) $fatal(1, \"ratchet-sv fault [{}]: {label}\");\n",
                            t.name, t.class, t.name, t.class
                        ));
                    }
                }
                out.push_str("        end\n    end\n");
            }
            if !self.reset_assert_temps.is_empty() {
                // Initial-COMMIT faults, sampled while rst is held:
                // the reset comb inputs are the exact values the
                // first CL COMMIT sees, so these neither fire
                // spuriously at reset nor repeat after it.
                out.push_str(if self.is_vpp() {
                    "    always @(posedge clk) begin\n        if (rst) begin\n"
                } else {
                    "    always_ff @(posedge clk) begin\n        if (rst) begin\n"
                });
                let mut cur_class = "";
                for t in grouped(&self.reset_assert_temps) {
                    if t.class != cur_class {
                        cur_class = &t.class;
                        out.push_str(&format!("            // fault class: {cur_class}\n"));
                    }
                    let label = if self.is_vpp() {
                        t.label.replace('"', "'").replace('`', "'")
                    } else {
                        t.label.replace('"', "'")
                    };
                    if self.is_vpp() {
                        out.push_str(&format!(
                            "            if (!{}) $fatal(1, \"ratchet-sv fault (initial commit) [{}]: {label}\");\n",
                            t.name, t.class
                        ));
                    } else {
                        out.push_str(&format!(
                            "            assert ({}) else $fatal(1, \"ratchet-sv fault (initial commit) [{}]: {label}\");\n            if (!{}) $fatal(1, \"ratchet-sv fault (initial commit) [{}]: {label}\");\n",
                            t.name, t.class, t.name, t.class
                        ));
                    }
                }
                out.push_str("        end\n    end\n");
            }
            out.push_str("    /*verilator lint_on SYNCASYNCNET*/\n");
            out.push_str(if self.is_vpp() { "``endif\n" } else { "`endif\n" });
        }
        out.push_str("\nendmodule\n");
        if self.is_vpp() {
            out.push_str("/*verilator lint_on UNOPTFLAT*/\n");
        }
        // Bind-policy probe layers (Q8): one bind module per
        // layer observing the internal probe wires.
        let mut bind_layers: Vec<String> = Vec::new();
        for pp in &self.probe_ports {
            if pp.policy == crate::ProbePolicy::Bind
                && !bind_layers.contains(&pp.layer)
            {
                bind_layers.push(pp.layer.clone());
            }
        }
        for layer in &bind_layers {
            let ports: Vec<&crate::ProbePort> = self
                .probe_ports
                .iter()
                .filter(|pp| pp.policy == crate::ProbePolicy::Bind && &pp.layer == layer)
                .collect();
            out.push_str(&format!(
                "\n// Probe bind layer={layer} (observation only).\nmodule {module_name}_probe_{layer} (\n"
            ));
            let decls: Vec<String> = ports
                .iter()
                .map(|pp| format!("    input {} {}", logic_decl(pp.width), pp.name))
                .collect();
            out.push_str(&decls.join(",\n"));
            out.push_str("\n);\nendmodule\n");
            let conns: Vec<String> = ports
                .iter()
                .map(|pp| format!(".{}({}_w)", pp.name, pp.name))
                .collect();
            out.push_str(&format!(
                "bind {module_name} {module_name}_probe_{layer} u_probe_{layer} ({});\n",
                conns.join(", ")
            ));
        }
        if !self.is_vpp() {
            out.push_str("`default_nettype wire\n");
        }
        Ok(out)
    }
}

/// `self.<field>` / `self.<field>[<literal>]` place of an `rw`
/// probe target (Q7), as (field, index).
fn probe_target_place(expr: &Expr) -> Option<(String, Option<usize>)> {
    match expr {
        Expr::Field(fe) => {
            let syn::Member::Named(m) = &fe.member else {
                return None;
            };
            match &*fe.base {
                Expr::Path(p) if p.path.is_ident("self") => {
                    Some((m.to_string(), None))
                }
                _ => None,
            }
        }
        Expr::Index(ie) => {
            let idx = match &*ie.index {
                Expr::Lit(l) => match &l.lit {
                    syn::Lit::Int(i) => i.base10_parse::<usize>().ok()?,
                    _ => return None,
                },
                _ => return None,
            };
            let (name, None) = probe_target_place(&ie.expr)? else {
                return None;
            };
            Some((name, Some(idx)))
        }
        _ => None,
    }
}

fn cost_comment(cost: &CostReport) -> String {
    if cost.sites.is_empty() {
        return "// div/mod cost: none\n".to_string();
    }
    let mut s = format!(
        "// div/mod cost report (D4): {} site(s)\n",
        cost.sites.len()
    );
    for site in &cost.sites {
        s.push_str(&format!(
            "//   {}: {} {} ({} bits, divisor {})\n",
            site.action,
            site.op.name(),
            site.source,
            site.operand_width
                .map(|w| w.to_string())
                .unwrap_or_else(|| "?".to_string()),
            match site.divisor_const {
                Some(true) => "const",
                Some(false) => "dynamic",
                None => "unknown",
            }
        ));
    }
    s
}

/// Emit one component. Two passes when the component has caller
/// sites: the first pass counts expanded caller instances per
/// field (bounded loop/helper/callee-site repetition), the
/// second names port groups with the true total (suffix only
/// when the field has more than one instance/textual site, as
/// before). Blackbox shells and caller-free components emit in
/// one pass.
pub fn emit_component(world: &World, cfg: &EmitConfig) -> Result<Emitted, EmitError> {
    let first = emit_component_pass(world, cfg, None)?;
    if first.shapes.contains("blackbox-shell")
        || !first.ports.iter().any(|g| g.kind == PortKind::Caller)
    {
        return Ok(first);
    }
    let mut totals: HashMap<String, usize> = HashMap::new();
    for g in &first.ports {
        if g.kind == PortKind::Caller {
            let n = g.site_index.map(|i| i + 1).unwrap_or(1);
            let e = totals.entry(g.name.clone()).or_insert(0);
            *e = (*e).max(n);
        }
    }
    emit_component_pass(world, cfg, Some(&totals))
}

fn emit_component_pass(
    world: &World,
    cfg: &EmitConfig,
    totals: Option<&HashMap<String, usize>>,
) -> Result<Emitted, EmitError> {
    // Component type alias (`BufferCL<T> = PipeValidCL<T>`, the
    // CRC catalog aliases `Crc32IsoHdlcCL = CrcProcessorCL<..>`):
    // resolve to the target component, mapping alias arguments
    // onto the target's generic parameters in declaration order.
    // Explicit cfg specialization wins over alias-derived values;
    // the module defaults to the alias name.
    if !world.structs.contains_key(&cfg.component) {
        if let Some(alias_ty) = world.aliases.get(&cfg.component).cloned() {
            let mut effective = cfg.clone();
            let mut alias_name = cfg.component.clone();
            let mut target_ty = alias_ty;
            for _ in 0..8 {
                let (head, args, consts) = type_head(&target_ty).ok_or_else(|| {
                    EmitError(format!(
                        "component alias {alias_name}: target is not a named component type"
                    ))
                })?;
                if world.structs.contains_key(&head) {
                    let def = &world.structs[&head];
                    // Interleaved generic arguments in source order.
                    let mut ordered: Vec<syn::GenericArgument> = Vec::new();
                    if let Type::Path(p) = &target_ty {
                        if let syn::PathArguments::AngleBracketed(ab) =
                            &p.path.segments.last().unwrap().arguments
                        {
                            ordered = ab.args.iter().cloned().collect();
                        }
                    }
                    let _ = (args, consts);
                    let params: Vec<&syn::GenericParam> = def
                        .generics
                        .params
                        .iter()
                        .filter(|p| !matches!(p, syn::GenericParam::Lifetime(_)))
                        .collect();
                    if ordered.len() != params.len() {
                        return err(format!(
                            "component alias {alias_name}: {} generic arguments for {} parameters of {head}",
                            ordered.len(),
                            params.len()
                        ));
                    }
                    let resolver = Resolver { world, cfg };
                    let empty = Subst::default();
                    for (param, arg) in params.iter().zip(ordered.iter()) {
                        match (param, arg) {
                            (
                                syn::GenericParam::Type(t),
                                syn::GenericArgument::Type(at),
                            ) => {
                                // `PipeValidCL<T>`: the alias
                                // parameter name is the cfg key.
                                let text = match at {
                                    Type::Path(p)
                                        if p.path.segments.len() == 1
                                            && matches!(
                                                p.path.segments[0].arguments,
                                                syn::PathArguments::None
                                            ) =>
                                    {
                                        let name =
                                            p.path.segments[0].ident.to_string();
                                        cfg.type_params
                                            .get(&name)
                                            .cloned()
                                            .unwrap_or_else(|| name)
                                    }
                                    other => other.to_token_stream().to_string(),
                                };
                                effective
                                    .type_params
                                    .entry(t.ident.to_string())
                                    .or_insert(text);
                            }
                            (
                                syn::GenericParam::Const(c),
                                syn::GenericArgument::Const(e),
                            ) => {
                                let v = resolver.const_eval(e, &empty).ok_or_else(|| {
                                    EmitError(format!(
                                        "component alias {alias_name}: const argument `{}` is not an elaboration constant",
                                        e.to_token_stream()
                                    ))
                                })?;
                                effective
                                    .const_params
                                    .entry(c.ident.to_string())
                                    .or_insert(v as i64);
                            }
                            (
                                syn::GenericParam::Const(c),
                                syn::GenericArgument::Type(at),
                            ) => {
                                // Bare const ident as type argument.
                                let name = match at {
                                    Type::Path(p) if p.path.segments.len() == 1 => {
                                        p.path.segments[0].ident.to_string()
                                    }
                                    _ => {
                                        return err(format!(
                                            "component alias {alias_name}: unsupported const argument form"
                                        ))
                                    }
                                };
                                let v = cfg.const_params.get(&name).copied().ok_or_else(|| {
                                    EmitError(format!(
                                        "component alias {alias_name}: const generic {name} has no specialization (supply const_params, D6)"
                                    ))
                                })?;
                                effective
                                    .const_params
                                    .entry(c.ident.to_string())
                                    .or_insert(v);
                            }
                            _ => {
                                return err(format!(
                                    "component alias {alias_name}: generic argument kind does not match {head} parameters"
                                ))
                            }
                        }
                    }
                    effective.component = head.clone();
                    if effective.module_name.is_none() {
                        effective.module_name = Some(alias_name.clone());
                    }
                    let mut emitted = emit_component(world, &effective)?;
                    emitted
                        .notes
                        .push(format!("component alias {alias_name} resolved to {head}"));
                    emitted.shapes.insert("component-alias".to_string());
                    return Ok(emitted);
                }
                // Alias to another alias: follow it.
                match world.aliases.get(&head).cloned() {
                    Some(next) => {
                        alias_name = head;
                        target_ty = next;
                    }
                    None => {
                        return err(format!(
                        "component alias {alias_name}: target {head} not found in supplied sources"
                    ))
                    }
                }
            }
            return err(format!(
                "component alias {}: alias chain too deep (cycle?)",
                cfg.component
            ));
        }
    }
    let (model, resolver) = build_model(world, cfg)?;
    {
        let declared: std::collections::BTreeSet<&str> = model
            .fields
            .iter()
            .filter_map(|f| match &f.shape {
                Shape::Probe { layer, .. } => Some(layer.as_str()),
                _ => None,
            })
            .collect();
        for layer in cfg.probe_policy.keys() {
            if !declared.contains(layer.as_str()) {
                return err(format!(
                    "probe policy names undeclared layer `{layer}` on {}; declared layers: [{}] (probe layers, spec §1 Q8/Q9)",
                    cfg.component,
                    declared.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        if model.def.component == Some(SynthClass::Blackbox)
            && cfg
                .probe_policy
                .values()
                .any(|p| *p != crate::ProbePolicy::Strip)
        {
            return err(format!(
                "{} is blackbox: probe ports/bind policy cannot lower a computed expr over an external body; strip probes or emit the synth component (probe layers, spec §1 Q8)",
                cfg.component
            ));
        }
    }
    if model.def.component == Some(SynthClass::Blackbox) {
        return emit_blackbox(world, cfg, &model);
    }
    let scanner = Scanner {
        world,
        comp_name: model.def.name.clone(),
        depth: 0,
    };
    let mut commit_summaries: Vec<(String, BodySummary)> = Vec::new();
    for m in &model.commits {
        let mut sum = scanner.scan_block(&m.block, &HashMap::new(), None);
        class_filter(&mut sum, &model);
        commit_summaries.push((m.name.clone(), sum));
    }
    for i in 0..model.commits.len() {
        for j in (i + 1)..model.commits.len() {
            let a = &commit_summaries[i].1;
            let b = &commit_summaries[j].1;
            for field in &model.fields {
                if field.class != FieldClass::State {
                    continue;
                }
                let aw = a
                    .ops
                    .get(&field.name)
                    .map(|o| o.state_write)
                    .unwrap_or(false);
                let bw = b
                    .ops
                    .get(&field.name)
                    .map(|o| o.state_write)
                    .unwrap_or(false);
                if aw && bw {
                    return err(format!(
                        "state field {} written by two commit blocks ({} and {}): disjointness rule",
                        field.name, model.commits[i].name, model.commits[j].name
                    ));
                }
            }
        }
    }
    let nodes = build_nodes(world, cfg, &model, &resolver)?;
    let order = derive_schedule(cfg, &model, &nodes, &commit_summaries)?;
    let module_name = cfg
        .module_name
        .clone()
        .unwrap_or_else(|| model.def.name.clone());
    let (model2, resolver2) = build_model(world, cfg)?;
    let mut emitter = Emitter {
        world,
        cfg,
        resolver: resolver2,
        model: model2,
        shapes: BTreeSet::new(),
        cost: Vec::new(),
        cost_seen: HashSet::new(),
        ports: Vec::new(),
        caller_sites: HashMap::new(),
        port_assigns: Vec::new(),
        caller_site_order: Vec::new(),
        caller_totals: totals.cloned(),
        caller_textual_seen: HashSet::new(),
        decls: Vec::new(),
        once_defaults: Vec::new(),
        commit_defaults: Vec::new(),
        reset_defaults: Vec::new(),
        assert_temps: Vec::new(),
        reset_assert_temps: Vec::new(),
        reset_comb: !model.commits.is_empty() && !cfg.mutations.break_reset_commit,
        commit_state_writes: BTreeSet::new(),
        commit_payload_writes: BTreeSet::new(),
        counter: 0,
        phase: Phase::Once,
        lines: Vec::new(),
        indent: 0,
        notes: Vec::new(),
        inline_stack: Vec::new(),
        signals: Vec::new(),
        probe_ports: Vec::new(),
        flags_may_set: HashSet::new(),
        cse_cache: HashMap::new(),
        const_cse_cache: HashMap::new(),
        local_epoch: HashMap::new(),
        latency_sim_used: false,
    };
    emitter.shape("async-reset");
    emitter.shape("schedule-versioned-signals");
    emitter.shape("slot-equation");
    if cfg.mutations.break_vis
        || cfg.mutations.break_refill_bubble
        || cfg.mutations.break_slot_equation
        || cfg.mutations.break_reset_commit
    {
        emitter.notes.push(format!(
            "MUTATED emission for gate checking: break_vis={} break_refill_bubble={} break_slot_equation={} break_reset_commit={}",
            cfg.mutations.break_vis, cfg.mutations.break_refill_bubble, cfg.mutations.break_slot_equation, cfg.mutations.break_reset_commit
        ));
    }
    let mut callee_prefixes: Vec<Vec<String>> = Vec::new();
    for m in &model.callees {
        let family = match &m.kind {
            MethodKind::Callee { family, .. } => *family,
            _ => unreachable!(),
        };
        let (arg_ty, ret_ty) = callee_arg_ret(&resolver, m, &model.subst, family)?;
        let sites = cfg.method_sites.get(&m.name).copied().unwrap_or(1);
        if sites == 0 {
            return err(format!("method_sites[{}] must be >= 1", m.name));
        }
        let fam_len = if family {
            family_len(world, cfg, &model, m)?
        } else {
            1
        };
        let mut prefixes = Vec::new();
        for i in 0..fam_len {
            for site in 0..sites {
                let prefix = if family && sites > 1 {
                    format!("{}_{i}_s{site}", m.name)
                } else if family {
                    format!("{}_{i}", m.name)
                } else if sites > 1 {
                    format!("{}_s{site}", m.name)
                } else {
                    m.name.clone()
                };
                emitter.ports.push(PortGroup {
                    prefix: prefix.clone(),
                    kind: PortKind::Callee,
                    name: m.name.clone(),
                    family_index: if family { Some(i) } else { None },
                    caller_index: None,
                    site_index: if sites > 1 { Some(site) } else { None },
                    arg_width: arg_ty.width(),
                    ret_width: ret_ty.width(),
                    arg_type: arg_ty.describe(),
                    ret_type: ret_ty.describe(),
                    rdy_only: false,
                    arg_slices: port_slices(&arg_ty, cfg.expose_versions),
                    ret_slices: port_slices(&ret_ty, cfg.expose_versions),
                });
                prefixes.push(prefix);
            }
        }
        callee_prefixes.push(prefixes);
    }
    emitter.declare_fields();
    emitter.phase = Phase::Once;
    emitter.once_prologue();
    let mut schedule_names: Vec<String> = Vec::new();
    let mut callee_index: HashMap<String, usize> = HashMap::new();
    for (idx, m) in model.callees.iter().enumerate() {
        callee_index.insert(m.name.clone(), idx);
    }
    for &node_idx in &order {
        let node = &nodes[node_idx];
        schedule_names.push(node.name.clone());
        if node.is_callee {
            let idx = callee_index[&node.method.name];
            let sites = cfg
                .method_sites
                .get(&node.method.name)
                .copied()
                .unwrap_or(1);
            let base = node.family_idx.unwrap_or(0) * sites;
            for site in 0..sites {
                let prefix = callee_prefixes[idx][base + site].clone();
                emitter.lower_callee(node, &prefix)?;
            }
        } else {
            emitter.lower_once(node)?;
        }
    }
    for field in &model.fields {
        if field.class == FieldClass::Pending && !field.is_batch() {
            emitter.line(format!(
                "{}_consumed_final = {}_consumed_v;",
                field.name, field.name
            ));
        }
    }
    emitter.lower_probes()?;
    emitter.emit_port_assigns(Phase::Once);
    let once_lines = std::mem::take(&mut emitter.lines);
    emitter.phase = Phase::Commit;
    emitter.commit_prologue();
    for m in &model.commits.clone() {
        emitter.lower_commit(m)?;
    }
    emitter.commit_finalize();
    emitter.emit_port_assigns(Phase::Commit);
    let commit_lines = std::mem::take(&mut emitter.lines);
    // Initial COMMIT: re-lower the commit blocks over reset
    // inputs so async reset loads commit(defaults), matching CL
    // tick 0 (COMMIT before the first ONCE). Without this a
    // pure-state commit transform (e.g. a commit-block counter)
    // diverges by one initial commit.
    let mut reset_lines: Vec<String> = Vec::new();
    if emitter.reset_comb {
        emitter.phase = Phase::ResetCommit;
        emitter.reset_prologue()?;
        for m in &model.commits.clone() {
            emitter.lower_commit(m)?;
        }
        emitter.commit_finalize();
        reset_lines = std::mem::take(&mut emitter.lines);
        emitter.shape("commit-reset-comb");
    }
    let cost = CostReport {
        sites: emitter.cost.clone(),
    };
    emitter.signals = version_signals(&emitter.model, cfg.expose_versions);
    let sv = emitter.assemble(
        &module_name,
        &schedule_names,
        &once_lines,
        &commit_lines,
        &reset_lines,
        &cost,
    )?;
    Ok(Emitted {
        sv,
        dialect: cfg.dialect,
        module_name,
        component: model.def.name.clone(),
        ports: emitter.ports.clone(),
        cost_report: cost,
        shapes: emitter.shapes.clone(),
        schedule: schedule_names,
        notes: emitter.notes.clone(),
        signals: emitter.signals.clone(),
        probe_ports: emitter.probe_ports.clone(),
    })
}

fn emit_blackbox(world: &World, cfg: &EmitConfig, model: &CompModel) -> Result<Emitted, EmitError> {
    let resolver = Resolver { world, cfg };
    let module_name = cfg
        .module_name
        .clone()
        .unwrap_or_else(|| model.def.name.clone());
    let mut port_groups: Vec<PortGroup> = Vec::new();
    let mut stub: Vec<String> = Vec::new();
    // Callee groups: one per method (per family index, per
    // method_sites site). The guard and vis class are obligations
    // of the external body: `ready` must be the guard conjoined
    // with the derived slot/batch-free condition at the callee's
    // schedule point, and `ret` is meaningful when the site fires
    // (valid && ready); the stub drives ret = 0, and a body may
    // drive anything when not firing.
    for m in &model.callees {
        let family = match &m.kind {
            MethodKind::Callee { family, .. } => *family,
            _ => unreachable!(),
        };
        let (arg_ty, ret_ty) = callee_arg_ret(&resolver, m, &model.subst, family)?;
        let sites = cfg.method_sites.get(&m.name).copied().unwrap_or(1);
        if sites == 0 {
            return err(format!("method_sites[{}] must be >= 1", m.name));
        }
        let fam_len = if family {
            family_len(world, cfg, model, m)?
        } else {
            1
        };
        for i in 0..fam_len {
            for site in 0..sites {
                let prefix = if family && sites > 1 {
                    format!("{}_{i}_s{site}", m.name)
                } else if family {
                    format!("{}_{i}", m.name)
                } else if sites > 1 {
                    format!("{}_s{site}", m.name)
                } else {
                    m.name.clone()
                };
                stub.push(format!("    assign {}_ready = 1'b0;", prefix));
                if ret_ty.width() > 0 {
                    stub.push(format!(
                        "    assign {}_ret = {};",
                        prefix,
                        zero_lit(cfg.dialect, ret_ty.width())
                    ));
                }
                port_groups.push(PortGroup {
                    prefix,
                    kind: PortKind::Callee,
                    name: m.name.clone(),
                    family_index: if family { Some(i) } else { None },
                    caller_index: None,
                    site_index: if sites > 1 { Some(site) } else { None },
                    arg_width: arg_ty.width(),
                    ret_width: ret_ty.width(),
                    arg_type: arg_ty.describe(),
                    ret_type: ret_ty.describe(),
                    rdy_only: false,
                    arg_slices: port_slices(&arg_ty, cfg.expose_versions),
                    ret_slices: port_slices(&ret_ty, cfg.expose_versions),
                });
            }
        }
    }
    // Caller groups: one per textual call/try_call/rdy site per
    // caller-array element, exactly as synth lowering assigns
    // them (site indices in CL schedule + program order, rdy
    // sites ready-only). A caller field with no site is a
    // forwarded interface: no shell group, hierarchy wiring
    // exposes it as a top-level callee group instead.
    let sites = blackbox_caller_sites(world, cfg, model)?;
    let mut site_lines: Vec<String> = Vec::new();
    let mut multi_site = false;
    for field in &model.fields {
        if let Shape::Caller {
            arg,
            ret,
            len,
            single,
        } = &field.shape
        {
            let field_sites: Vec<&BlackboxSite> =
                sites.iter().filter(|s| s.field == field.name).collect();
            if field_sites.len() > 1 {
                multi_site = true;
            }
            for (site_idx, site) in field_sites.iter().enumerate() {
                let form = match site.form {
                    CallForm::Call => "call",
                    CallForm::TryCall => "try_call",
                    CallForm::Rdy => "rdy",
                };
                site_lines.push(format!(
                    "//   caller {} site s{site_idx}: {form} in {}",
                    field.name, site.action
                ));
                for elem in 0..*len {
                    let prefix = match (*single, field_sites.len() <= 1) {
                        (true, true) => field.name.clone(),
                        (true, false) => format!("{}_s{site_idx}", field.name),
                        (false, true) => format!("{}_{elem}", field.name),
                        (false, false) => format!("{}_{elem}_s{site_idx}", field.name),
                    };
                    if site.form != CallForm::Rdy {
                        stub.push(format!("    assign {prefix}_valid = 1'b0;"));
                        if arg.width() > 0 {
                            stub.push(format!(
                                "    assign {prefix}_arg = {};",
                                zero_lit(cfg.dialect, arg.width())
                            ));
                        }
                    }
                    port_groups.push(PortGroup {
                        prefix,
                        kind: PortKind::Caller,
                        name: field.name.clone(),
                        family_index: None,
                        caller_index: if *single { None } else { Some(elem) },
                        site_index: if field_sites.len() <= 1 {
                            None
                        } else {
                            Some(site_idx)
                        },
                        arg_width: arg.width(),
                        ret_width: ret.width(),
                        arg_type: arg.describe(),
                        ret_type: ret.describe(),
                        rdy_only: site.form == CallForm::Rdy,
                        arg_slices: port_slices(arg, cfg.expose_versions),
                        ret_slices: port_slices(ret, cfg.expose_versions),
                    });
                }
            }
        }
    }
    let mut out = String::new();
    out.push_str(&format!(
        "// Blackbox shell for {} (D8): port groups generated; replace the stub\n// assigns with the external implementation. Caller port groups are one\n// per textual call/try_call/rdy site (per caller-array element), in CL\n// schedule + program order, as in synth lowering; a rdy site has only\n// its ready input. A site reached from several actions (helper or\n// loop instances) is one group: the external body's instance count\n// is not statically known, so repeated evaluations of one textual\n// site in a cycle must be mutually exclusive. Callee ready/ret are\n// the body's obligation: ready\n// is the guard conjoined with the derived slot/batch-free condition\n// at the callee's schedule point, ret is meaningful when the site\n// fires (valid && ready). Async active-high rst (D9b), edge-aligned\n// equivalence as for synth modules.\n",
        model.def.name
    ));
    if port_groups.iter().any(|g| {
        g.arg_type.contains("f32")
            || g.arg_type.contains("f64")
            || g.ret_type.contains("f32")
            || g.ret_type.contains("f64")
    }) {
        out.push_str(
            "// Float ports are packed IEEE bit patterns (f32 32-bit / f64\n// 64-bit); the external body owns the float compute.\n",
        );
    }
    if !site_lines.is_empty() {
        out.push_str("// Caller sites:\n");
        for line in &site_lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    if cfg.dialect == Dialect::Vpp {
        out.push_str(
            "// VPP dialect (.vpp) shell: DO NOT EDIT the defsl/PPIO port\n// surface -- re-emit from the Ratchet source to reconfigure\n// (widths are baked per specialization). Replace the stub\n// assigns with the external implementation, then run through\n// VPP to obtain Verilog.\n\n",
        );
    } else {
        out.push_str("`timescale 1ns/1ps\n`default_nettype none\n\n");
    }
    out.push_str("/* verilator lint_off UNUSEDSIGNAL */\n");
    out.push_str(&render_module_header(
        &module_name,
        &port_groups,
        &[],
        cfg.dialect,
    ));
    out.push('\n');
    for line in &stub {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("/* verilator lint_on UNUSEDSIGNAL */\n");
    if cfg.dialect == Dialect::Vpp {
        out.push_str("\nendmodule\n");
    } else {
        out.push_str("\nendmodule\n`default_nettype wire\n");
    }
    let mut shapes = BTreeSet::new();
    if cfg.dialect == Dialect::Vpp {
        shapes.insert("vpp-dialect".to_string());
    }
    shapes.insert("blackbox-shell".to_string());
    shapes.insert("async-reset".to_string());
    if multi_site {
        shapes.insert("blackbox-caller-sites".to_string());
    }
    Ok(Emitted {
        sv: out,
        dialect: cfg.dialect,
        module_name,
        component: model.def.name.clone(),
        ports: port_groups,
        cost_report: CostReport { sites: Vec::new() },
        shapes,
        schedule: Vec::new(),
        notes: vec![
            "blackbox: body is external; stub assigns keep the shell elaborable".to_string(),
        ],
        signals: Vec::new(),
        probe_ports: Vec::new(),
    })
}

// ===================== leaf-binding table (C3) =====================
//
// Boundary-state leaf -> schedule-versioned signal expressions.
// Leaf spelling mirrors the formal encoder's census (`count`,
// `push_req.valid`, `data[0]`, `data.init[0]`, `push_batch.len`,
// `req[0].payload`, `val_next.value`); packed-layout slicing
// mirrors the lowering above (struct/tuple/option/enum MSB-first
// with enum payload right-aligned; array/slot/batch/next
// elements LSB-first, element 0 at the LSB end).

fn sanitize_leaf(leaf: &str) -> String {
    leaf.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect()
}

fn slice_expr(signal: &str, hi: u32, lo: u32, total: u32) -> String {
    if lo == 0 && hi + 1 == total {
        signal.to_string()
    } else if hi == lo {
        format!("{signal}[{hi}]")
    } else {
        format!("{signal}[{hi}:{lo}]")
    }
}

/// Leaves of a packed value type within `signal[hi:lo]`:
/// (suffix, expression, width, leaf hi, leaf lo, enum
/// variant count on a tag leaf else 0). Zero-width leaves
/// are omitted, matching the formal census, except a
/// single-variant enum tag, which is carried as a
/// constant-zero leaf with `lo == hi + 1` (no packed bits).
type LeafPart = (String, String, u32, u32, u32, u32);

fn ty_leaves(
    ty: &Ty,
    signal: &str,
    hi: u32,
    lo: u32,
    total: u32,
    out: &mut Vec<LeafPart>,
) {
    let w = hi + 1 - lo;
    match ty {
        Ty::Unit | Ty::Caller(..) | Ty::ProbeVal(..) => {}
        Ty::Bool | Ty::Int { .. } | Ty::Bits { .. } | Ty::Float { .. } | Ty::Usize | Ty::Isize => {
            if w > 0 {
                out.push((String::new(), slice_expr(signal, hi, lo, total), w, hi, lo, 0));
            }
        }
        Ty::Struct { fields, .. } => {
            let mut off = 0u32;
            for (name, ft) in fields {
                let fw = ft.width();
                if fw > 0 {
                    let mut sub = Vec::new();
                    ty_leaves(ft, signal, hi - off, hi - off + 1 - fw, total, &mut sub);
                    for (sfx, e, sw, shi, slo, sv) in sub {
                        out.push((format!(".{name}{sfx}"), e, sw, shi, slo, sv));
                    }
                }
                off += fw;
            }
        }
        Ty::Tuple(elems) => {
            let mut off = 0u32;
            for (i, et) in elems.iter().enumerate() {
                let ew = et.width();
                if ew > 0 {
                    let mut sub = Vec::new();
                    ty_leaves(et, signal, hi - off, hi - off + 1 - ew, total, &mut sub);
                    for (sfx, e, sw, shi, slo, sv) in sub {
                        out.push((format!(".{i}{sfx}"), e, sw, shi, slo, sv));
                    }
                }
                off += ew;
            }
        }
        Ty::Array(elem, n) => {
            let ew = elem.width();
            for i in 0..*n {
                if ew == 0 {
                    break;
                }
                let elo = lo + i as u32 * ew;
                let mut sub = Vec::new();
                ty_leaves(elem, signal, elo + ew - 1, elo, total, &mut sub);
                for (sfx, e, sw, shi, slo, sv) in sub {
                    out.push((format!("[{i}]{sfx}"), e, sw, shi, slo, sv));
                }
            }
        }
        Ty::Option(elem) => {
            out.push((".is_some".into(), slice_expr(signal, hi, hi, total), 1, hi, hi, 0));
            let ew = elem.width();
            if ew > 0 {
                let mut sub = Vec::new();
                ty_leaves(elem, signal, hi - 1, lo, total, &mut sub);
                for (sfx, e, sw, shi, slo, sv) in sub {
                    out.push((format!(".value{sfx}"), e, sw, shi, slo, sv));
                }
            }
        }
        Ty::Enum { variants, .. } => {
            let (tag_w, payload_w) = ty.enum_parts().unwrap_or((0, 0));
            if tag_w > 0 {
                out.push((
                    ".tag".into(),
                    slice_expr(signal, hi, hi + 1 - tag_w, total),
                    tag_w,
                    hi,
                    hi + 1 - tag_w,
                    variants.len() as u32,
                ));
            } else {
                // Single variant: no tag bits in SV; the formal
                // census still carries an 8-bit tag leaf (0).
                out.push((".tag".into(), "1'b0".into(), 1, hi, hi + 1, 1));
            }
            for (i, (_, payload)) in variants.iter().enumerate() {
                let used: u32 = payload.iter().map(|t| t.width()).sum();
                // Payload right-aligned below the tag.
                let mut off = tag_w + (payload_w - used);
                for (j, pt) in payload.iter().enumerate() {
                    let pw = pt.width();
                    if pw > 0 {
                        let mut sub = Vec::new();
                        ty_leaves(pt, signal, hi - off, hi - off + 1 - pw, total, &mut sub);
                        for (sfx, e, sw, shi, slo, sv) in sub {
                            out.push((format!(".v{i}.{j}{sfx}"), e, sw, shi, slo, sv));
                        }
                    }
                    off += pw;
                }
            }
        }
        Ty::Pending(elem) => {
            out.push((".valid".into(), slice_expr(signal, hi, hi, total), 1, hi, hi, 0));
            let ew = elem.width();
            if ew > 0 {
                let mut sub = Vec::new();
                ty_leaves(elem, signal, hi - 1, lo, total, &mut sub);
                for (sfx, e, sw, shi, slo, sv) in sub {
                    out.push((format!(".payload{sfx}"), e, sw, shi, slo, sv));
                }
            }
        }
        Ty::Next(elem) => {
            out.push((".valid".into(), slice_expr(signal, hi, hi, total), 1, hi, hi, 0));
            let ew = elem.width();
            if ew > 0 {
                let mut sub = Vec::new();
                ty_leaves(elem, signal, hi - 1, lo, total, &mut sub);
                for (sfx, e, sw, shi, slo, sv) in sub {
                    out.push((format!(".value{sfx}"), e, sw, shi, slo, sv));
                }
            }
        }
        Ty::Poison(elem) => {
            out.push((".init".into(), slice_expr(signal, hi, hi, total), 1, hi, hi, 0));
            let ew = elem.width();
            if ew > 0 {
                let mut sub = Vec::new();
                ty_leaves(elem, signal, hi - 1, lo, total, &mut sub);
                for (sfx, e, sw, shi, slo, sv) in sub {
                    out.push((format!(".value{sfx}"), e, sw, shi, slo, sv));
                }
            }
        }
        Ty::Batch(elem, cap) | Ty::Drain(elem, cap) | Ty::Slice(elem, cap)
        | Ty::Iter(elem, cap) => {
            let cw = Ty::count_width(*cap);
            out.push((
                ".len".into(),
                slice_expr(signal, hi, hi + 1 - cw, total),
                cw,
                hi,
                hi + 1 - cw,
                0,
            ));
            let ew = elem.width();
            for j in 0..*cap {
                if ew == 0 {
                    break;
                }
                let elo = lo + j as u32 * ew;
                let mut sub = Vec::new();
                ty_leaves(elem, signal, elo + ew - 1, elo, total, &mut sub);
                for (sfx, e, sw, shi, slo, sv) in sub {
                    out.push((format!(".entry[{j}]{sfx}"), e, sw, shi, slo, sv));
                }
            }
        }
    }
}

/// Leaf slices of a packed port type, for packed-slice
/// binding. Empty unless `expose` (the `expose_versions`
/// additive mode) and for a unit type. A single-variant
/// enum tag occupies no bits and gets no slice.
pub fn port_slices(ty: &Ty, expose: bool) -> Vec<PortSlice> {
    let w = ty.width();
    if !expose || w == 0 {
        return Vec::new();
    }
    let mut leaves = Vec::new();
    ty_leaves(ty, "port", w - 1, 0, w, &mut leaves);
    leaves
        .into_iter()
        .filter(|(_, _, _, hi, lo, _)| lo <= hi)
        .map(|(suffix, _, _, hi, lo, enum_variants)| PortSlice {
            suffix,
            hi,
            lo,
            enum_variants,
        })
        .collect()
}

fn phase_signal(expr: String, width: u32) -> Option<PhaseSignal> {
    Some(PhaseSignal {
        expr,
        width,
        obs: None,
    })
}

/// Build the leaf-binding table for one component model.
/// When `expose` is set, each phase also names its observation
/// output port (`obs_<leaf>_<phase>`, deduplicated).
pub fn version_signals(model: &CompModel, expose: bool) -> Vec<VersionSignal> {
    let mut out: Vec<VersionSignal> = Vec::new();
    for field in &model.fields {
        match &field.shape {
            Shape::State { ty, poison, uninit, .. } => {
                let payload_ty = state_payload_ty(ty);
                let w = payload_ty.width();
                if w > 0 {
                    // Leaves per phase signal; suffix sets agree.
                    let mut per_phase: Vec<Vec<LeafPart>> = Vec::new();
                    for sig in [
                        format!("{}_q", field.name),
                        format!("{}_c", field.name),
                        format!("{}_d", field.name),
                    ] {
                        let mut leaves = Vec::new();
                        ty_leaves(&payload_ty, &sig, w - 1, 0, w, &mut leaves);
                        per_phase.push(leaves);
                    }
                    for (idx, (sfx, qe, qw, _, _, _)) in per_phase[0].iter().enumerate() {
                        let ce = per_phase[1][idx].1.clone();
                        let de = per_phase[2][idx].1.clone();
                        out.push(VersionSignal {
                            leaf: format!("{}{sfx}", field.name),
                            class: LeafClass::State,
                            uninit: *uninit || *poison,
                            q: phase_signal(qe.clone(), *qw),
                            // ONCE does not write state: the
                            // end-of-ONCE version is q itself.
                            v: phase_signal(qe.clone(), *qw),
                            c: phase_signal(ce, *qw),
                            d: phase_signal(de, *qw),
                        });
                    }
                }
                if *poison {
                    let iw = poison_init_width(ty);
                    let array_len = match ty {
                        Ty::Array(_, n) => Some(*n),
                        _ => None,
                    };
                    match array_len {
                        Some(n) => {
                            for i in 0..n {
                                let mk = |sig: &str| {
                                    phase_signal(
                                        slice_expr(sig, i as u32, i as u32, iw),
                                        1,
                                    )
                                };
                                out.push(VersionSignal {
                                    leaf: format!("{}.init[{i}]", field.name),
                                    class: LeafClass::PoisonInit,
                                    uninit: false,
                                    q: mk(&format!("{}_init_q", field.name)),
                                    v: mk(&format!("{}_init_q", field.name)),
                                    c: mk(&format!("{}_init_c", field.name)),
                                    d: mk(&format!("{}_init_d", field.name)),
                                });
                            }
                        }
                        None => {
                            let mk = |sig: &str| phase_signal(sig.to_string(), 1);
                            out.push(VersionSignal {
                                leaf: format!("{}.init", field.name),
                                class: LeafClass::PoisonInit,
                                uninit: false,
                                q: mk(&format!("{}_init_q", field.name)),
                                v: mk(&format!("{}_init_q", field.name)),
                                c: mk(&format!("{}_init_c", field.name)),
                                d: mk(&format!("{}_init_d", field.name)),
                            });
                        }
                    }
                }
            }
            Shape::Pending { elem, len, single } => {
                let ew = elem.width();
                for i in 0..*len {
                    let prefix = if *single {
                        field.name.clone()
                    } else {
                        format!("{}[{i}]", field.name)
                    };
                    let bit = |sig: &str| {
                        phase_signal(
                            slice_expr(sig, i as u32, i as u32, *len as u32),
                            1,
                        )
                    };
                    out.push(VersionSignal {
                        leaf: format!("{prefix}.valid"),
                        class: LeafClass::SlotValid,
                        uninit: false,
                        q: bit(&format!("{}_valid_q", field.name)),
                        v: bit(&format!("{}_valid_v", field.name)),
                        c: bit(&format!("{}_valid_c", field.name)),
                        d: bit(&format!("{}_valid_d", field.name)),
                    });
                    out.push(VersionSignal {
                        leaf: format!("{prefix}.consumed"),
                        class: LeafClass::SlotConsumed,
                        uninit: false,
                        q: None,
                        v: bit(&format!("{}_consumed_v", field.name)),
                        c: bit(&format!("{}_consumed_c", field.name)),
                        d: None,
                    });
                    if ew > 0 {
                        let total = ew * *len as u32;
                        let elo = i as u32 * ew;
                        let mut per_phase: Vec<Vec<LeafPart>> = Vec::new();
                        for sig in [
                            format!("{}_payload_q", field.name),
                            format!("{}_payload_v", field.name),
                            format!("{}_payload_c", field.name),
                            format!("{}_payload_d", field.name),
                        ] {
                            let mut leaves = Vec::new();
                            ty_leaves(elem, &sig, elo + ew - 1, elo, total, &mut leaves);
                            per_phase.push(leaves);
                        }
                        for (idx, (sfx, qe, qw, _, _, _)) in per_phase[0].iter().enumerate() {
                            out.push(VersionSignal {
                                leaf: format!("{prefix}.payload{sfx}"),
                                class: LeafClass::SlotPayload,
                                uninit: true,
                                q: phase_signal(qe.clone(), *qw),
                                v: phase_signal(per_phase[1][idx].1.clone(), *qw),
                                c: phase_signal(per_phase[2][idx].1.clone(), *qw),
                                d: phase_signal(per_phase[3][idx].1.clone(), *qw),
                            });
                        }
                    }
                }
            }
            Shape::Batch { elem, cap, len, single } => {
                let cw = Ty::count_width(*cap);
                let ew = elem.width();
                for i in 0..*len {
                    let prefix = if *single {
                        field.name.clone()
                    } else {
                        format!("{}[{i}]", field.name)
                    };
                    let count = |sig: &str, width: u32| {
                        let lo = i as u32 * width;
                        phase_signal(
                            slice_expr(sig, lo + width - 1, lo, width * *len as u32),
                            width,
                        )
                    };
                    out.push(VersionSignal {
                        leaf: format!("{prefix}.len"),
                        class: LeafClass::BatchLen,
                        uninit: false,
                        q: count(&format!("{}_count_q", field.name), cw),
                        v: count(&format!("{}_count_v", field.name), cw + 1),
                        c: count(&format!("{}_count_c", field.name), cw + 1),
                        d: count(&format!("{}_count_d", field.name), cw),
                    });
                    if ew > 0 && *cap > 0 {
                        let total = ew * *cap as u32 * *len as u32;
                        for j in 0..*cap {
                            let elo = (i * *cap + j) as u32 * ew;
                            let mut per_phase: Vec<Vec<LeafPart>> =
                                Vec::new();
                            for sig in [
                                format!("{}_entries_q", field.name),
                                format!("{}_entries_v", field.name),
                                format!("{}_entries_c", field.name),
                                format!("{}_entries_d", field.name),
                            ] {
                                let mut leaves = Vec::new();
                                ty_leaves(
                                    elem,
                                    &sig,
                                    elo + ew - 1,
                                    elo,
                                    total,
                                    &mut leaves,
                                );
                                per_phase.push(leaves);
                            }
                            for (idx, (sfx, qe, qw, _, _, _)) in
                                per_phase[0].iter().enumerate()
                            {
                                out.push(VersionSignal {
                                    leaf: format!("{prefix}.entry[{j}]{sfx}"),
                                    class: LeafClass::BatchEntry,
                                    uninit: true,
                                    q: phase_signal(qe.clone(), *qw),
                                    v: phase_signal(
                                        per_phase[1][idx].1.clone(),
                                        *qw,
                                    ),
                                    c: phase_signal(
                                        per_phase[2][idx].1.clone(),
                                        *qw,
                                    ),
                                    d: phase_signal(
                                        per_phase[3][idx].1.clone(),
                                        *qw,
                                    ),
                                });
                            }
                        }
                    }
                }
            }
            Shape::Next { elem, len, single, .. } => {
                let ew = elem.width();
                for i in 0..*len {
                    let prefix = if *single {
                        field.name.clone()
                    } else {
                        format!("{}[{i}]", field.name)
                    };
                    let bit = |sig: &str| {
                        phase_signal(
                            slice_expr(sig, i as u32, i as u32, *len as u32),
                            1,
                        )
                    };
                    out.push(VersionSignal {
                        leaf: format!("{prefix}.valid"),
                        class: LeafClass::NextValid,
                        uninit: false,
                        q: None,
                        v: bit(&format!("{}_valid_v", field.name)),
                        c: bit(&format!("{}_valid_c", field.name)),
                        d: None,
                    });
                    if ew > 0 {
                        let total = ew * *len as u32;
                        let elo = i as u32 * ew;
                        let mut per_phase: Vec<Vec<LeafPart>> = Vec::new();
                        for sig in [
                            format!("{}_value_v", field.name),
                            format!("{}_value_c", field.name),
                        ] {
                            let mut leaves = Vec::new();
                            ty_leaves(elem, &sig, elo + ew - 1, elo, total, &mut leaves);
                            per_phase.push(leaves);
                        }
                        for (idx, (sfx, ve, vw, _, _, _)) in per_phase[0].iter().enumerate() {
                            out.push(VersionSignal {
                                leaf: format!("{prefix}.value{sfx}"),
                                class: LeafClass::NextValue,
                                uninit: true,
                                q: None,
                                v: phase_signal(ve.clone(), *vw),
                                c: phase_signal(per_phase[1][idx].1.clone(), *vw),
                                d: None,
                            });
                        }
                    }
                }
            }
            Shape::Caller { .. } | Shape::Plain { .. } | Shape::Probe { .. } | Shape::Ghost { .. } => {}
        }
    }
    if expose {
        let mut used: HashSet<String> = HashSet::new();
        for sig in &mut out {
            for (phase, slot) in [
                ("q", &mut sig.q),
                ("v", &mut sig.v),
                ("c", &mut sig.c),
                ("d", &mut sig.d),
            ] {
                if let Some(ps) = slot {
                    let base = format!("obs_{}_{phase}", sanitize_leaf(&sig.leaf));
                    let mut name = base.clone();
                    let mut n = 2;
                    while !used.insert(name.clone()) {
                        name = format!("{base}_{n}");
                        n += 1;
                    }
                    ps.obs = Some(name);
                }
            }
        }
    }
    out
}
