//! UCIS 1.0 XML schema validation.
//!
//! The Accellera Unified Coverage Interoperability
//! Standard (UCIS) 1.0 prints its XML schema in section
//! 9.14 of the standard but publishes no schema file.
//! The schema vendored beside this module
//! (`ucis-1.0.xsd`, Apache-2.0, notices in its header)
//! is the machine-readable copy of that schema: derived
//! from `ucis/UCIS.xsd` in Accellera's fc4sc project
//! with the four later changes there reverted to the
//! standard text. It is the source of truth here --
//! [`validate_ucis_xml`] parses the vendored schema and
//! validates a document against it, so the check cannot
//! drift from the schema the way a hand-coded shape
//! list would.
//!
//! The validator implements the XSD subset the UCIS
//! schema uses: complex types with sequence/choice
//! particles and occurrence bounds, attribute groups,
//! required/optional attributes, one enumeration
//! restriction, mixed content (`USER_ATTR`), namespace
//! qualification (`targetNamespace="UCIS"`,
//! `elementFormDefault="qualified"`), and the built-in
//! simple types the schema names. Anything outside
//! that subset in a schema refuses by name rather than
//! being silently ignored. It is not a general XSD
//! engine and does not claim to be.
//!
//! Both UCIS exporters (functional covergroups in
//! `coverage`, code coverage in `code_coverage`) emit
//! documents this validator accepts; the test suite
//! gates that, and mutation controls (dropped
//! namespace, dropped `writtenTime`, a `name` attribute
//! on `coverpointBin`, reordered sections, a bad
//! `userAttr` type) refuse by name.

use crate::crg::CrgError;
use std::collections::{BTreeMap, BTreeSet};

type Res<T> = Result<T, CrgError>;

fn refused<T>(msg: String) -> Res<T> {
    Err(CrgError::Refused(msg))
}

/// The vendored UCIS 1.0 XML schema (Apache-2.0; see
/// the header in the file for provenance).
pub const UCIS_XSD: &str = include_str!("ucis-1.0.xsd");

// ---------------------------------------------------------------------
// Shared export prolog
// ---------------------------------------------------------------------

fn xml_attr(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {
                out.push_str(&format!("&#{};", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

/// Current UTC time as an `xs:dateTime` (`...Z`), from
/// the system clock; no date/time dependency. The
/// schema requires `writtenTime` on the root and `date`
/// on the history node.
pub(crate) fn ucis_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (days, tod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Root open tag (namespace-qualified, `writtenTime`
/// required by the schema), one `sourceFiles` element
/// per source file (the schema type is a single
/// `SOURCE_FILE`, repeated -- there is no wrapper), and
/// the single `historyNodes` element with every
/// required attribute. `written` is one timestamp
/// shared by root and history node.
pub(crate) fn ucis_prolog(source_files: &[(u64, &str)], written: &str) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!(
        "<UCIS xmlns=\"UCIS\" ucisVersion=\"1.0\" \
         writtenBy=\"ratchet-formal\" writtenTime=\"{written}\">\n"
    ));
    for (id, name) in source_files {
        out.push_str(&format!(
            "  <sourceFiles id=\"{id}\" fileName=\"{}\"/>\n",
            xml_attr(name)
        ));
    }
    out.push_str(&format!(
        "  <historyNodes historyNodeId=\"1\" \
         logicalName=\"ratchet\" kind=\"TEST\" \
         testStatus=\"true\" date=\"{written}\" \
         toolCategory=\"formal\" ucisVersion=\"1.0\" \
         vendorId=\"ratchet\" vendorTool=\"ratchet-formal\" \
         vendorToolVersion=\"{}\"/>\n",
        env!("CARGO_PKG_VERSION")
    ));
    out
}

// ---------------------------------------------------------------------
// Minimal XML parser (elements, attributes, text,
// comments, processing instructions, CDATA, entities,
// namespace resolution). Refuses by name outside that.
// ---------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Node {
    /// Local name (prefix stripped).
    name: String,
    /// Resolved namespace URI, if any.
    ns: Option<String>,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
    fn child_elems<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a Node> + 'a {
        let name = name.to_string();
        self.children.iter().filter(move |c| c.name == name)
    }
}

struct XmlParser<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn err<T>(&self, what: &str) -> Res<T> {
        refused(format!("ucis xml: {what} at byte {}", self.pos))
    }
    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }
    fn starts(&self, p: &str) -> bool {
        self.s[self.pos..].starts_with(p)
    }
    fn bump(&mut self, n: usize) {
        self.pos += n;
    }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.pos += self.peek().unwrap().len_utf8();
        }
    }
    fn name(&mut self) -> Res<String> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_alphanumeric() || matches!(c, '_'|'-'|'.'|':')) {
            self.pos += self.peek().unwrap().len_utf8();
        }
        if self.pos == start {
            return self.err("expected a name");
        }
        Ok(self.s[start..self.pos].to_string())
    }
    fn entity(&mut self) -> Res<String> {
        // At '&'; consume through ';'.
        let Some(end) = self.s[self.pos..].find(';') else {
            return self.err("unterminated entity reference");
        };
        let body = &self.s[self.pos + 1..self.pos + end];
        self.pos += end + 1;
        Ok(match body {
            "lt" => "<".into(),
            "gt" => ">".into(),
            "amp" => "&".into(),
            "quot" => "\"".into(),
            "apos" => "'".into(),
            _ if body.starts_with("#x") || body.starts_with("#X") => {
                let n = u32::from_str_radix(&body[2..], 16)
                    .map_err(|_| CrgError::Refused(format!("ucis xml: bad entity &{body};")))?;
                char::from_u32(n)
                    .map(|c| c.to_string())
                    .ok_or_else(|| CrgError::Refused(format!("ucis xml: bad entity &{body};")))?
            }
            _ if body.starts_with('#') => {
                let n: u32 = body[1..]
                    .parse()
                    .map_err(|_| CrgError::Refused(format!("ucis xml: bad entity &{body};")))?;
                char::from_u32(n)
                    .map(|c| c.to_string())
                    .ok_or_else(|| CrgError::Refused(format!("ucis xml: bad entity &{body};")))?
            }
            _ => return refused(format!("ucis xml: unknown entity &{body};")),
        })
    }
    fn attr_value(&mut self) -> Res<String> {
        let Some(q) = self.peek() else {
            return self.err("expected attribute value");
        };
        if q != '"' && q != '\'' {
            return self.err("attribute value must be quoted");
        }
        self.bump(1);
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return self.err("unterminated attribute value"),
                Some(c) if c == q => {
                    self.bump(1);
                    return Ok(out);
                }
                Some('&') => out.push_str(&self.entity()?),
                Some(c) => {
                    out.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
    }
    /// Skip prolog miscellany: whitespace, PIs, comments.
    /// DOCTYPE refuses by name (no DTD in UCIS interchange).
    fn misc(&mut self) -> Res<()> {
        loop {
            self.skip_ws();
            if self.starts("<?") {
                let Some(end) = self.s[self.pos..].find("?>") else {
                    return self.err("unterminated processing instruction");
                };
                self.pos += end + 2;
            } else if self.starts("<!--") {
                let Some(end) = self.s[self.pos..].find("-->") else {
                    return self.err("unterminated comment");
                };
                self.pos += end + 3;
            } else if self.starts("<!DOCTYPE") {
                return self.err("DOCTYPE is not part of UCIS interchange");
            } else {
                return Ok(());
            }
        }
    }
    fn element(&mut self, ns_ctx: &BTreeMap<String, String>) -> Res<Node> {
        if !self.starts("<") || self.starts("</") {
            return self.err("expected an element");
        }
        self.bump(1);
        let qname = self.name()?;
        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        let self_closing = loop {
            self.skip_ws();
            if self.starts("/>") {
                self.bump(2);
                break true;
            }
            if self.starts(">") {
                self.bump(1);
                break false;
            }
            let aname = self.name()?;
            self.skip_ws();
            if !self.starts("=") {
                return self.err("expected '=' after attribute name");
            }
            self.bump(1);
            self.skip_ws();
            let value = self.attr_value()?;
            if raw_attrs.iter().any(|(n, _)| *n == aname) {
                return refused(format!(
                    "ucis xml: duplicate attribute `{aname}` on <{qname}>"
                ));
            }
            raw_attrs.push((aname, value));
        };
        // Namespace resolution: xmlns / xmlns:prefix
        // declarations apply to this element and below.
        let mut ctx = ns_ctx.clone();
        for (n, v) in &raw_attrs {
            if n == "xmlns" {
                ctx.insert(String::new(), v.clone());
            } else if let Some(p) = n.strip_prefix("xmlns:") {
                ctx.insert(p.to_string(), v.clone());
            }
        }
        let (prefix, local) = match qname.split_once(':') {
            Some((p, l)) => (p.to_string(), l.to_string()),
            None => (String::new(), qname.clone()),
        };
        let ns = ctx.get(&prefix).cloned();
        if !prefix.is_empty() && ns.is_none() {
            return refused(format!(
                "ucis xml: undeclared namespace prefix `{prefix}` on <{qname}>"
            ));
        }
        let attrs: Vec<(String, String)> = raw_attrs
            .into_iter()
            .filter(|(n, _)| n != "xmlns" && !n.starts_with("xmlns:"))
            .map(|(n, v)| {
                let local = n
                    .split_once(':')
                    .map(|(_, l)| l.to_string())
                    .unwrap_or(n);
                (local, v)
            })
            .collect();
        let mut node = Node {
            name: local,
            ns,
            attrs,
            children: Vec::new(),
            text: String::new(),
        };
        if self_closing {
            return Ok(node);
        }
        loop {
            if self.pos >= self.s.len() {
                return self.err("unterminated element");
            }
            if self.starts("</") {
                self.bump(2);
                let close = self.name()?;
                self.skip_ws();
                if !self.starts(">") {
                    return self.err("expected '>' in close tag");
                }
                self.bump(1);
                if close != qname {
                    return refused(format!(
                        "ucis xml: close tag </{close}> does not match <{qname}>"
                    ));
                }
                return Ok(node);
            } else if self.starts("<!--") || self.starts("<?") {
                self.misc()?;
            } else if self.starts("<![CDATA[") {
                let start = self.pos + 9;
                let Some(end) = self.s[start..].find("]]>") else {
                    return self.err("unterminated CDATA");
                };
                node.text.push_str(&self.s[start..start + end]);
                self.pos = start + end + 3;
            } else if self.starts("<") {
                node.children.push(self.element(&ctx)?);
            } else {
                // Character data up to the next '<'.
                while let Some(c) = self.peek() {
                    if c == '<' {
                        break;
                    }
                    if c == '&' {
                        node.text.push_str(&self.entity()?);
                    } else {
                        node.text.push(c);
                        self.pos += c.len_utf8();
                    }
                }
            }
        }
    }
    fn document(&mut self) -> Res<Node> {
        self.misc()?;
        let root = self.element(&BTreeMap::new())?;
        self.misc()?;
        if self.pos != self.s.len() {
            return self.err("trailing content after root element");
        }
        Ok(root)
    }
}

fn parse_xml(xml: &str) -> Res<Node> {
    XmlParser { s: xml, pos: 0 }.document()
}

// ---------------------------------------------------------------------
// Schema model: the XSD subset the UCIS schema uses.
// ---------------------------------------------------------------------

#[derive(Clone, Debug)]
enum SimpleTy {
    Builtin(String),
    Enum(Vec<String>),
    Named(String),
}

#[derive(Clone, Debug)]
struct AttrDecl {
    name: String,
    ty: SimpleTy,
    required: bool,
}

#[derive(Clone, Debug)]
enum Particle {
    Seq(Vec<Particle>),
    Choice(Vec<Particle>),
    Elem {
        name: String,
        ty: String,
        min: usize,
        max: Option<usize>,
    },
}

#[derive(Clone, Debug)]
struct ComplexTy {
    mixed: bool,
    particle: Option<Particle>,
    attrs: Vec<AttrDecl>,
}

#[derive(Clone, Debug)]
struct Schema {
    target_ns: Option<String>,
    qualified: bool,
    complex: BTreeMap<String, ComplexTy>,
    simple: BTreeMap<String, SimpleTy>,
    /// Root element declarations: name -> type name.
    roots: BTreeMap<String, String>,
}

fn schema_err<T>(what: String) -> Res<T> {
    refused(format!("ucis xsd: {what}"))
}

fn parse_simple_ty(node: &Node) -> Res<SimpleTy> {
    // <simpleType><restriction base=..><enumeration/>*
    let Some(r) = node.child_elems("restriction").next() else {
        return schema_err(format!(
            "simpleType without restriction is outside the supported subset"
        ));
    };
    let values: Vec<String> = r
        .child_elems("enumeration")
        .filter_map(|e| e.attr("value").map(|v| v.to_string()))
        .collect();
    if values.is_empty() {
        return schema_err(
            "restriction without enumeration is outside the supported subset".into(),
        );
    }
    Ok(SimpleTy::Enum(values))
}

fn parse_attr_decl(
    node: &Node,
    groups: &BTreeMap<String, Vec<AttrDecl>>,
    out: &mut Vec<AttrDecl>,
) -> Res<()> {
    match node.name.as_str() {
        "attribute" => {
            let Some(name) = node.attr("name") else {
                return schema_err("attribute without name".into());
            };
            let ty = if let Some(t) = node.attr("type") {
                match t.strip_prefix("xs:").or_else(|| t.strip_prefix("xsd:")) {
                    Some(b) => SimpleTy::Builtin(b.to_string()),
                    None => SimpleTy::Named(t.to_string()),
                }
            } else if let Some(st) = node.child_elems("simpleType").next() {
                parse_simple_ty(st)?
            } else {
                SimpleTy::Builtin("string".into())
            };
            out.push(AttrDecl {
                name: name.to_string(),
                ty,
                required: node.attr("use") == Some("required"),
            });
            Ok(())
        }
        "attributeGroup" => {
            let Some(r) = node.attr("ref") else {
                return schema_err("attributeGroup without ref in a type".into());
            };
            let Some(decls) = groups.get(r) else {
                return schema_err(format!("unknown attributeGroup `{r}`"));
            };
            out.extend(decls.iter().cloned());
            Ok(())
        }
        other => schema_err(format!(
            "`{other}` in a complex type is outside the supported subset"
        )),
    }
}

fn parse_particle(node: &Node) -> Res<Particle> {
    let occurs = |n: &Node| -> Res<(usize, Option<usize>)> {
        let min = match n.attr("minOccurs") {
            None => 1,
            Some(v) => v
                .parse()
                .map_err(|_| CrgError::Refused(format!("ucis xsd: bad minOccurs `{v}`")))?,
        };
        let max = match n.attr("maxOccurs") {
            None => Some(1),
            Some("unbounded") => None,
            Some(v) => Some(
                v.parse()
                    .map_err(|_| CrgError::Refused(format!("ucis xsd: bad maxOccurs `{v}`")))?,
            ),
        };
        Ok((min, max))
    };
    match node.name.as_str() {
        "sequence" | "choice" => {
            let mut parts = Vec::new();
            for c in &node.children {
                parts.push(parse_particle(c)?);
            }
            Ok(if node.name == "sequence" {
                Particle::Seq(parts)
            } else {
                Particle::Choice(parts)
            })
        }
        "element" => {
            let Some(name) = node.attr("name") else {
                return schema_err("element particle without name".into());
            };
            let Some(ty) = node.attr("type") else {
                return schema_err(format!(
                    "element `{name}` with inline type is outside the supported subset"
                ));
            };
            let (min, max) = occurs(node)?;
            Ok(Particle::Elem {
                name: name.to_string(),
                ty: ty.to_string(),
                min,
                max,
            })
        }
        other => schema_err(format!(
            "particle `{other}` is outside the supported subset"
        )),
    }
}

fn parse_complex_ty(
    node: &Node,
    groups: &BTreeMap<String, Vec<AttrDecl>>,
) -> Res<ComplexTy> {
    let mut particle = None;
    let mut attrs = Vec::new();
    for c in &node.children {
        match c.name.as_str() {
            "sequence" | "choice" => {
                if particle.is_some() {
                    return schema_err("complex type with two particles".into());
                }
                particle = Some(parse_particle(c)?);
            }
            "attribute" | "attributeGroup" => parse_attr_decl(c, groups, &mut attrs)?,
            "annotation" => {}
            other => {
                return schema_err(format!(
                    "`{other}` in a complex type is outside the supported subset"
                ))
            }
        }
    }
    Ok(ComplexTy {
        mixed: node.attr("mixed") == Some("true"),
        particle,
        attrs,
    })
}

fn parse_schema(xsd: &str) -> Res<Schema> {
    let root = parse_xml(xsd)?;
    if root.name != "schema" {
        return schema_err(format!("root element is <{}>, not <schema>", root.name));
    }
    let mut groups: BTreeMap<String, Vec<AttrDecl>> = BTreeMap::new();
    // Attribute groups first (types reference them).
    for g in root.child_elems("attributeGroup") {
        let Some(name) = g.attr("name") else {
            continue;
        };
        let mut decls = Vec::new();
        for c in &g.children {
            parse_attr_decl(c, &groups, &mut decls)?;
        }
        groups.insert(name.to_string(), decls);
    }
    let mut schema = Schema {
        target_ns: root.attr("targetNamespace").map(|v| v.to_string()),
        qualified: root.attr("elementFormDefault") == Some("qualified"),
        complex: BTreeMap::new(),
        simple: BTreeMap::new(),
        roots: BTreeMap::new(),
    };
    for c in &root.children {
        match c.name.as_str() {
            "annotation" | "attributeGroup" => {}
            "complexType" => {
                let Some(name) = c.attr("name") else {
                    return schema_err("complexType without name".into());
                };
                schema
                    .complex
                    .insert(name.to_string(), parse_complex_ty(c, &groups)?);
            }
            "simpleType" => {
                let Some(name) = c.attr("name") else {
                    return schema_err("simpleType without name".into());
                };
                schema.simple.insert(name.to_string(), parse_simple_ty(c)?);
            }
            "element" => {
                let Some(name) = c.attr("name") else {
                    return schema_err("root element without name".into());
                };
                if let Some(ty) = c.attr("type") {
                    schema.roots.insert(name.to_string(), ty.to_string());
                } else if let Some(ct) = c.child_elems("complexType").next() {
                    let ty_name = format!("\u{1}root:{name}");
                    schema
                        .complex
                        .insert(ty_name.clone(), parse_complex_ty(ct, &groups)?);
                    schema.roots.insert(name.to_string(), ty_name);
                } else {
                    return schema_err(format!(
                        "root element `{name}` without a type"
                    ));
                }
            }
            other => {
                return schema_err(format!(
                    "`{other}` in the schema is outside the supported subset"
                ))
            }
        }
    }
    Ok(schema)
}

// ---------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------

fn check_simple(schema: &Schema, ty: &SimpleTy, value: &str, what: &str) -> Res<()> {
    let bad = |want: &str| -> Res<()> {
        refused(format!(
            "ucis xsd: {what} value `{value}` is not a valid {want}"
        ))
    };
    match ty {
        SimpleTy::Enum(values) => {
            if values.iter().any(|v| v == value) {
                Ok(())
            } else {
                refused(format!(
                    "ucis xsd: {what} value `{value}` is not one of {}",
                    values.join("/")
                ))
            }
        }
        SimpleTy::Named(name) => match schema.simple.get(name) {
            Some(inner) => check_simple(schema, inner, value, what),
            None => schema_err(format!("unknown simple type `{name}`")),
        },
        SimpleTy::Builtin(name) => {
            let v = value.trim();
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            let integer = |s: &str| {
                let s = s.strip_prefix(['+', '-']).unwrap_or(s);
                digits(s)
            };
            let ok = match name.as_str() {
                "string" | "normalizedString" | "token" | "anyURI" => true,
                "boolean" => matches!(v, "true" | "false" | "1" | "0"),
                "integer" | "long" | "int" | "short" | "byte" => integer(v),
                "nonNegativeInteger" | "unsignedLong" | "unsignedInt" => {
                    digits(v.strip_prefix('+').unwrap_or(v))
                }
                "positiveInteger" => {
                    let s = v.strip_prefix('+').unwrap_or(v);
                    digits(s) && s.bytes().any(|b| b != b'0')
                }
                "decimal" | "double" | "float" => {
                    v.parse::<f64>().is_ok() || matches!(v, "INF" | "-INF" | "NaN")
                }
                "dateTime" => valid_datetime(v),
                other => {
                    return schema_err(format!(
                        "built-in type `xs:{other}` is outside the supported subset"
                    ))
                }
            };
            if ok {
                Ok(())
            } else {
                bad(&format!("xs:{name}"))
            }
        }
    }
}

fn valid_datetime(v: &str) -> bool {
    // YYYY-MM-DDThh:mm:ss(.frac)?(Z|(+|-)hh:mm)?
    let b = v.as_bytes();
    let num = |lo: usize, hi: usize| -> Option<u32> {
        v.get(lo..hi)?.parse().ok()
    };
    if b.len() < 19
        || b.get(4) != Some(&b'-')
        || b.get(7) != Some(&b'-')
        || b.get(10) != Some(&b'T')
        || b.get(13) != Some(&b':')
        || b.get(16) != Some(&b':')
    {
        return false;
    }
    let (Some(_y), Some(mo), Some(d), Some(h), Some(mi), Some(s)) = (
        num(0, 4),
        num(5, 7),
        num(8, 10),
        num(11, 13),
        num(14, 16),
        num(17, 19),
    ) else {
        return false;
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return false;
    }
    let rest = &v[19..];
    let rest = if let Some(frac) = rest.strip_prefix('.') {
        let n = frac.bytes().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return false;
        }
        &frac[n..]
    } else {
        rest
    };
    match rest {
        "" | "Z" => true,
        _ => {
            let rb = rest.as_bytes();
            rb.len() == 6
                && matches!(rb[0], b'+' | b'-')
                && rb[3] == b':'
                && rest[1..3].parse::<u32>().map(|h| h <= 14).unwrap_or(false)
                && rest[4..6].parse::<u32>().map(|m| m <= 59).unwrap_or(false)
        }
    }
}

/// Epsilon-NFA over element declarations, compiled from
/// a content particle; simulation decides whether the
/// child element sequence matches (order + occurrence).
struct Nfa {
    /// Per state: (element name, next state) transitions.
    trans: Vec<Vec<(String, usize)>>,
    eps: Vec<Vec<usize>>,
    accept: usize,
}

impl Nfa {
    fn new_state(&mut self) -> usize {
        self.trans.push(Vec::new());
        self.eps.push(Vec::new());
        self.trans.len() - 1
    }
    fn build(&mut self, p: &Particle, from: usize, to: usize) -> Res<()> {
        match p {
            Particle::Seq(parts) => {
                let mut cur = from;
                for (i, part) in parts.iter().enumerate() {
                    let next = if i + 1 == parts.len() {
                        to
                    } else {
                        self.new_state()
                    };
                    self.build(part, cur, next)?;
                    cur = next;
                }
                if parts.is_empty() {
                    self.eps[from].push(to);
                }
                Ok(())
            }
            Particle::Choice(parts) => {
                for part in parts {
                    self.build(part, from, to)?;
                }
                Ok(())
            }
            Particle::Elem { name, min, max, .. } => {
                if *min > 128 || max.map(|m| m > 128).unwrap_or(false) {
                    return schema_err(format!(
                        "occurrence bound on `{name}` is outside the supported subset"
                    ));
                }
                let mut cur = from;
                for _ in 0..*min {
                    let next = self.new_state();
                    self.trans[cur].push((name.clone(), next));
                    cur = next;
                }
                match max {
                    None => {
                        // Zero or more further occurrences.
                        self.eps[cur].push(to);
                        self.trans[cur].push((name.clone(), cur));
                    }
                    Some(m) => {
                        for _ in *min..*m {
                            self.eps[cur].push(to);
                            let next = self.new_state();
                            self.trans[cur].push((name.clone(), next));
                            cur = next;
                        }
                        self.eps[cur].push(to);
                    }
                }
                Ok(())
            }
        }
    }
    fn closure(&self, set: &mut BTreeSet<usize>) {
        let mut stack: Vec<usize> = set.iter().copied().collect();
        while let Some(s) = stack.pop() {
            for &t in &self.eps[s] {
                if set.insert(t) {
                    stack.push(t);
                }
            }
        }
    }
    fn matches(&self, names: &[&str]) -> bool {
        let mut cur: BTreeSet<usize> = [0].into_iter().collect();
        self.closure(&mut cur);
        for name in names {
            let mut next = BTreeSet::new();
            for &s in &cur {
                for (n, t) in &self.trans[s] {
                    if n == name {
                        next.insert(*t);
                    }
                }
            }
            if next.is_empty() {
                return false;
            }
            self.closure(&mut next);
            cur = next;
        }
        cur.contains(&self.accept)
    }
}

fn particle_elem_types(p: &Particle, out: &mut BTreeMap<String, String>) {
    match p {
        Particle::Seq(parts) | Particle::Choice(parts) => {
            for part in parts {
                particle_elem_types(part, out);
            }
        }
        Particle::Elem { name, ty, .. } => {
            out.insert(name.clone(), ty.clone());
        }
    }
}

fn validate_node(schema: &Schema, node: &Node, ty_name: &str, path: &str) -> Res<()> {
    // Simple-typed element (xs:string text, counters).
    if let Some(builtin) = ty_name
        .strip_prefix("xs:")
        .or_else(|| ty_name.strip_prefix("xsd:"))
    {
        if !node.children.is_empty() {
            return refused(format!(
                "ucis xsd: {path} <{}> must not contain elements",
                node.name
            ));
        }
        return check_simple(
            schema,
            &SimpleTy::Builtin(builtin.to_string()),
            &node.text,
            &format!("{path} <{}>", node.name),
        );
    }
    if let Some(simple) = schema.simple.get(ty_name) {
        if !node.children.is_empty() {
            return refused(format!(
                "ucis xsd: {path} <{}> must not contain elements",
                node.name
            ));
        }
        return check_simple(schema, simple, &node.text, &format!("{path} <{}>", node.name));
    }
    let Some(ty) = schema.complex.get(ty_name) else {
        return schema_err(format!("unknown type `{ty_name}`"));
    };
    // Attributes: allowed, required, value-typed.
    for (name, value) in &node.attrs {
        match ty.attrs.iter().find(|a| &a.name == name) {
            None => {
                return refused(format!(
                    "ucis xsd: {path} attribute `{name}` is not allowed on <{}>",
                    node.name
                ))
            }
            Some(decl) => check_simple(
                schema,
                &decl.ty,
                value,
                &format!("{path} <{}> @{name}", node.name),
            )?,
        }
    }
    for decl in &ty.attrs {
        if decl.required && node.attr(&decl.name).is_none() {
            return refused(format!(
                "ucis xsd: {path} <{}> is missing required attribute `{}`",
                node.name, decl.name
            ));
        }
    }
    if !ty.mixed && !node.text.trim().is_empty() {
        return refused(format!(
            "ucis xsd: {path} <{}> must not contain character data",
            node.name
        ));
    }
    // Children: namespace, content model, recursion.
    let mut elem_types = BTreeMap::new();
    if let Some(p) = &ty.particle {
        particle_elem_types(p, &mut elem_types);
    }
    for child in &node.children {
        if schema.qualified && child.ns != schema.target_ns {
            return refused(format!(
                "ucis xsd: {path} <{}> is not in the UCIS namespace \
                 (elementFormDefault=\"qualified\")",
                child.name
            ));
        }
        if !elem_types.contains_key(&child.name) {
            return refused(format!(
                "ucis xsd: {path} <{}> is not allowed inside <{}>",
                child.name, node.name
            ));
        }
    }
    match &ty.particle {
        None => {
            if let Some(child) = node.children.first() {
                return refused(format!(
                    "ucis xsd: {path} <{}> must be empty, found <{}>",
                    node.name, child.name
                ));
            }
        }
        Some(p) => {
            let mut nfa = Nfa {
                trans: vec![Vec::new()],
                eps: vec![Vec::new()],
                accept: 1,
            };
            nfa.trans.push(Vec::new());
            nfa.eps.push(Vec::new());
            nfa.build(p, 0, 1)?;
            let names: Vec<&str> = node.children.iter().map(|c| c.name.as_str()).collect();
            if !nfa.matches(&names) {
                return refused(format!(
                    "ucis xsd: {path} <{}> content [{}] does not match \
                     the schema content model (order or occurrence)",
                    node.name,
                    names.join(", ")
                ));
            }
        }
    }
    for child in &node.children {
        let child_ty = &elem_types[&child.name];
        validate_node(schema, child, child_ty, &format!("{path}/{}", child.name))?;
    }
    Ok(())
}

/// Validate a UCIS XML document against the vendored
/// UCIS 1.0 schema ([`UCIS_XSD`]). Refuses by name:
/// malformed XML, a root element the schema does not
/// declare, elements outside the `UCIS` namespace,
/// unknown/missing/mistyped attributes, content-model
/// (order/occurrence) violations, and simple-type
/// violations (including the `userAttr` type
/// enumeration and `xs:dateTime`).
pub fn validate_ucis_xml(xml: &str) -> Res<()> {
    let schema = parse_schema(UCIS_XSD)?;
    let doc = parse_xml(xml)?;
    let Some(ty) = schema.roots.get(&doc.name) else {
        return refused(format!(
            "ucis xsd: root element <{}> is not declared in the UCIS schema",
            doc.name
        ));
    };
    if schema.qualified && doc.ns != schema.target_ns {
        return refused(format!(
            "ucis xsd: root <{}> is not in the UCIS namespace \
             (missing xmlns=\"UCIS\")",
            doc.name
        ));
    }
    validate_node(&schema, &doc, ty, &doc.name)
}
