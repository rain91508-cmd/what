//! Hierarchy emission (SV P2): elaborate a multi-component design
//! from source text into leaf/core modules plus one flattened top
//! wrapper module.
//!
//! # Why flattened
//!
//! CL `bind` is elaboration-time wiring, not module encapsulation:
//! an ancestor's `construct` may bind a descendant's caller field
//! directly to another descendant's callee (the clean-hierarchy
//! shape), and one instance may be aliased by handle fields at
//! several levels. An intermediate wrapper module would therefore
//! have an interface determined by its ancestors' binds, not by
//! its own definition. So `emit_design` elaborates the whole
//! instance tree into the top wrapper: every `sim.add` instance is
//! instantiated once under its field-path name (`fetch`,
//! `parent_child`, `children_0`), binds become wires, and only
//! genuinely unbound/forwarded/externalized interfaces become top
//! ports. A component with own logic plus children contributes a
//! `<Component>_core` module (its logic with handle fields
//! removed); pure-wiring components contribute no module. Leaf and
//! core modules are shared per specialization.
//!
//! Wiring is parsed from `construct` code — `sim.add`/`add_named`
//! instance creation, `cl_new` plain-field assignment (handle
//! fields identify child instances), and `bind`/`bind_declared`
//! calls, with `for` loops unrolled when bounds are elaboration
//! constants — or supplied explicitly via `DesignConfig::binds`
//! when the wiring code is not in the supplied sources. An
//! instance created without `sim.add` is registered by inference
//! when its use as a handle is unambiguous — assigned to a
//! `CompHandle` field (directly, via a local, `Some(..)`, an
//! array/`Vec` element, or a construct argument), or used as a
//! `bind` endpoint — and noted in `EmittedDesign::notes`;
//! identity is tracked per creation site evaluation, so aliasing
//! the same local shares one instance exactly like a handle.
//! Anything the parser cannot resolve is a named error, never a
//! silent skip: conditional wiring, a created instance that is
//! never used as a handle, unassigned child fields, duplicate
//! binds, and two callers bound to one callee
//! (unique-calling-action rule) all fail naming the site and
//! the fix spelling.

use crate::lower::{
    caller_sites_in, emit_component, group_items, port_slices, render_module_header, type_head,
    vpp_defsl, ExtraPort, Resolver, Subst,
};
use crate::parse::{generic_params, FieldClass, MethodKind, StructDef, World};
use crate::{
    err, DesignConfig, Dialect, EmitConfig, EmitError, Emitted, EmittedDesign, InstanceInfo,
    PortGroup, PortKind, PortSlice, VersionSignal,
};
use quote::ToTokens;
use ratchet::sv::{CostReport, SynthClass};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use syn::parse::Parser as _;
use syn::{Expr, Pat, Stmt, Type};

/// Sentinel instance id for a caller local to a `construct`
/// (testbench-style external caller bound inside the design).
const EXTERNAL_CALLER: usize = usize::MAX;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Endpoint {
    inst: usize,
    name: String,
    index: Option<usize>,
}

#[derive(Clone)]
struct Bind {
    caller: Endpoint,
    callee: Endpoint,
}

#[derive(Clone)]
enum ArgVal {
    Handle(usize),
    Handles(Vec<usize>),
    /// Absent `Option<CompHandle<..>>` (topology is config,
    /// ruled (a) 2026-12-22): the child does not exist in this
    /// config. The hint names the local/field it was bound to,
    /// for errors targeting the absent child.
    Absent(Option<String>),
    /// Created but not yet registered, passed as a construct
    /// argument; registration is inferred where the receiving
    /// construct assigns it to a handle field / bind endpoint.
    Pending(PendingInst),
    Const(i128),
    Unknown,
}

#[derive(Clone)]
enum Val {
    Handle(usize),
    Handles(Vec<usize>),
    /// Absent optional child; see `ArgVal::Absent`.
    Absent(Option<String>),
    /// Created but not yet `sim.add`-registered.
    Pending(PendingInst),
    Const(i128),
    Unknown,
}

#[derive(Clone)]
struct PendingInst {
    /// Creation identity: clones/aliases of one evaluated
    /// creation share it, so inferred registration dedups to a
    /// single instance (handle aliasing semantics).
    id: u64,
    component: String,
    /// Scope instance whose construct evaluated the creation.
    owner: usize,
    type_args: Vec<Type>,
    const_args: Vec<Expr>,
    args: Vec<ArgVal>,
    /// `Self::cl_new(..)` inside the component's own construct:
    /// this is the scope instance itself, not a new instance.
    is_self: bool,
}

struct Inst {
    component: String,
    /// Canonical field path from the top ("" for the top).
    path: String,
    aliases: Vec<String>,
    /// Owner scope instance id (whose construct created it).
    owner: Option<usize>,
    type_args: Vec<Type>,
    const_args: Vec<Expr>,
    args: Vec<ArgVal>,
    child_fields: BTreeMap<String, Vec<usize>>,
    /// `Option<CompHandle<..>>` fields assigned `None` (or a
    /// const-false presence) in this config: field -> component.
    /// The child does not exist — no instance/module/ports/stub
    /// is emitted, and a bind/caller targeting it is an error
    /// naming the field (topology is config, ruled (a)
    /// 2026-12-22). `child_fields` carries an empty vec for the
    /// field so the assigned-field check is satisfied.
    absent_fields: BTreeMap<String, String>,
    captured_config: BTreeMap<String, String>,
    inferred_lengths: BTreeMap<String, usize>,
    /// Created without `sim.add`; registration was inferred
    /// from an unambiguous handle use (noted at emission).
    inferred: bool,
    external: bool,
    expanded: bool,
    cfg: EmitConfig,
    module: Option<usize>,
}

impl Inst {
    fn new(component: &str, owner: Option<usize>) -> Self {
        Inst {
            component: component.to_string(),
            path: String::new(),
            aliases: Vec::new(),
            owner,
            type_args: Vec::new(),
            const_args: Vec::new(),
            args: Vec::new(),
            child_fields: BTreeMap::new(),
            absent_fields: BTreeMap::new(),
            captured_config: BTreeMap::new(),
            inferred_lengths: BTreeMap::new(),
            inferred: false,
            external: false,
            expanded: false,
            cfg: EmitConfig::new(component),
            module: None,
        }
    }
    fn display_path(&self) -> String {
        if self.path.is_empty() {
            "<top>".to_string()
        } else {
            self.path.clone()
        }
    }
    fn instance_name(&self) -> String {
        sanitize_path(&self.path)
    }
}

fn sanitize_path(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        match c {
            '.' | '[' => out.push('_'),
            ']' => {}
            c if c.is_ascii_alphanumeric() || c == '_' => out.push(c),
            _ => out.push('_'),
        }
    }
    if out.is_empty() {
        return "core".to_string();
    }
    if SV_KEYWORDS.contains(&out.as_str()) {
        // e.g. a child field named `dist` (SV constraint keyword).
        return format!("{out}_i");
    }
    out
}

/// SystemVerilog reserved words that cannot be instance names.
const SV_KEYWORDS: &[&str] = &[
    "accept_on",
    "alias",
    "always",
    "always_comb",
    "always_ff",
    "always_latch",
    "and",
    "assert",
    "assign",
    "assume",
    "automatic",
    "before",
    "begin",
    "bind",
    "bins",
    "binsof",
    "bit",
    "break",
    "buf",
    "bufif0",
    "bufif1",
    "byte",
    "case",
    "casex",
    "casez",
    "cell",
    "chandle",
    "checker",
    "class",
    "clocking",
    "cmos",
    "config",
    "const",
    "constraint",
    "context",
    "continue",
    "cover",
    "covergroup",
    "coverpoint",
    "cross",
    "deassign",
    "default",
    "defparam",
    "design",
    "disable",
    "dist",
    "do",
    "edge",
    "else",
    "end",
    "endcase",
    "endchecker",
    "endclass",
    "endclocking",
    "endconfig",
    "endfunction",
    "endgenerate",
    "endgroup",
    "endinterface",
    "endmodule",
    "endpackage",
    "endprimitive",
    "endprogram",
    "endproperty",
    "endspecify",
    "endsequence",
    "endtable",
    "endtask",
    "enum",
    "event",
    "eventually",
    "expect",
    "export",
    "extends",
    "extern",
    "final",
    "first_match",
    "for",
    "force",
    "foreach",
    "forever",
    "fork",
    "forkjoin",
    "function",
    "generate",
    "genvar",
    "global",
    "highz0",
    "highz1",
    "if",
    "iff",
    "ifnone",
    "ignore_bins",
    "illegal_bins",
    "implements",
    "implies",
    "import",
    "incdir",
    "include",
    "initial",
    "inout",
    "input",
    "inside",
    "instance",
    "int",
    "integer",
    "interconnect",
    "interface",
    "intersect",
    "join",
    "join_any",
    "join_none",
    "large",
    "let",
    "liblist",
    "library",
    "local",
    "localparam",
    "logic",
    "longint",
    "macromodule",
    "matches",
    "medium",
    "modport",
    "module",
    "nand",
    "negedge",
    "nettype",
    "new",
    "nexttime",
    "nmos",
    "nor",
    "noshowcancelled",
    "not",
    "notif0",
    "notif1",
    "null",
    "or",
    "output",
    "package",
    "packed",
    "parameter",
    "pmos",
    "posedge",
    "primitive",
    "priority",
    "program",
    "property",
    "protected",
    "pull0",
    "pull1",
    "pulldown",
    "pullup",
    "pulsestyle_ondetect",
    "pulsestyle_onevent",
    "pure",
    "rand",
    "randc",
    "randcase",
    "randsequence",
    "rcmos",
    "real",
    "realtime",
    "ref",
    "reg",
    "reject_on",
    "release",
    "repeat",
    "restrict",
    "return",
    "rnmos",
    "rpmos",
    "rtran",
    "rtranif0",
    "rtranif1",
    "s_always",
    "s_eventually",
    "s_nexttime",
    "s_until",
    "s_until_with",
    "scalared",
    "sequence",
    "shortint",
    "shortreal",
    "showcancelled",
    "signed",
    "small",
    "soft",
    "solve",
    "specify",
    "specparam",
    "static",
    "string",
    "strong",
    "strong0",
    "strong1",
    "struct",
    "super",
    "supply0",
    "supply1",
    "sync_accept_on",
    "sync_reject_on",
    "table",
    "tagged",
    "task",
    "this",
    "throughout",
    "time",
    "timeprecision",
    "timeunit",
    "tran",
    "tranif0",
    "tranif1",
    "tri",
    "tri0",
    "tri1",
    "triand",
    "trior",
    "trireg",
    "type",
    "typedef",
    "union",
    "unique",
    "unique0",
    "until",
    "until_with",
    "untyped",
    "use",
    "uwire",
    "var",
    "vectored",
    "virtual",
    "void",
    "wait",
    "wait_order",
    "wand",
    "weak",
    "weak0",
    "weak1",
    "while",
    "wildcard",
    "wire",
    "with",
    "within",
    "wor",
    "xnor",
    "xor",
];

fn join_path(parent: &str, field: &str) -> String {
    if parent.is_empty() {
        field.to_string()
    } else {
        format!("{parent}.{field}")
    }
}

struct ChildField {
    field: String,
    component: String,
    type_args: Vec<Type>,
    const_args: Vec<Expr>,
    len: Option<usize>,
    single: bool,
    /// `Option<CompHandle<..>>`: presence is topology config.
    is_option: bool,
}

struct Elab<'w> {
    world: &'w World,
    cfg: &'w DesignConfig,
    insts: Vec<Inst>,
    binds: Vec<Bind>,
    notes: Vec<String>,
    /// Expanded caller-instance counts, keyed by (instance,
    /// field, the instance's method_sites at count time).
    caller_count_cache: HashMap<(usize, String, Vec<(String, usize)>), usize>,
    /// Next pending-creation identity.
    next_pending: u64,
    /// Every non-self creation evaluated, for the
    /// never-used-as-a-handle diagnostic.
    pending_created: Vec<PendingInst>,
    /// Pending creation identity -> registered instance id.
    pending_registered: HashMap<u64, usize>,
}

pub fn emit_design(world: &World, cfg: &DesignConfig) -> Result<EmittedDesign, EmitError> {
    let mut elab = Elab {
        world,
        cfg,
        insts: Vec::new(),
        binds: Vec::new(),
        notes: Vec::new(),
        caller_count_cache: HashMap::new(),
        next_pending: 0,
        pending_created: Vec::new(),
        pending_registered: HashMap::new(),
    };
    let mut top = Inst::new(&cfg.top.component, None);
    top.cfg = cfg.top.clone();
    for (k, v) in &cfg.probe_policy {
        top.cfg.probe_policy.entry(k.clone()).or_insert(*v);
    }
    elab.insts.push(top);
    elab.expand(0)?;
    elab.check_unregistered_pending()?;
    for spec in &cfg.binds {
        let caller = elab.resolve_spec_endpoint(&spec.caller)?;
        let callee = elab.resolve_spec_endpoint(&spec.callee)?;
        elab.add_bind(caller, callee)?;
    }
    elab.apply_externalize()?;
    elab.resolve_specializations()?;
    elab.check_binds()?;
    elab.emit()
}

impl<'w> Elab<'w> {
    fn def(&self, component: &str) -> Result<&'w StructDef, EmitError> {
        self.world.structs.get(component).ok_or_else(|| {
            EmitError(format!(
                "component `{component}` not found in supplied sources"
            ))
        })
    }

    /// Record one evaluated `Comp::construct(..)` /
    /// `Comp::cl_new(..)` creation (not yet registered).
    fn new_pending(
        &mut self,
        component: String,
        owner: usize,
        type_args: Vec<Type>,
        const_args: Vec<Expr>,
        args: Vec<ArgVal>,
        is_self: bool,
    ) -> PendingInst {
        let id = self.next_pending;
        self.next_pending += 1;
        let p = PendingInst {
            id,
            component,
            owner,
            type_args,
            const_args,
            args,
            is_self,
        };
        if !is_self {
            self.pending_created.push(p.clone());
        }
        p
    }

    /// Register a pending creation as an instance, deduped by
    /// creation identity: aliasing one local shares the
    /// instance, exactly like aliasing a `CompHandle`.
    /// `inferred` is false only for the explicit `sim.add` /
    /// `add_named` spelling.
    fn register_pending(&mut self, p: &PendingInst, inferred: bool) -> usize {
        if p.is_self {
            return p.owner;
        }
        if let Some(&id) = self.pending_registered.get(&p.id) {
            return id;
        }
        let mut inst = Inst::new(&p.component, Some(p.owner));
        inst.type_args = p.type_args.clone();
        inst.const_args = p.const_args.clone();
        inst.args = p.args.clone();
        inst.inferred = inferred;
        let id = self.insts.len();
        self.insts.push(inst);
        self.pending_registered.insert(p.id, id);
        id
    }

    /// A marked component created in a construct but never used
    /// as a handle (field assignment, bind endpoint, array
    /// element, `sim.add`) has no unambiguous identity in the
    /// design: named error, never a silent drop. Unmarked /
    /// unknown creations are left alone (plain value structs
    /// with a `construct` associated fn are not instances).
    fn is_marked(&self, component: &str) -> bool {
        self.world
            .structs
            .get(component)
            .is_some_and(|d| d.component.is_some())
    }

    fn check_unregistered_pending(&self) -> Result<(), EmitError> {
        for p in &self.pending_created {
            if self.pending_registered.contains_key(&p.id) {
                continue;
            }
            if !self.is_marked(&p.component) {
                continue;
            }
            let owner = &self.insts[p.owner];
            return err(format!(
                "hierarchy: instance of {} created in construct of {} ({}) without sim.add was never assigned to a CompHandle field or used as a bind endpoint, so its identity in the design is ambiguous; fix: register it explicitly — `let inst = sim.add({}::construct(..));` (or sim.add_named) and assign/bind `inst` — or assign the creation directly to the handle field, e.g. `{}::cl_new({}::construct(sim))` / `self.<field> = {}::construct(sim)`, where registration is inferred",
                p.component,
                owner.display_path(),
                owner.component,
                p.component,
                owner.component,
                p.component,
                p.component
            ));
        }
        Ok(())
    }

    fn child_fields(&self, component: &str) -> Result<Vec<ChildField>, EmitError> {
        let def = self.def(component)?;
        let mut out = Vec::new();
        for fd in &def.fields {
            if fd.class != FieldClass::Plain {
                continue;
            }
            let (elem, len, single) = match &fd.ty {
                Type::Array(a) => {
                    let len = self.const_eval_cfg(&a.len, None);
                    ((*a.elem).clone(), len.map(|v| v as usize), false)
                }
                _ => {
                    let (head, args, _) = type_head(&fd.ty).unwrap_or_default();
                    if head == "Vec" && args.len() == 1 {
                        (args[0].clone(), None, false)
                    } else {
                        (fd.ty.clone(), Some(1), true)
                    }
                }
            };
            let (head, args, _consts) = type_head(&elem).unwrap_or_default();
            // Option<CompHandle<..>> is design-time
            // specialization (topology is config, ruled (a)
            // 2026-12-22): Some(handle) is an ordinary child;
            // None / const-false presence means the child does
            // not exist in this config (no instance, module,
            // ports, or tied-off stub), decided where the
            // assignment is evaluated in construct.
            let mut is_option = false;
            let (head, args) = if head == "Option" {
                match args.first().and_then(|t| type_head(t)) {
                    Some((inner, iargs, _)) if inner == "CompHandle" => {
                        is_option = true;
                        (inner, iargs)
                    }
                    _ => continue,
                }
            } else {
                (head, args)
            };
            if head != "CompHandle" {
                continue;
            }
            if args.len() != 1 {
                return err(format!(
                    "hierarchy: child field {}.{}: CompHandle needs one component type argument",
                    component, fd.name
                ));
            }
            let (comp, targs, cargs) = type_head(&args[0]).ok_or_else(|| {
                EmitError(format!(
                    "hierarchy: child field {}.{}: CompHandle argument is not a component type",
                    component, fd.name
                ))
            })?;
            out.push(ChildField {
                field: fd.name.clone(),
                component: comp,
                type_args: targs,
                const_args: cargs,
                len,
                single,
                is_option,
            });
        }
        Ok(out)
    }

    fn const_eval_cfg(&self, e: &Expr, cfg: Option<&EmitConfig>) -> Option<i128> {
        let empty = EmitConfig::default();
        let resolver = Resolver {
            world: self.world,
            cfg: cfg.unwrap_or(&empty),
        };
        let mut subst = Subst::default();
        if let Some(c) = cfg {
            for (k, v) in &c.const_params {
                subst.consts.insert(k.clone(), *v);
            }
        }
        resolver.const_eval(e, &subst)
    }

    fn has_own_logic(&self, component: &str) -> Result<bool, EmitError> {
        let def = self.def(component)?;
        if def.fields.iter().any(|f| {
            matches!(
                f.class,
                FieldClass::State | FieldClass::Pending | FieldClass::Next
            )
        }) {
            return Ok(true);
        }
        Ok(self.world.methods_of(component).iter().any(|m| {
            matches!(
                m.kind,
                MethodKind::Callee { .. } | MethodKind::Once | MethodKind::Commit
            )
        }))
    }

    fn expand(&mut self, inst_id: usize) -> Result<(), EmitError> {
        if self.insts[inst_id].expanded {
            return Ok(());
        }
        self.insts[inst_id].expanded = true;
        let component = self.insts[inst_id].component.clone();
        let construct = self
            .world
            .methods_of(&component)
            .into_iter()
            .find(|m| m.name == "construct" && matches!(m.kind, MethodKind::Plain))
            .cloned();
        let child_fields = self.child_fields(&component)?;
        match construct {
            None => {
                if !child_fields.is_empty() {
                    self.notes.push(format!(
                        "{} ({component}): no construct in supplied sources; child instances synthesized from handle fields, wiring from explicit binds only",
                        self.insts[inst_id].display_path()
                    ));
                }
                for cf in &child_fields {
                    let len = match cf.len {
                        Some(n) => n,
                        None => {
                            let path = join_path(&self.insts[inst_id].path, &cf.field);
                            self.cfg
                                .instances
                                .get(&path)
                                .and_then(|c| c.field_lengths.get(&cf.field).copied())
                                .ok_or_else(|| {
                                    EmitError(format!(
                                        "hierarchy: child field {path} is Vec<CompHandle<{}>> with no construct to size it; supply instances[\"{path}\"].field_lengths[\"{}\"]",
                                        cf.component, cf.field
                                    ))
                                })?
                        }
                    };
                    let mut ids = Vec::new();
                    for i in 0..len {
                        let mut child = Inst::new(&cf.component, Some(inst_id));
                        child.type_args = cf.type_args.clone();
                        child.const_args = cf.const_args.clone();
                        let base = join_path(&self.insts[inst_id].path, &cf.field);
                        child.path = if cf.single {
                            base
                        } else {
                            format!("{base}[{i}]")
                        };
                        ids.push(self.insts.len());
                        self.insts.push(child);
                    }
                    self.insts[inst_id]
                        .child_fields
                        .insert(cf.field.clone(), ids);
                }
            }
            Some(method) => {
                let mut env: HashMap<String, Val> = HashMap::new();
                let params: Vec<String> = method
                    .sig
                    .inputs
                    .iter()
                    .filter_map(|a| match a {
                        syn::FnArg::Typed(t) => match &*t.pat {
                            Pat::Ident(id) => Some(id.ident.to_string()),
                            _ => None,
                        },
                        syn::FnArg::Receiver(_) => None,
                    })
                    .collect();
                let args = self.insts[inst_id].args.clone();
                for (i, name) in params.iter().enumerate() {
                    let v = match args.get(i) {
                        Some(ArgVal::Handle(id)) => Val::Handle(*id),
                        Some(ArgVal::Handles(ids)) => Val::Handles(ids.clone()),
                        Some(ArgVal::Absent(hint)) => Val::Absent(hint.clone()),
                        Some(ArgVal::Pending(p)) => Val::Pending(p.clone()),
                        Some(ArgVal::Const(c)) => Val::Const(*c),
                        _ => Val::Unknown,
                    };
                    env.insert(name.clone(), v);
                }
                self.walk_block(&method.block, inst_id, &mut env)?;
                for cf in &child_fields {
                    if !self.insts[inst_id].child_fields.contains_key(&cf.field) {
                        let path = join_path(&self.insts[inst_id].path, &cf.field);
                        if cf.is_option {
                            return err(format!(
                                "hierarchy: optional child field {path} ({component}.{}, Option<CompHandle<{}>>) was not assigned in construct, so its presence is not decided by an elaboration constant (topology is config, ruled (a) 2026-12-22); fix: assign `Some(sim.add({}::construct(..)))` (or `Some({}::construct(sim))`) for present, `None` for absent, or select between them with an elaboration-constant condition, e.g. `if ENABLE != 0 {{ Some(..) }} else {{ None }}` with ENABLE a const generic/config value",
                                cf.field, cf.component, cf.component, cf.component
                            ));
                        }
                        return err(format!(
                            "hierarchy: child field {path} ({component}.{}, CompHandle<{}>) was not assigned an instance in construct (cl_new argument or struct field); cannot determine instance identity from the supplied sources — fix: assign `sim.add({}::construct(..))` (or `{}::construct(sim)`, registration inferred) in construct, supply the construct code, or remove the field",
                            cf.field, cf.component, cf.component, cf.component
                        ));
                    }
                }
            }
        }
        let mut todo: Vec<usize> = Vec::new();
        for (id, inst) in self.insts.iter().enumerate() {
            if inst.owner == Some(inst_id) && !inst.expanded {
                todo.push(id);
            }
        }
        for ids in self.insts[inst_id].child_fields.values() {
            for &id in ids {
                if !self.insts[id].expanded && !todo.contains(&id) {
                    todo.push(id);
                }
            }
        }
        for id in todo {
            self.expand(id)?;
        }
        Ok(())
    }

    /// One element of a handle collection / push / index
    /// assignment: a registered handle, or a pending creation
    /// whose registration is inferred from the collection use.
    fn handle_element(&mut self, v: Val) -> Option<usize> {
        match v {
            Val::Handle(id) => Some(id),
            Val::Pending(p) if !p.is_self => Some(self.register_pending(&p, true)),
            _ => None,
        }
    }

    fn walk_block(
        &mut self,
        block: &syn::Block,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<(), EmitError> {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Local(local) => {
                    let v = match &local.init {
                        Some(init) => self.eval_expr(&init.expr, scope, env)?,
                        None => Val::Unknown,
                    };
                    self.bind_pat(&local.pat, v, env);
                }
                Stmt::Expr(e, _) => {
                    self.eval_expr(e, scope, env)?;
                }
                Stmt::Item(_) | Stmt::Macro(_) => {}
            }
        }
        Ok(())
    }

    /// Walk a block, returning the value of its final expression
    /// statement (for `let x = if cond { .. } else { .. };`).
    fn walk_block_value(
        &mut self,
        block: &syn::Block,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<Val, EmitError> {
        let mut last = Val::Unknown;
        for stmt in &block.stmts {
            match stmt {
                Stmt::Local(local) => {
                    let v = match &local.init {
                        Some(init) => self.eval_expr(&init.expr, scope, env)?,
                        None => Val::Unknown,
                    };
                    self.bind_pat(&local.pat, v, env);
                    last = Val::Unknown;
                }
                Stmt::Expr(e, semi) => {
                    let v = self.eval_expr(e, scope, env)?;
                    last = if semi.is_none() { v } else { Val::Unknown };
                }
                Stmt::Item(_) | Stmt::Macro(_) => {}
            }
        }
        Ok(last)
    }

    fn bind_pat(&self, pat: &Pat, v: Val, env: &mut HashMap<String, Val>) {
        match pat {
            Pat::Ident(id) => {
                let name = id.ident.to_string();
                let v = match v {
                    Val::Absent(None) => Val::Absent(Some(name.clone())),
                    v => v,
                };
                env.insert(name, v);
            }
            Pat::Type(t) => self.bind_pat(&t.pat, v, env),
            Pat::Tuple(t) => {
                for p in &t.elems {
                    self.bind_pat(p, Val::Unknown, env);
                }
            }
            _ => {}
        }
    }

    fn eval_expr(
        &mut self,
        e: &Expr,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<Val, EmitError> {
        match e {
            Expr::Paren(p) => self.eval_expr(&p.expr, scope, env),
            Expr::Group(g) => self.eval_expr(&g.expr, scope, env),
            Expr::Reference(r) => self.eval_expr(&r.expr, scope, env),
            Expr::Path(p) => {
                if p.path
                    .segments
                    .last()
                    .is_some_and(|seg| seg.ident == "None")
                    && p.path.segments.len() <= 2
                {
                    return Ok(Val::Absent(None));
                }
                if p.path.segments.len() == 1 {
                    let name = p.path.segments[0].ident.to_string();
                    if let Some(v) = env.get(&name) {
                        return Ok(v.clone());
                    }
                    let cfg = self.insts[scope].cfg.clone();
                    if let Some(c) = self.const_eval_cfg(e, Some(&cfg)) {
                        return Ok(Val::Const(c));
                    }
                    if let Some(c) = self.const_generic_value(scope, &name) {
                        return Ok(Val::Const(c));
                    }
                }
                Ok(Val::Unknown)
            }
            Expr::Lit(l) => match &l.lit {
                syn::Lit::Int(i) => Ok(crate::lower::parse_int_lit(i)
                    .map(Val::Const)
                    .unwrap_or(Val::Unknown)),
                syn::Lit::Bool(b) => Ok(Val::Const(b.value as i128)),
                _ => Ok(Val::Unknown),
            },
            Expr::Cast(c) => self.eval_expr(&c.expr, scope, env),
            Expr::Unary(u) => {
                let v = self.eval_expr(&u.expr, scope, env)?;
                match (u.op, v) {
                    (syn::UnOp::Neg(_), Val::Const(c)) => Ok(Val::Const(-c)),
                    (syn::UnOp::Not(_), Val::Const(c)) => Ok(Val::Const((c == 0) as i128)),
                    _ => Ok(Val::Unknown),
                }
            }
            Expr::Binary(b) => {
                let l = self.eval_expr(&b.left, scope, env)?;
                let r = self.eval_expr(&b.right, scope, env)?;
                if let (Val::Const(a), Val::Const(c)) = (l, r) {
                    let v = match b.op {
                        syn::BinOp::Add(_) => Some(a + c),
                        syn::BinOp::Sub(_) => Some(a - c),
                        syn::BinOp::Mul(_) => Some(a * c),
                        syn::BinOp::Div(_) if c != 0 => Some(a / c),
                        syn::BinOp::Rem(_) if c != 0 => Some(a % c),
                        syn::BinOp::Eq(_) => Some((a == c) as i128),
                        syn::BinOp::Ne(_) => Some((a != c) as i128),
                        syn::BinOp::Lt(_) => Some((a < c) as i128),
                        syn::BinOp::Le(_) => Some((a <= c) as i128),
                        syn::BinOp::Gt(_) => Some((a > c) as i128),
                        syn::BinOp::Ge(_) => Some((a >= c) as i128),
                        syn::BinOp::And(_) => Some(((a != 0) && (c != 0)) as i128),
                        syn::BinOp::Or(_) => Some(((a != 0) || (c != 0)) as i128),
                        syn::BinOp::BitAnd(_) => Some(a & c),
                        syn::BinOp::BitOr(_) => Some(a | c),
                        syn::BinOp::BitXor(_) => Some(a ^ c),
                        _ => None,
                    };
                    if let Some(v) = v {
                        return Ok(Val::Const(v));
                    }
                }
                Ok(Val::Unknown)
            }
            Expr::Array(a) => {
                let mut ids = Vec::new();
                let mut all_handles = true;
                for elem in &a.elems {
                    let v = self.eval_expr(elem, scope, env)?;
                    match self.handle_element(v) {
                        Some(id) => ids.push(id),
                        None => all_handles = false,
                    }
                }
                if all_handles && !ids.is_empty() {
                    Ok(Val::Handles(ids))
                } else {
                    Ok(Val::Unknown)
                }
            }
            Expr::Repeat(r) => {
                let v = self.eval_expr(&r.expr, scope, env)?;
                let n = self.eval_const(&r.len, scope, env);
                match (self.handle_element(v), n) {
                    (Some(id), Some(n)) if n >= 0 => Ok(Val::Handles(vec![id; n as usize])),
                    _ => Ok(Val::Unknown),
                }
            }
            Expr::Macro(m) => {
                let name = m
                    .mac
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                if name == "const_lit" {
                    // Const<T> literal/const-generic mint (§1):
                    // the argument is the elaboration constant.
                    if let Ok(inner) = syn::parse2::<Expr>(m.mac.tokens.clone()) {
                        return self.eval_expr(&inner, scope, env);
                    }
                    return Ok(Val::Unknown);
                }
                if name == "vec" {
                    if let Ok(args) =
                        syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                            .parse2(m.mac.tokens.clone())
                    {
                        let mut ids = Vec::new();
                        let mut all_handles = true;
                        for a in &args {
                            let v = self.eval_expr(a, scope, env)?;
                            match self.handle_element(v) {
                                Some(id) => ids.push(id),
                                None => all_handles = false,
                            }
                        }
                        if all_handles && !ids.is_empty() {
                            return Ok(Val::Handles(ids));
                        }
                    }
                }
                Ok(Val::Unknown)
            }
            Expr::Index(ix) => {
                let base = self.eval_expr(&ix.expr, scope, env)?;
                let idx = self.eval_const(&ix.index, scope, env);
                match (base, idx) {
                    (Val::Handles(ids), Some(i)) if i >= 0 && (i as usize) < ids.len() => {
                        Ok(Val::Handle(ids[i as usize]))
                    }
                    _ => Ok(Val::Unknown),
                }
            }
            Expr::Field(f) => {
                if let syn::Member::Named(id) = &f.member {
                    let field = id.to_string();
                    let base_inst = if let Expr::Path(p) = &*f.base {
                        if p.path.is_ident("self") {
                            Some(scope)
                        } else {
                            match self.eval_expr(&f.base, scope, env)? {
                                Val::Handle(inst) => Some(inst),
                                Val::Pending(p) if !p.is_self && self.is_marked(&p.component) => {
                                    Some(self.register_pending(&p, true))
                                }
                                _ => None,
                            }
                        }
                    } else {
                        match self.eval_expr(&f.base, scope, env)? {
                            Val::Handle(inst) => Some(inst),
                            Val::Pending(p) if !p.is_self && self.is_marked(&p.component) => {
                                Some(self.register_pending(&p, true))
                            }
                            _ => None,
                        }
                    };
                    if let Some(inst) = base_inst {
                        if self.insts[inst].absent_fields.contains_key(&field) {
                            return Ok(Val::Absent(Some(field)));
                        }
                        if let Some(ids) = self.insts[inst].child_fields.get(&field) {
                            if ids.len() == 1 {
                                return Ok(Val::Handle(ids[0]));
                            }
                            return Ok(Val::Handles(ids.clone()));
                        }
                    }
                }
                Ok(Val::Unknown)
            }
            Expr::Call(c) => self.eval_call(c, scope, env),
            Expr::MethodCall(mc) => self.eval_method_call(mc, scope, env),
            Expr::Assign(a) => {
                self.eval_assign(a, scope, env)?;
                Ok(Val::Unknown)
            }
            Expr::ForLoop(fl) => {
                self.eval_for(fl, scope, env)?;
                Ok(Val::Unknown)
            }
            Expr::Block(b) => self.walk_block_value(&b.block, scope, env),
            Expr::Unsafe(u) => self.walk_block_value(&u.block, scope, env),
            Expr::If(i) => {
                // `if let Some(x) = <optional child>`: presence was
                // decided by the elaboration constant that produced
                // the Option (add_if / present_if / const-condition
                // if), so the taken branch is known here.
                if let Expr::Let(l) = &*i.cond {
                    let v = self.eval_expr(&l.expr, scope, env)?;
                    return match v {
                        Val::Absent(_) => match &i.else_branch {
                            Some((_, els)) => self.eval_expr(els, scope, env),
                            None => Ok(Val::Unknown),
                        },
                        Val::Handle(_) | Val::Handles(_) | Val::Pending(_) => {
                            let mut inner = env.clone();
                            // Bind the pattern's identifier (Some(x) / x).
                            fn pat_ident(pat: &Pat) -> Option<String> {
                                match pat {
                                    Pat::Ident(id) => Some(id.ident.to_string()),
                                    Pat::TupleStruct(ts) => {
                                        ts.elems.first().and_then(pat_ident)
                                    }
                                    Pat::Reference(r) => pat_ident(&r.pat),
                                    _ => None,
                                }
                            }
                            if let Some(name) = pat_ident(&l.pat) {
                                inner.insert(name, v);
                            }
                            let r = self.walk_block_value(&i.then_branch, scope, &mut inner);
                            for (k, val) in inner {
                                if matches!(val, Val::Handles(_)) {
                                    env.insert(k, val);
                                }
                            }
                            r
                        }
                        _ => {
                            if expr_contains_wiring(e) {
                                return err(format!(
                                    "hierarchy: optional child presence in construct of {} ({}) is not decided by an elaboration constant (`if let Some(..)` over a value the emitter cannot evaluate; topology is config, ruled (a) 2026-12-22); fix: decide presence with an elaboration-constant condition (const generic / config value / Const<T> topology helper) or assign Some(..)/None unconditionally",
                                    self.insts[scope].display_path(),
                                    self.insts[scope].component
                                ));
                            }
                            Ok(Val::Unknown)
                        }
                    };
                }
                // Wiring under an elaboration-constant condition
                // (const generic / config value / const local) is
                // decided here, exactly as construct execution
                // decides it; only the taken branch is walked, so
                // instances created in the untaken branch do not
                // exist in the design. A condition the elaborator
                // cannot evaluate stays a named error.
                match self.eval_const(&i.cond, scope, env) {
                    Some(c) if c != 0 => self.walk_block_value(&i.then_branch, scope, env),
                    Some(_) => match &i.else_branch {
                        Some((_, els)) => self.eval_expr(els, scope, env),
                        None => Ok(Val::Unknown),
                    },
                    None => {
                        if expr_contains_wiring(e) {
                            let text = e.to_token_stream().to_string();
                            if text.contains("Some") || text.contains("None") {
                                return err(format!(
                                    "hierarchy: optional child presence in construct of {} ({}) is not decided by an elaboration constant (Some/None selection under a runtime/data-dependent `if` condition; topology is config, ruled (a) 2026-12-22); fix: select with an elaboration-constant condition, e.g. `if ENABLE != 0 {{ Some(sim.add(Comp::construct(..))) }} else {{ None }}` with ENABLE a const generic/config value, or assign Some(..)/None unconditionally",
                                    self.insts[scope].display_path(),
                                    self.insts[scope].component
                                ));
                            }
                            return err(format!(
                                "hierarchy: conditional wiring in construct of {} ({}) is not lowerable (bind/add inside `if` with a condition that is not an elaboration constant); fix: make the condition a const generic/config value, e.g. `if ENABLE != 0 {{ bind(..) }}`, or wire unconditionally",
                                self.insts[scope].display_path(),
                                self.insts[scope].component
                            ));
                        }
                        Ok(Val::Unknown)
                    }
                }
            }
            Expr::While(_) | Expr::Loop(_) => {
                if expr_contains_wiring(e) {
                    return err(format!(
                        "hierarchy: wiring inside a data-dependent loop in construct of {} is not lowerable; use a for loop over an elaboration-constant range",
                        self.insts[scope].component
                    ));
                }
                Ok(Val::Unknown)
            }
            Expr::Struct(s) => {
                let is_self = s
                    .path
                    .segments
                    .last()
                    .map(|seg| seg.ident == "Self" || seg.ident == self.insts[scope].component)
                    .unwrap_or(false);
                if is_self {
                    for field in &s.fields {
                        if let syn::Member::Named(id) = &field.member {
                            let name = id.to_string();
                            let r = self.eval_expr(&field.expr, scope, env);
                            let v = self.field_ctx(scope, &name, r)?;
                            self.assign_plain_field(scope, &name, v, Some(&field.expr))?;
                        }
                    }
                    let comp = self.insts[scope].component.clone();
                    return Ok(Val::Pending(self.new_pending(
                        comp,
                        scope,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        true,
                    )));
                }
                Ok(Val::Unknown)
            }
            Expr::Return(r) => match &r.expr {
                Some(e) => self.eval_expr(e, scope, env),
                None => Ok(Val::Unknown),
            },
            _ => Ok(Val::Unknown),
        }
    }

    fn eval_const(
        &mut self,
        e: &Expr,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Option<i128> {
        match self.eval_expr(e, scope, env) {
            Ok(Val::Const(c)) => Some(c),
            _ => {
                let cfg = self.insts[scope].cfg.clone();
                if let Some(v) = self.const_eval_cfg(e, Some(&cfg)) {
                    return Some(v);
                }
                // Const generic of the scope component, before
                // specialization resolution (construct expansion
                // sizes frozen Vec fields from it).
                if let Expr::Path(p) = strip_ref(e) {
                    if p.path.segments.len() == 1 {
                        let name = p.path.segments[0].ident.to_string();
                        return self.const_generic_value(scope, &name);
                    }
                }
                None
            }
        }
    }

    fn const_generic_value(&self, inst: usize, name: &str) -> Option<i128> {
        let comp = &self.insts[inst].component;
        let def = self.world.structs.get(comp)?;
        let (_, cparams) = generic_params(&def.generics);
        let idx = cparams.iter().position(|p| p == name)?;
        let arg = self.insts[inst].const_args.get(idx)?;
        if let Some(v) = self.const_eval_cfg(arg, None) {
            return Some(v);
        }
        if let Expr::Path(p) = strip_ref(arg) {
            if p.path.segments.len() == 1 {
                let owner = self.insts[inst].owner?;
                let arg_name = p.path.segments[0].ident.to_string();
                if let Some(v) = self.insts[owner].cfg.const_params.get(&arg_name) {
                    return Some(*v as i128);
                }
                return self.const_generic_value(owner, &arg_name);
            }
        }
        None
    }

    fn eval_call(
        &mut self,
        c: &syn::ExprCall,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<Val, EmitError> {
        let (path, last) = match &*c.func {
            Expr::Path(p) => (
                p.path.clone(),
                p.path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default(),
            ),
            _ => return Ok(Val::Unknown),
        };
        match last.as_str() {
            "Some" if c.args.len() == 1 => self.eval_expr(&c.args[0], scope, env),
            "bind" | "bind_declared" => {
                self.eval_bind(c, scope, env)?;
                Ok(Val::Unknown)
            }
            // Const<T> topology helpers (§1/§3): presence/wiring
            // decided by the elaboration-constant condition; only
            // the taken branch is walked, exactly as construct
            // execution decides it. An unevaluable condition is
            // the named topology-is-config error.
            "present_if" if c.args.len() == 2 => {
                let cond = self.eval_const(&c.args[0], scope, env);
                match cond {
                    Some(v) if v != 0 => self.eval_closure(&c.args[1], scope, env, None),
                    Some(_) => Ok(Val::Absent(None)),
                    None => err(format!(
                        "hierarchy: present_if condition in construct of {} is not an elaboration constant the emitter can evaluate (topology is config, spec §1 Const<T>/§3); fix: mint the condition from a const generic (const_lit!(ENABLE != 0)) or a config field (self.cfg_<field>()) with the config value supplied, or assign Some(..)/None unconditionally",
                        self.insts[scope].component
                    )),
                }
            }
            "bind_if" if c.args.len() == 2 => {
                let cond = self.eval_const(&c.args[0], scope, env);
                match cond {
                    Some(v) if v != 0 => {
                        self.eval_closure(&c.args[1], scope, env, None)?;
                        Ok(Val::Unknown)
                    }
                    Some(_) => Ok(Val::Unknown),
                    None => err(format!(
                        "hierarchy: bind_if condition in construct of {} is not an elaboration constant the emitter can evaluate (topology is config, spec §1 Const<T>/§3); fix: mint the condition from a const generic (const_lit!(ENABLE != 0)) or a config field (self.cfg_<field>()) with the config value supplied, or wire unconditionally",
                        self.insts[scope].component
                    )),
                }
            }
            "construct" | "cl_new" => {
                let segs: Vec<_> = path.segments.iter().collect();
                if segs.len() < 2 {
                    return Ok(Val::Unknown);
                }
                let comp_seg = segs[segs.len() - 2];
                let comp = comp_seg.ident.to_string();
                let (targs, cargs) = segment_generic_args(comp_seg);
                if comp == "Self" || comp == self.insts[scope].component {
                    // assign_cl_new evaluates each argument once;
                    // pre-evaluating here would create every
                    // nested instance twice.
                    let mut args = Vec::new();
                    if last == "cl_new" {
                        self.assign_cl_new(scope, &c.args, env)?;
                    } else {
                        for a in &c.args {
                            args.push(arg_val(self.eval_expr(a, scope, env)?));
                        }
                    }
                    let comp = self.insts[scope].component.clone();
                    return Ok(Val::Pending(
                        self.new_pending(comp, scope, targs, cargs, args, true),
                    ));
                }
                let mut args = Vec::new();
                for a in &c.args {
                    args.push(arg_val(self.eval_expr(a, scope, env)?));
                }
                Ok(Val::Pending(
                    self.new_pending(comp, scope, targs, cargs, args, false),
                ))
            }
            _ => {
                for a in &c.args {
                    self.eval_expr(a, scope, env)?;
                }
                Ok(Val::Unknown)
            }
        }
    }

    /// Evaluate a topology-helper closure argument
    /// (`present_if(cond, || ...)`, `sim.add_if(cond, || ...)`,
    /// `sim.add_count(n, |i| ...)`): the body is walked in a clone
    /// of the environment (with the index bound for add_count),
    /// exactly as construct execution runs it in the taken config.
    fn eval_closure(
        &mut self,
        e: &Expr,
        scope: usize,
        env: &mut HashMap<String, Val>,
        index: Option<i128>,
    ) -> Result<Val, EmitError> {
        match e {
            Expr::Closure(cl) => {
                let mut inner = env.clone();
                if let (Some(i), Some(Pat::Ident(id))) = (index, cl.inputs.first()) {
                    inner.insert(id.ident.to_string(), Val::Const(i));
                }
                let v = self.eval_expr(&cl.body, scope, &mut inner)?;
                // Handles created inside (push into a Vec local)
                // propagate back like eval_for does.
                for (k, val) in inner {
                    if matches!(val, Val::Handles(_)) {
                        env.insert(k, val);
                    }
                }
                Ok(v)
            }
            _ => self.eval_expr(e, scope, env),
        }
    }

    /// Value of a `cfg_<field>()` const read (§1 Const<T>) in
    /// construct: the config value captured from the cl_new
    /// argument, or the emission config's const parameter of the
    /// field name. `None` when the emitter was not given the
    /// value — the topology helpers then name the remedy.
    fn cfg_accessor_value(
        &mut self,
        mc: &syn::ExprMethodCall,
        field: &str,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Option<i128> {
        let inst = match self.eval_expr(&mc.receiver, scope, env) {
            Ok(Val::Handle(id)) => id,
            Ok(Val::Pending(p)) if p.is_self => scope,
            _ => scope,
        };
        if let Some(text) = self.insts[inst].captured_config.get(field) {
            let text = text.trim();
            if text == "true" {
                return Some(1);
            }
            if text == "false" {
                return Some(0);
            }
            if let Ok(v) = text.parse::<i128>() {
                return Some(v);
            }
            // A captured ALL_CAPS const name: resolve through the
            // emission config / const generics of the scope.
            if let Ok(e) = syn::parse_str::<Expr>(text) {
                if let Some(v) = self.eval_const(&e, scope, env) {
                    return Some(v);
                }
            }
        }
        if let Some(v) = self.insts[inst].cfg.const_params.get(field) {
            return Some(*v as i128);
        }
        if let Some(v) = self.insts[scope].cfg.const_params.get(field) {
            return Some(*v as i128);
        }
        None
    }

    fn eval_method_call(
        &mut self,
        mc: &syn::ExprMethodCall,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<Val, EmitError> {
        let method = mc.method.to_string();
        // `cfg_<field>()` const read (§1 Const<T>): the config
        // value, when the emitter was given it.
        if let Some(field) = method.strip_prefix("cfg_") {
            if mc.args.is_empty() && !field.is_empty() {
                return Ok(match self.cfg_accessor_value(mc, field, scope, env) {
                    Some(v) => Val::Const(v),
                    None => Val::Unknown,
                });
            }
        }
        match method.as_str() {
            "add" | "add_named" => {
                let (name, comp_expr) = if method == "add_named" {
                    let name = match mc.args.first() {
                        Some(Expr::Lit(l)) => match &l.lit {
                            syn::Lit::Str(s) => Some(s.value()),
                            _ => None,
                        },
                        _ => None,
                    };
                    (name, mc.args.get(1))
                } else {
                    (None, mc.args.first())
                };
                let comp_expr = comp_expr.ok_or_else(|| {
                    EmitError(format!(
                        "hierarchy: sim.{method} with no component argument in construct of {}",
                        self.insts[scope].component
                    ))
                })?;
                let v = self.eval_expr(comp_expr, scope, env)?;
                match v {
                    Val::Pending(p) if p.is_self => Ok(Val::Handle(scope)),
                    Val::Pending(p) => {
                        let id = self.register_pending(&p, false);
                        if let Some(name) = name {
                            if self.insts[id].path.is_empty() {
                                let base = self.insts[scope].path.clone();
                                self.insts[id].path = join_path(&base, &name);
                            }
                        }
                        Ok(Val::Handle(id))
                    }
                    Val::Handle(id) => Ok(Val::Handle(id)),
                    _ => err(format!(
                        "hierarchy: sim.{method} argument in construct of {} is not a recognizable component construction (Comp::construct(..) / Self::cl_new(..)); cannot determine instance identity",
                        self.insts[scope].component
                    )),
                }
            }
            // Const<T> topology helpers (§1/§3): conditional
            // instance creation / replication count decided by an
            // elaboration constant; the creating closure is walked
            // only in the present config.
            "add_if" | "add_named_if" => {
                let (name, cond_expr, make_expr) = if method == "add_named_if" {
                    let name = match mc.args.first() {
                        Some(Expr::Lit(l)) => match &l.lit {
                            syn::Lit::Str(s) => Some(s.value()),
                            _ => None,
                        },
                        _ => None,
                    };
                    (name, mc.args.get(1), mc.args.get(2))
                } else {
                    (None, mc.args.first(), mc.args.get(1))
                };
                let (Some(cond_expr), Some(make_expr)) = (cond_expr, make_expr) else {
                    return err(format!(
                        "hierarchy: sim.{method} in construct of {} needs (cond: Const<bool>, make) arguments",
                        self.insts[scope].component
                    ));
                };
                match self.eval_const(cond_expr, scope, env) {
                    Some(v) if v != 0 => {
                        let created = self.eval_closure(make_expr, scope, env, None)?;
                        match created {
                            Val::Pending(p) if p.is_self => Ok(Val::Handle(scope)),
                            Val::Pending(p) => {
                                let id = self.register_pending(&p, false);
                                if let Some(name) = name {
                                    if self.insts[id].path.is_empty() {
                                        let base = self.insts[scope].path.clone();
                                        self.insts[id].path = join_path(&base, &name);
                                    }
                                }
                                Ok(Val::Handle(id))
                            }
                            Val::Handle(id) => Ok(Val::Handle(id)),
                            _ => err(format!(
                                "hierarchy: sim.{method} closure in construct of {} does not create a recognizable component (Comp::construct(..))",
                                self.insts[scope].component
                            )),
                        }
                    }
                    Some(_) => Ok(Val::Absent(None)),
                    None => err(format!(
                        "hierarchy: sim.{method} condition in construct of {} is not an elaboration constant the emitter can evaluate (topology is config, spec §1 Const<T>/§3); fix: mint the condition from a const generic (const_lit!(ENABLE != 0)) or a config field (self.cfg_<field>()) with the config value supplied",
                        self.insts[scope].component
                    )),
                }
            }
            "add_count" => {
                let (Some(count_expr), Some(make_expr)) =
                    (mc.args.first(), mc.args.get(1))
                else {
                    return err(format!(
                        "hierarchy: sim.add_count in construct of {} needs (count: Const<usize>, make) arguments",
                        self.insts[scope].component
                    ));
                };
                match self.eval_const(count_expr, scope, env) {
                    Some(n) if n >= 0 => {
                        let mut ids = Vec::new();
                        for i in 0..n {
                            let created =
                                self.eval_closure(make_expr, scope, env, Some(i))?;
                            match self.handle_element(created) {
                                Some(id) => ids.push(id),
                                None => {
                                    return err(format!(
                                        "hierarchy: sim.add_count closure in construct of {} does not create a recognizable component (Comp::construct(..))",
                                        self.insts[scope].component
                                    ))
                                }
                            }
                        }
                        Ok(Val::Handles(ids))
                    }
                    _ => err(format!(
                        "hierarchy: sim.add_count count in construct of {} is not an elaboration constant the emitter can evaluate (topology is config, spec §1 Const<T>/§3); fix: mint the count from a const generic (const_lit!(N)) or a config field (self.cfg_<field>()) with the config value supplied",
                        self.insts[scope].component
                    )),
                }
            }
            // Const<T> extraction / casts are transparent to the
            // constant value (§1): .get() and as_usize() etc. fold.
            "get" | "as_usize" | "as_u64" | "as_i64" if mc.args.is_empty() => {
                self.eval_expr(&mc.receiver, scope, env)
            }
            "clone" | "as_ref" | "as_deref" => self.eval_expr(&mc.receiver, scope, env),
            "unwrap" | "expect" => match self.eval_expr(&mc.receiver, scope, env)? {
                Val::Absent(hint) => err(format!(
                    "hierarchy: `{}` is an absent optional child in construct of {} (Option<CompHandle<..>> assigned None in this config; topology is config, ruled (a) 2026-12-22) — a bind/caller targeting the absent child `{}` is an error; guard the wiring with the same elaboration-constant condition or instantiate the child",
                    hint.as_deref().unwrap_or("<absent>"),
                    self.insts[scope].component,
                    hint.as_deref().unwrap_or("<absent>")
                )),
                v @ Val::Handle(_) => Ok(v),
                Val::Pending(p) if !p.is_self => {
                    Ok(Val::Handle(self.register_pending(&p, true)))
                }
                _ => Ok(Val::Unknown),
            },
            "is_some" | "is_none" => match self.eval_expr(&mc.receiver, scope, env)? {
                Val::Handle(_) | Val::Pending(_) => {
                    Ok(Val::Const((method == "is_some") as i128))
                }
                Val::Absent(_) => Ok(Val::Const((method == "is_none") as i128)),
                _ => Ok(Val::Unknown),
            },
            "push" => {
                let v = match mc.args.first() {
                    Some(a) => self.eval_expr(a, scope, env)?,
                    None => Val::Unknown,
                };
                if let Expr::Path(p) = &*mc.receiver {
                    if p.path.segments.len() == 1 {
                        if let Some(id) = self.handle_element(v) {
                            let name = p.path.segments[0].ident.to_string();
                            match env.get_mut(&name) {
                                Some(Val::Handles(ids)) => ids.push(id),
                                _ => {
                                    env.insert(name, Val::Handles(vec![id]));
                                }
                            }
                        }
                    }
                }
                Ok(Val::Unknown)
            }
            "collect" => {
                if let Expr::MethodCall(map) = &*mc.receiver {
                    if map.method == "map" {
                        if let Some((lo_e, hi_e)) = range_bounds(&map.receiver) {
                            let lo = self.eval_const(&lo_e, scope, env);
                            let hi = self.eval_const(&hi_e, scope, env);
                            if let (Some(lo), Some(hi), Some(Expr::Closure(cl))) =
                                (lo, hi, map.args.first())
                            {
                                let mut ids = Vec::new();
                                let mut all_handles = true;
                                for i in lo..hi {
                                    let mut inner = env.clone();
                                    if let Some(Pat::Ident(id)) = cl.inputs.first() {
                                        inner.insert(id.ident.to_string(), Val::Const(i));
                                    }
                                    let v = self.eval_expr(&cl.body, scope, &mut inner)?;
                                    match self.handle_element(v) {
                                        Some(id) => ids.push(id),
                                        None => all_handles = false,
                                    }
                                }
                                if all_handles && !ids.is_empty() {
                                    return Ok(Val::Handles(ids));
                                }
                                return Ok(Val::Unknown);
                            }
                        }
                    }
                }
                Ok(Val::Unknown)
            }
            "borrow" | "borrow_mut" => match self.eval_expr(&mc.receiver, scope, env)? {
                v @ Val::Handle(_) => Ok(v),
                Val::Pending(p) if !p.is_self && self.is_marked(&p.component) => {
                    Ok(Val::Handle(self.register_pending(&p, true)))
                }
                _ => Ok(Val::Unknown),
            },
            _ => {
                self.eval_expr(&mc.receiver, scope, env)?;
                for a in &mc.args {
                    self.eval_expr(a, scope, env)?;
                }
                Ok(Val::Unknown)
            }
        }
    }

    fn eval_assign(
        &mut self,
        a: &syn::ExprAssign,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<(), EmitError> {
        if let Expr::Field(f) = &*a.left {
            if let syn::Member::Named(id) = &f.member {
                let field = id.to_string();
                if let Some(n) = self.frozen_len_of(&a.right, scope, env) {
                    self.insts[scope].inferred_lengths.insert(field.clone(), n);
                }
                let r = self.eval_expr(&a.right, scope, env);
                let v = self.field_ctx(scope, &field, r)?;
                let comp = self.insts[scope].component.clone();
                let is_child = self.child_fields(&comp)?.iter().any(|cf| cf.field == field);
                if is_child {
                    self.assign_plain_field(scope, &field, v, Some(&a.right))?;
                }
                return Ok(());
            }
        }
        if let Expr::Index(ix) = &*a.left {
            let v = self.eval_expr(&a.right, scope, env)?;
            let v = match self.handle_element(v) {
                Some(id) => Val::Handle(id),
                None => Val::Unknown,
            };
            if let (Expr::Path(p), Val::Handle(id)) = (&*ix.expr, v) {
                if p.path.segments.len() == 1 {
                    let name = p.path.segments[0].ident.to_string();
                    let idx = self.eval_const(&ix.index, scope, env);
                    if let Some(Val::Handles(ids)) = env.get_mut(&name) {
                        if let Some(i) = idx {
                            if i >= 0 && (i as usize) < ids.len() {
                                ids[i as usize] = id;
                            }
                        }
                    }
                }
            }
            return Ok(());
        }
        self.eval_expr(&a.right, scope, env)?;
        Ok(())
    }

    fn frozen_len_of(
        &mut self,
        e: &Expr,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Option<usize> {
        match e {
            Expr::MethodCall(mc) if mc.method == "collect" => {
                if let Expr::MethodCall(map) = &*mc.receiver {
                    if map.method == "map" {
                        if let Some((lo_e, hi_e)) = range_bounds(&map.receiver) {
                            let lo = self.eval_const(&lo_e, scope, env)?;
                            let hi = self.eval_const(&hi_e, scope, env)?;
                            if hi >= lo {
                                return Some((hi - lo) as usize);
                            }
                        }
                    }
                }
                None
            }
            Expr::Repeat(r) => self
                .eval_const(&r.len, scope, env)
                .and_then(|n| usize::try_from(n).ok()),
            Expr::Array(a) => Some(a.elems.len()),
            Expr::Macro(m) => {
                let name = m
                    .mac
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                if name != "vec" {
                    return None;
                }
                let toks = m.mac.tokens.to_string();
                if let Some((_, len)) = toks.rsplit_once(';') {
                    if let Ok(e) = syn::parse_str::<Expr>(len.trim()) {
                        return self
                            .eval_const(&e, scope, env)
                            .and_then(|n| usize::try_from(n).ok());
                    }
                }
                syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated
                    .parse2(m.mac.tokens.clone())
                    .ok()
                    .map(|args| args.len())
            }
            _ => None,
        }
    }

    fn eval_for(
        &mut self,
        fl: &syn::ExprForLoop,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<(), EmitError> {
        if let Some((lo_e, hi_e, inclusive)) = range_bounds_inclusive(&fl.expr) {
            let lo = self.eval_const(&lo_e, scope, env);
            let hi = self.eval_const(&hi_e, scope, env);
            if let (Some(lo), Some(hi)) = (lo, hi) {
                let end = if inclusive { hi + 1 } else { hi };
                for i in lo..end {
                    let mut inner = env.clone();
                    self.bind_pat(&fl.pat, Val::Const(i), &mut inner);
                    self.walk_block(&fl.body, scope, &mut inner)?;
                    for (k, v) in inner {
                        if matches!(v, Val::Handles(_)) {
                            env.insert(k, v);
                        }
                    }
                }
                return Ok(());
            }
        }
        if let Expr::MethodCall(mc) = &*fl.expr {
            if mc.method == "enumerate" {
                if let Expr::MethodCall(iter) = &*mc.receiver {
                    if iter.method == "iter" {
                        if let Val::Handles(ids) = self.eval_expr(&iter.receiver, scope, env)? {
                            for (i, id) in ids.iter().enumerate() {
                                let mut inner = env.clone();
                                if let Pat::Tuple(t) = &*fl.pat {
                                    let mut elems = t.elems.iter();
                                    if let Some(p) = elems.next() {
                                        self.bind_pat(p, Val::Const(i as i128), &mut inner);
                                    }
                                    if let Some(p) = elems.next() {
                                        self.bind_pat(p, Val::Handle(*id), &mut inner);
                                    }
                                }
                                self.walk_block(&fl.body, scope, &mut inner)?;
                            }
                            return Ok(());
                        }
                    }
                }
            }
        }
        if expr_contains_wiring(&Expr::ForLoop(fl.clone())) {
            return err(format!(
                "hierarchy: for loop in construct of {} has non-constant bounds and contains wiring; bounds must be elaboration constants to unroll binds",
                self.insts[scope].component
            ));
        }
        Ok(())
    }

    /// Append the destination field to an error raised while
    /// evaluating a field value (e.g. an undecided optional
    /// presence inside a `cl_new` argument), so the diagnostic
    /// names the field as well as the remedy.
    fn field_ctx<T>(
        &self,
        scope: usize,
        field: &str,
        r: Result<T, EmitError>,
    ) -> Result<T, EmitError> {
        r.map_err(|e| {
            let comp = &self.insts[scope].component;
            if e.0.contains(&format!("{comp}.{field}")) {
                e
            } else {
                EmitError(format!("{} [assigning field {comp}.{field}]", e.0))
            }
        })
    }

    fn assign_cl_new(
        &mut self,
        scope: usize,
        args: &syn::punctuated::Punctuated<Expr, syn::Token![,]>,
        env: &mut HashMap<String, Val>,
    ) -> Result<(), EmitError> {
        let component = self.insts[scope].component.clone();
        let plain_fields: Vec<String> = self
            .def(&component)?
            .fields
            .iter()
            .filter(|f| f.class == FieldClass::Plain)
            .map(|f| f.name.clone())
            .collect();
        for (i, arg) in args.iter().enumerate() {
            if let Some(field) = plain_fields.get(i) {
                let field = field.clone();
                let r = self.eval_expr(arg, scope, env);
                let v = self.field_ctx(scope, &field, r)?;
                self.assign_plain_field(scope, &field, v, Some(arg))?;
            } else {
                self.eval_expr(arg, scope, env)?;
            }
        }
        Ok(())
    }

    fn assign_plain_field(
        &mut self,
        scope: usize,
        field: &str,
        v: Val,
        arg_expr: Option<&Expr>,
    ) -> Result<(), EmitError> {
        let component = self.insts[scope].component.clone();
        let child = self
            .child_fields(&component)?
            .into_iter()
            .find(|cf| cf.field == field);
        match child {
            Some(cf) => {
                let is_option_field = cf.is_option;
                let field_path = join_path(&self.insts[scope].path, field);
                if let Val::Absent(_) = v {
                    if is_option_field && cf.single {
                        // Absent child: does not exist in this
                        // config. No instance is created for it
                        // (the creating branch was not walked),
                        // so emission naturally has no instance,
                        // module, ports, or stub for it.
                        self.insts[scope]
                            .absent_fields
                            .insert(field.to_string(), cf.component.clone());
                        self.insts[scope]
                            .child_fields
                            .insert(field.to_string(), Vec::new());
                        return Ok(());
                    }
                    return err(format!(
                        "hierarchy: child field {field_path} ({component}.{field}) assigned None but is not a scalar Option<CompHandle<{}>> field; only an optional child may be absent (topology is config) — fix: declare the field `Option<CompHandle<{}>>`, or assign an instance: `sim.add({}::construct(..))` / `{}::construct(sim)`",
                        cf.component, cf.component, cf.component, cf.component
                    ));
                }
                // Empty-vec placeholder (`Vec::new()` / `vec![]`)
                // for a Vec<CompHandle<..>> field, assigned for
                // real later in construct (e.g. from
                // `sim.add_count(top.cfg_n(), ...)` once the config
                // fields exist): no instances yet.
                if !cf.single {
                    if let Some(e) = arg_expr {
                        let text = e.to_token_stream().to_string();
                        if text == "Vec :: new ()" || text == "vec ! []" {
                            self.insts[scope]
                                .child_fields
                                .insert(field.to_string(), Vec::new());
                            return Ok(());
                        }
                    }
                }
                let ids = match v {
                    Val::Handle(id) => vec![id],
                    Val::Handles(ids) => ids,
                    // Created without sim.add and assigned to the
                    // handle field: identity is unambiguous, so
                    // registration is inferred (noted at
                    // emission). Covers `Child::construct(sim)`,
                    // `Child::cl_new(..)`, a local holding either,
                    // and `Some(..)` of either.
                    Val::Pending(p) if !p.is_self => {
                        vec![self.register_pending(&p, true)]
                    }
                    Val::Pending(p) => {
                        return err(format!(
                            "hierarchy: child field {field_path} ({component}.{field}, CompHandle<{}>) assigned the enclosing {} instance itself; a component cannot be its own child — fix: create the child explicitly, `sim.add({}::construct(..))` or `{}::construct(sim)`, and assign that handle",
                            cf.component, p.component, cf.component, cf.component
                        ));
                    }
                    _ => {
                        if is_option_field {
                            return err(format!(
                                "hierarchy: optional child field {field_path} ({component}.{field}, Option<CompHandle<{}>>) has presence in construct that is not decided by an elaboration constant (topology is config, ruled (a) 2026-12-22); fix: assign `Some(sim.add({}::construct(..)))` (or `Some({}::construct(sim))`) for present, `None` for absent, or select between them with an elaboration-constant condition, e.g. `if ENABLE != 0 {{ Some(..) }} else {{ None }}` with ENABLE a const generic/config value — a runtime/data-dependent condition cannot decide whether the child exists",
                                cf.component, cf.component, cf.component
                            ));
                        }
                        return err(format!(
                            "hierarchy: child field {field_path} ({component}.{field}, CompHandle<{}>) assigned a value that is not a recognizable component handle in construct, so instance identity is ambiguous; fix: assign `sim.add({}::construct(..))`, `{}::construct(sim)` (registration inferred from the field assignment), or a local/array element holding one of those",
                            cf.component, cf.component, cf.component
                        ));
                    }
                };
                if cf.single && ids.len() != 1 {
                    return err(format!(
                        "hierarchy: child field {component}.{field} is a scalar handle but {} instances were assigned",
                        ids.len()
                    ));
                }
                for (i, &id) in ids.iter().enumerate() {
                    if self.insts[id].type_args.is_empty() {
                        self.insts[id].type_args = cf.type_args.clone();
                    }
                    if self.insts[id].const_args.is_empty() {
                        self.insts[id].const_args = cf.const_args.clone();
                    }
                    if self.insts[id].component != cf.component {
                        return err(format!(
                            "hierarchy: child field {field_path} ({component}.{field}) holds CompHandle<{}> but the assigned instance is {}; fix: assign a {} instance (`sim.add({}::construct(..))` / `{}::construct(sim)`) or change the field type",
                            cf.component,
                            self.insts[id].component,
                            cf.component,
                            cf.component,
                            cf.component
                        ));
                    }
                    let base = join_path(&self.insts[scope].path, field);
                    let path = if cf.single {
                        base
                    } else {
                        format!("{base}[{i}]")
                    };
                    if self.insts[id].path.is_empty() {
                        self.insts[id].path = path;
                    } else if self.insts[id].path != path && !self.insts[id].aliases.contains(&path)
                    {
                        self.insts[id].aliases.push(path);
                    }
                }
                self.insts[scope].absent_fields.remove(field);
                self.insts[scope]
                    .child_fields
                    .insert(field.to_string(), ids);
                Ok(())
            }
            None => {
                if let Val::Pending(p) = &v {
                    let marked = !p.is_self && self.is_marked(&p.component);
                    if marked {
                        let field_path = join_path(&self.insts[scope].path, field);
                        return err(format!(
                            "hierarchy: instance of {} created without sim.add is assigned to {field_path} ({component}.{field}), which is not a CompHandle<{}> field, so registration cannot be inferred; fix: declare `pub {field}: CompHandle<{}>` and assign `sim.add({}::construct(..))` / `{}::construct(sim)`, or remove the creation",
                            p.component, p.component, p.component, p.component, p.component
                        ));
                    }
                }
                if let Some(e) = arg_expr {
                    if let Some(text) = literal_config_text(e) {
                        self.insts[scope]
                            .captured_config
                            .entry(field.to_string())
                            .or_insert(text);
                    }
                }
                Ok(())
            }
        }
    }

    fn eval_bind(
        &mut self,
        c: &syn::ExprCall,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<(), EmitError> {
        let args: Vec<&Expr> = c.args.iter().collect();
        if args.len() < 3 {
            return err(format!(
                "hierarchy: bind with {} arguments in construct of {}; expected bind(caller, handle, Comp::method_ref(..))",
                args.len(),
                self.insts[scope].component
            ));
        }
        let caller = self.parse_caller_endpoint(args[0], scope, env)?;
        let callee_inst = self.parse_handle_expr(args[1], scope, env)?.ok_or_else(|| {
            EmitError(format!(
                "hierarchy: bind target handle in construct of {} ({}) is not a recognizable component handle, so the callee instance is ambiguous; fix: bind to a handle from `sim.add(Comp::construct(..))`, `Comp::construct(sim)` (registration inferred), a CompHandle field (`self.<field>`), or a local/array element holding one of those",
                self.insts[scope].display_path(),
                self.insts[scope].component
            ))
        })?;
        let (method, index, comp) = parse_method_ref(args[2], self, scope, env)?;
        if let Some(comp) = comp {
            if comp != self.insts[callee_inst].component {
                return err(format!(
                    "hierarchy: bind target is {}::{}_ref but the handle holds {}",
                    comp, method, self.insts[callee_inst].component
                ));
            }
        }
        self.add_bind(
            caller,
            Endpoint {
                inst: callee_inst,
                name: method,
                index,
            },
        )
    }

    fn add_bind(&mut self, caller: Endpoint, callee: Endpoint) -> Result<(), EmitError> {
        if self
            .binds
            .iter()
            .any(|b| b.caller == caller && b.callee == callee)
        {
            return Ok(());
        }
        if let Some(prev) = self.binds.iter().find(|b| b.caller == caller) {
            return err(format!(
                "hierarchy: caller {} is bound twice (to {} and {}); a caller field has exactly one bind",
                self.endpoint_name(&caller),
                self.endpoint_name(&prev.callee),
                self.endpoint_name(&callee)
            ));
        }
        if let Some(prev) = self.binds.iter().find(|b| b.callee == callee) {
            return err(format!(
                "hierarchy: callee {} is bound from two callers ({} and {}); unique-calling-action rule (§3) — use an indexed callee family or an arbiter component",
                self.endpoint_name(&callee),
                self.endpoint_name(&prev.caller),
                self.endpoint_name(&caller)
            ));
        }
        self.binds.push(Bind { caller, callee });
        Ok(())
    }

    fn endpoint_name(&self, e: &Endpoint) -> String {
        let idx = e.index.map(|i| format!("[{i}]")).unwrap_or_default();
        if e.inst == EXTERNAL_CALLER {
            format!("{}{idx}", e.name)
        } else {
            let p = &self.insts[e.inst].path;
            if p.is_empty() {
                format!("{}{idx}", e.name)
            } else {
                format!("{p}.{}{idx}", e.name)
            }
        }
    }

    fn parse_caller_endpoint(
        &mut self,
        e: &Expr,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<Endpoint, EmitError> {
        let e = strip_ref(e);
        match e {
            Expr::Index(ix) => {
                let mut ep = self.parse_caller_endpoint(&ix.expr, scope, env)?;
                let idx = self.eval_const(&ix.index, scope, env).ok_or_else(|| {
                    EmitError(format!(
                        "hierarchy: bind caller index in construct of {} is not an elaboration constant",
                        self.insts[scope].component
                    ))
                })?;
                ep.index = Some(idx as usize);
                Ok(ep)
            }
            Expr::Field(f) => {
                if let syn::Member::Named(id) = &f.member {
                    let field = id.to_string();
                    if let Expr::Path(p) = &*f.base {
                        if p.path.is_ident("self") {
                            return Ok(Endpoint {
                                inst: scope,
                                name: field,
                                index: None,
                            });
                        }
                    }
                    if let Some(inst) = self.parse_handle_expr(&f.base, scope, env)? {
                        return Ok(Endpoint {
                            inst,
                            name: field,
                            index: None,
                        });
                    }
                }
                err(format!(
                    "hierarchy: bind caller `{}` in construct of {} is not a recognizable caller field access",
                    e.to_token_stream(),
                    self.insts[scope].component
                ))
            }
            Expr::Path(p) if p.path.segments.len() == 1 => Ok(Endpoint {
                inst: EXTERNAL_CALLER,
                name: p.path.segments[0].ident.to_string(),
                index: None,
            }),
            _ => err(format!(
                "hierarchy: bind caller `{}` in construct of {} is not a recognizable caller field access",
                e.to_token_stream(),
                self.insts[scope].component
            )),
        }
    }

    fn parse_handle_expr(
        &mut self,
        e: &Expr,
        scope: usize,
        env: &mut HashMap<String, Val>,
    ) -> Result<Option<usize>, EmitError> {
        let e = strip_ref(e);
        match e {
            Expr::MethodCall(mc)
                if matches!(
                    mc.method.to_string().as_str(),
                    "clone" | "borrow" | "borrow_mut" | "unwrap" | "expect" | "as_ref"
                        | "as_deref"
                ) =>
            {
                // `sink.clone().unwrap()` bind target: present
                // resolves to the handle; absent errors naming
                // the child (in eval_expr's unwrap arm, via the
                // Absent hint) rather than failing to parse.
                if matches!(mc.method.to_string().as_str(), "unwrap" | "expect") {
                    return match self.eval_expr(e, scope, env)? {
                        Val::Handle(id) => Ok(Some(id)),
                        Val::Absent(hint) => err(format!(
                            "hierarchy: bind/caller targets absent optional child `{}` in construct of {} (topology is config)",
                            hint.as_deref().unwrap_or("<absent>"),
                            self.insts[scope].component
                        )),
                        _ => Ok(None),
                    };
                }
                self.parse_handle_expr(&mc.receiver, scope, env)
            }
            Expr::Field(f) => {
                if let Expr::Path(p) = &*f.base {
                    if p.path.is_ident("self") {
                        if let syn::Member::Named(id) = &f.member {
                            let field = id.to_string();
                            if self.insts[scope].absent_fields.contains_key(&field) {
                                return err(format!(
                                    "hierarchy: bind/caller targets absent optional child `{field}` of {} in this config (Option<CompHandle<..>> assigned None; topology is config, ruled (a) 2026-12-22) — guard the wiring with the same elaboration-constant condition or instantiate the child",
                                    self.insts[scope].component
                                ));
                            }
                            if let Some(ids) = self.insts[scope].child_fields.get(&field) {
                                if ids.len() == 1 {
                                    return Ok(Some(ids[0]));
                                }
                            }
                        }
                    }
                }
                match self.eval_expr(e, scope, env)? {
                    Val::Handle(id) => Ok(Some(id)),
                    Val::Pending(p) if !p.is_self => {
                        Ok(Some(self.register_pending(&p, true)))
                    }
                    Val::Absent(hint) => err(format!(
                        "hierarchy: bind/caller targets absent optional child `{}` in construct of {} (topology is config)",
                        hint.as_deref().unwrap_or("<absent>"),
                        self.insts[scope].component
                    )),
                    _ => Ok(None),
                }
            }
            Expr::Index(ix) => {
                let idx = self.eval_const(&ix.index, scope, env);
                if let Expr::Field(f) = &*ix.expr {
                    if let Expr::Path(p) = &*f.base {
                        if p.path.is_ident("self") {
                            if let syn::Member::Named(id) = &f.member {
                                if let Some(ids) =
                                    self.insts[scope].child_fields.get(&id.to_string())
                                {
                                    if let Some(i) = idx {
                                        if i >= 0 && (i as usize) < ids.len() {
                                            return Ok(Some(ids[i as usize]));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                match self.eval_expr(e, scope, env)? {
                    Val::Handle(id) => Ok(Some(id)),
                    Val::Pending(p) if !p.is_self => {
                        Ok(Some(self.register_pending(&p, true)))
                    }
                    _ => Ok(None),
                }
            }
            _ => match self.eval_expr(e, scope, env)? {
                Val::Handle(id) => Ok(Some(id)),
                Val::Pending(p) if !p.is_self => {
                    Ok(Some(self.register_pending(&p, true)))
                }
                Val::Absent(hint) => err(format!(
                    "hierarchy: bind/caller targets absent optional child `{}` in construct of {} (topology is config, ruled (a) 2026-12-22) — guard the wiring with the same elaboration-constant condition or instantiate the child",
                    hint.as_deref().unwrap_or("<absent>"),
                    self.insts[scope].component
                )),
                _ => Ok(None),
            },
        }
    }

    /// If `path` is (or is under) an absent optional child,
    /// return (absent field path, component).
    fn absent_at(&self, path: &str) -> Option<(String, String)> {
        for inst in &self.insts {
            for (field, comp) in &inst.absent_fields {
                let full = join_path(&inst.path, field);
                if path == full
                    || path
                        .strip_prefix(&full)
                        .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
                {
                    return Some((full, comp.clone()));
                }
            }
        }
        None
    }

    fn resolve_spec_endpoint(&self, spec: &str) -> Result<Endpoint, EmitError> {
        let (head, index) = match spec.rsplit_once('[') {
            Some((h, rest)) if rest.ends_with(']') && !h.ends_with('.') => {
                // Distinguish `children[0].send` (path index) from
                // `send[0]` (endpoint index): endpoint index only
                // when the bracket follows the final name segment.
                let after_last_dot = h.rsplit('.').next().unwrap_or(h);
                if after_last_dot.contains('[') {
                    (spec, None)
                } else {
                    match rest[..rest.len() - 1].parse::<usize>() {
                        Ok(idx) => (h, Some(idx)),
                        Err(_) => return err(format!("hierarchy: bad bind endpoint `{spec}`")),
                    }
                }
            }
            _ => (spec, None),
        };
        let (path, name) = match head.rsplit_once('.') {
            Some((p, n)) if !n.is_empty() => (p, n),
            _ => ("", head),
        };
        let inst = match self.find_instance(path) {
            Some(id) => id,
            None => {
                if let Some((full, comp)) = self.absent_at(path) {
                    let field = full.rsplit('.').next().unwrap_or(&full);
                    return err(format!(
                        "hierarchy: bind endpoint `{spec}` targets absent optional child `{field}` at `{full}` (Option<CompHandle<{comp}>> assigned None in this config; topology is config, ruled (a) 2026-12-22) — the child does not exist in this design; guard the bind with the same elaboration-constant condition or instantiate the child"
                    ));
                }
                return err(format!(
                    "hierarchy: bind endpoint `{spec}`: no instance at path `{path}`"
                ));
            }
        };
        Ok(Endpoint {
            inst,
            name: name.to_string(),
            index,
        })
    }

    fn find_instance(&self, path: &str) -> Option<usize> {
        if path.is_empty() {
            return Some(0);
        }
        self.insts
            .iter()
            .position(|i| i.path == path || i.aliases.iter().any(|a| a == path))
    }

    fn apply_externalize(&mut self) -> Result<(), EmitError> {
        for path in &self.cfg.externalize {
            let id = match self.find_instance(path) {
                Some(id) => id,
                None => {
                    if let Some((full, comp)) = self.absent_at(path) {
                        let field = full.rsplit('.').next().unwrap_or(&full);
                        return err(format!(
                            "hierarchy: externalize path `{path}` targets absent optional child `{field}` (Option<CompHandle<{comp}>> assigned None in this config; topology is config) — an absent child does not exist and cannot be externalized"
                        ));
                    }
                    return err(format!(
                        "hierarchy: externalize path `{path}` matches no instance"
                    ));
                }
            };
            if id == 0 {
                return err("hierarchy: cannot externalize the top component");
            }
            self.insts[id].external = true;
        }
        loop {
            let mut changed = false;
            for i in 0..self.insts.len() {
                if !self.insts[i].external {
                    if let Some(owner) = self.insts[i].owner {
                        if self.insts[owner].external {
                            self.insts[i].external = true;
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        Ok(())
    }
}

fn arg_val(v: Val) -> ArgVal {
    match v {
        Val::Handle(id) => ArgVal::Handle(id),
        Val::Handles(ids) => ArgVal::Handles(ids),
        Val::Absent(hint) => ArgVal::Absent(hint),
        Val::Pending(p) if !p.is_self => ArgVal::Pending(p),
        Val::Const(c) => ArgVal::Const(c),
        _ => ArgVal::Unknown,
    }
}

fn strip_ref(e: &Expr) -> &Expr {
    match e {
        Expr::Reference(r) => strip_ref(&r.expr),
        Expr::Paren(p) => strip_ref(&p.expr),
        Expr::Group(g) => strip_ref(&g.expr),
        _ => e,
    }
}

fn segment_generic_args(seg: &syn::PathSegment) -> (Vec<Type>, Vec<Expr>) {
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
    (tys, consts)
}

fn range_bounds(e: &Expr) -> Option<(Expr, Expr)> {
    range_bounds_inclusive(e).map(|(lo, hi, _)| (lo, hi))
}

fn range_bounds_inclusive(e: &Expr) -> Option<(Expr, Expr, bool)> {
    match strip_ref(e) {
        Expr::Range(r) => {
            let lo = r.start.as_ref().map(|e| (**e).clone())?;
            let hi = r.end.as_ref().map(|e| (**e).clone())?;
            let inclusive = matches!(r.limits, syn::RangeLimits::Closed(_));
            Some((lo, hi, inclusive))
        }
        _ => None,
    }
}

fn expr_contains_wiring(e: &Expr) -> bool {
    let text = e.to_token_stream().to_string();
    text.contains("bind")
        || text.contains("add_named")
        || text.contains(". add")
        || text.contains("add_if")
        || text.contains("add_count")
        || text.contains("present_if")
}

/// Literal plain-config value text capturable from a cl_new arg:
/// integer/bool literals, enum variant paths, ALL_CAPS consts. A
/// bare lowercase ident is a construct parameter (value unknown).
fn literal_config_text(e: &Expr) -> Option<String> {
    match e {
        Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(_) | syn::Lit::Bool(_) => Some(e.to_token_stream().to_string()),
            _ => None,
        },
        Expr::Path(p) => {
            let segs: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            let last = segs.last().cloned().unwrap_or_default();
            if segs.len() >= 2
                || (!last.is_empty()
                    && last
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            {
                Some(segs.join("::"))
            } else {
                None
            }
        }
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => {
            literal_config_text(&u.expr).map(|t| format!("-{t}"))
        }
        _ => None,
    }
}

fn parse_method_ref(
    e: &Expr,
    elab: &mut Elab,
    scope: usize,
    env: &mut HashMap<String, Val>,
) -> Result<(String, Option<usize>, Option<String>), EmitError> {
    let (path, index) = match strip_ref(e) {
        Expr::Call(c) => {
            let idx = match c.args.first() {
                Some(a) => {
                    let v = elab.eval_const(a, scope, env).ok_or_else(|| {
                        EmitError(
                            "hierarchy: bind family index is not an elaboration constant"
                                .to_string(),
                        )
                    })?;
                    Some(v as usize)
                }
                None => None,
            };
            match &*c.func {
                Expr::Path(p) => (p.path.clone(), idx),
                _ => {
                    return err(format!(
                        "hierarchy: bind method reference `{}` is not Comp::method_ref(..)",
                        e.to_token_stream()
                    ))
                }
            }
        }
        Expr::Path(p) => (p.path.clone(), None),
        _ => {
            return err(format!(
                "hierarchy: bind method reference `{}` is not Comp::method_ref(..)",
                e.to_token_stream()
            ))
        }
    };
    let segs: Vec<_> = path.segments.iter().collect();
    let last = segs.last().map(|s| s.ident.to_string()).unwrap_or_default();
    let method = last.strip_suffix("_ref").unwrap_or(&last).to_string();
    let comp = if segs.len() >= 2 {
        Some(segs[segs.len() - 2].ident.to_string())
    } else {
        None
    };
    Ok((method, index, comp))
}

// ================= specialization resolution =================

impl<'w> Elab<'w> {
    fn resolve_specializations(&mut self) -> Result<(), EmitError> {
        for id in 1..self.insts.len() {
            if self.insts[id].path.is_empty() {
                let owner_path = self.insts[id]
                    .owner
                    .map(|o| self.insts[o].path.clone())
                    .unwrap_or_default();
                let name = format!("{}_{}", self.insts[id].component.to_lowercase(), id);
                self.insts[id].path = join_path(&owner_path, &name);
                self.notes.push(format!(
                    "instance {} ({}) was created in construct but never assigned to a handle field; instantiated under a synthesized name",
                    self.insts[id].path, self.insts[id].component
                ));
            }
        }
        for id in 1..self.insts.len() {
            if self.insts[id].inferred {
                self.notes.push(format!(
                    "instance {} ({}) was created without sim.add; registration inferred from its unambiguous use as a handle (CompHandle field assignment, bind endpoint, or handle-collection element)",
                    self.insts[id].path, self.insts[id].component
                ));
            }
        }
        let mut done = vec![false; self.insts.len()];
        done[0] = true;
        self.apply_instance_override(0);
        loop {
            let mut progress = false;
            for id in 1..self.insts.len() {
                if done[id] {
                    continue;
                }
                let owner = self.insts[id].owner.unwrap_or(0);
                if !done[owner] && owner != id {
                    continue;
                }
                self.resolve_one(id, owner)?;
                done[id] = true;
                progress = true;
            }
            if done.iter().all(|d| *d) {
                break;
            }
            if !progress {
                for id in 1..self.insts.len() {
                    if !done[id] {
                        self.resolve_one(id, 0)?;
                        done[id] = true;
                    }
                }
                break;
            }
        }
        Ok(())
    }

    fn apply_instance_override(&mut self, id: usize) {
        let path = self.insts[id].path.clone();
        if let Some(over) = self.cfg.instances.get(&path).cloned() {
            merge_cfg(&mut self.insts[id].cfg, &over);
        }
        for alias in self.insts[id].aliases.clone() {
            if let Some(over) = self.cfg.instances.get(&alias).cloned() {
                merge_cfg(&mut self.insts[id].cfg, &over);
            }
        }
    }

    fn resolve_one(&mut self, id: usize, owner: usize) -> Result<(), EmitError> {
        let component = self.insts[id].component.clone();
        let def = self.def(&component)?.clone();
        let (tparams, cparams) = generic_params(&def.generics);
        let owner_cfg = self.insts[owner].cfg.clone();
        let mut cfg = EmitConfig::new(&component);
        for (i, p) in tparams.iter().enumerate() {
            if let Some(t) = self.insts[id].type_args.get(i) {
                cfg.type_params
                    .insert(p.clone(), subst_type_text(t, &owner_cfg));
            }
        }
        for (i, p) in cparams.iter().enumerate() {
            if let Some(e) = self.insts[id].const_args.get(i) {
                if let Some(v) = self.const_eval_cfg(e, Some(&owner_cfg)) {
                    cfg.const_params.insert(p.clone(), v as i64);
                }
            }
        }
        for (k, v) in &self.insts[id].captured_config {
            cfg.config_values.insert(k.clone(), v.clone());
        }
        for (k, v) in &self.insts[id].inferred_lengths {
            cfg.field_lengths.insert(k.clone(), *v);
        }
        cfg.mutations = self.cfg.top.mutations;
        cfg.probe_policy = self.cfg.probe_policy.clone();
        cfg.dialect = self.cfg.top.dialect;
        cfg.latency_sim_model = self.cfg.top.latency_sim_model;
        self.insts[id].cfg = cfg;
        self.apply_instance_override(id);
        Ok(())
    }

    fn caller_field_shape(
        &self,
        inst: usize,
        field: &str,
    ) -> Result<Option<(bool, Option<usize>)>, EmitError> {
        let component = &self.insts[inst].component;
        let def = self.def(component)?;
        for fd in &def.fields {
            if fd.name == field {
                if fd.class != FieldClass::Caller {
                    return err(format!(
                        "hierarchy: bind caller {}.{} is not a #[caller] field",
                        self.insts[inst].display_path(),
                        field
                    ));
                }
                return Ok(Some(match &fd.ty {
                    Type::Array(a) => (
                        true,
                        self.const_eval_cfg(&a.len, Some(&self.insts[inst].cfg))
                            .map(|v| v as usize),
                    ),
                    _ => {
                        let (head, _, _) = type_head(&fd.ty).unwrap_or_default();
                        if head == "Vec" {
                            (true, self.insts[inst].cfg.field_lengths.get(field).copied())
                        } else {
                            (false, Some(1))
                        }
                    }
                }));
            }
        }
        Ok(None)
    }

    fn callee_method_kind(&self, inst: usize, method: &str) -> Result<Option<bool>, EmitError> {
        let component = &self.insts[inst].component;
        for m in self.world.methods_of(component) {
            if m.name == method {
                return match &m.kind {
                    MethodKind::Callee { family, .. } => Ok(Some(*family)),
                    _ => err(format!(
                        "hierarchy: bind callee {}.{} is not a #[callee] method",
                        self.insts[inst].display_path(),
                        method
                    )),
                };
            }
        }
        Ok(None)
    }

    fn check_binds(&mut self) -> Result<(), EmitError> {
        for bind in self.binds.clone() {
            if bind.caller.inst != EXTERNAL_CALLER {
                match self.caller_field_shape(bind.caller.inst, &bind.caller.name)? {
                    None => {
                        return err(format!(
                            "hierarchy: bind caller {}: component {} has no caller field {}",
                            self.endpoint_name(&bind.caller),
                            self.insts[bind.caller.inst].component,
                            bind.caller.name
                        ))
                    }
                    Some((is_array, len)) => {
                        if is_array && bind.caller.index.is_none() {
                            return err(format!(
                                "hierarchy: bind caller {} is a caller array; bind each element ({}[i])",
                                self.endpoint_name(&bind.caller),
                                self.endpoint_name(&bind.caller)
                            ));
                        }
                        if !is_array && bind.caller.index.is_some() {
                            return err(format!(
                                "hierarchy: bind caller {} indexes a scalar caller field",
                                self.endpoint_name(&bind.caller)
                            ));
                        }
                        if let (Some(i), Some(n)) = (bind.caller.index, len) {
                            if i >= n {
                                return err(format!(
                                    "hierarchy: bind caller {} index out of bounds (len {n})",
                                    self.endpoint_name(&bind.caller)
                                ));
                            }
                        }
                    }
                }
            }
            match self.callee_method_kind(bind.callee.inst, &bind.callee.name)? {
                None => {
                    return err(format!(
                        "hierarchy: bind callee {}: component {} has no callee method {}",
                        self.endpoint_name(&bind.callee),
                        self.insts[bind.callee.inst].component,
                        bind.callee.name
                    ))
                }
                Some(family) => {
                    if family && bind.callee.index.is_none() {
                        return err(format!(
                            "hierarchy: bind callee {} is an indexed family; bind with a family index ({}[i])",
                            self.endpoint_name(&bind.callee),
                            self.endpoint_name(&bind.callee)
                        ));
                    }
                    if !family && bind.callee.index.is_some() {
                        return err(format!(
                            "hierarchy: bind callee {} indexes a non-family callee method",
                            self.endpoint_name(&bind.callee)
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Textual caller-site count: the forwarded-interface test
    /// (zero) and the blackbox-shell group count.
    fn caller_sites(&self, ep: &Endpoint) -> usize {
        if ep.inst == EXTERNAL_CALLER {
            return 1;
        }
        let comp = &self.insts[ep.inst].component;
        caller_sites_in(self.world, comp, &ep.name)
    }

    /// Expanded caller-instance count for sizing a bound
    /// callee's `method_sites`: textual sites plus bounded
    /// repetitions (loop unroll / helper / callee-site
    /// instances), each of which gets its own port group in
    /// synth lowering. Counted structurally from emission of
    /// the caller component under its current specialization
    /// (its own `method_sites` expand caller sites inside its
    /// callee bodies, hence the fixpoint in `emit`). A blackbox
    /// caller keeps the textual count: its external body's
    /// instance count is not statically known and repeated
    /// evaluations owe mutual exclusion. A non-synth caller
    /// likewise keeps the textual count (hierarchy rejects it
    /// later if it has own logic).
    fn expanded_caller_sites(&mut self, ep: &Endpoint) -> Result<usize, EmitError> {
        if ep.inst == EXTERNAL_CALLER {
            return Ok(1);
        }
        let textual = self.caller_sites(ep);
        if textual == 0 {
            return Ok(0);
        }
        let comp = self.insts[ep.inst].component.clone();
        let plain_float_latency = self.insts[ep.inst].cfg.latency_sim_model
            && self.world.has_float_latency(&comp);
        if self.def(&comp)?.component != Some(SynthClass::Synth) && !plain_float_latency {
            return Ok(textual);
        }
        let sites_key: Vec<(String, usize)> = self.insts[ep.inst]
            .cfg
            .method_sites
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let cache_key = (ep.inst, ep.name.clone(), sites_key);
        if let Some(&n) = self.caller_count_cache.get(&cache_key) {
            return Ok(n);
        }
        let world = self.filtered_world(&comp)?;
        let mut cfg = self.insts[ep.inst].cfg.clone();
        cfg.component = comp.clone();
        cfg.module_name = Some(comp.clone());
        let emitted = emit_component(&world, &cfg).map_err(|e| {
            EmitError(format!(
                "hierarchy: counting caller instances of {} ({comp}): {}",
                self.endpoint_name(ep),
                e.0
            ))
        })?;
        let n = emitted
            .ports
            .iter()
            .filter(|g| g.kind == PortKind::Caller && g.name == ep.name)
            .map(|g| g.site_index.map(|i| i + 1).unwrap_or(1))
            .max()
            .unwrap_or(0);
        self.caller_count_cache.insert(cache_key, n);
        Ok(n)
    }

    fn is_forwarded(&self, ep: &Endpoint) -> bool {
        ep.inst != EXTERNAL_CALLER && self.caller_sites(ep) == 0
    }
}

fn merge_cfg(dst: &mut EmitConfig, over: &EmitConfig) {
    if over.module_name.is_some() {
        dst.module_name = over.module_name.clone();
    }
    for (k, v) in &over.type_params {
        dst.type_params.insert(k.clone(), v.clone());
    }
    for (k, v) in &over.const_params {
        dst.const_params.insert(k.clone(), *v);
    }
    for (k, v) in &over.field_lengths {
        dst.field_lengths.insert(k.clone(), *v);
    }
    for (k, v) in &over.config_values {
        dst.config_values.insert(k.clone(), v.clone());
    }
    for (k, v) in &over.method_sites {
        dst.method_sites.insert(k.clone(), *v);
    }
    if !over.order_before.is_empty() {
        dst.order_before = over.order_before.clone();
    }
    for (k, v) in &over.probe_policy {
        dst.probe_policy.insert(k.clone(), *v);
    }
    if over.latency_sim_model {
        dst.latency_sim_model = true;
    }
}

fn subst_type_text(ty: &Type, owner_cfg: &EmitConfig) -> String {
    if let Type::Path(p) = ty {
        if p.path.segments.len() == 1 {
            let seg = &p.path.segments[0];
            if matches!(seg.arguments, syn::PathArguments::None) {
                if let Some(text) = owner_cfg.type_params.get(&seg.ident.to_string()) {
                    return text.clone();
                }
            }
        }
    }
    let mut text = ty.to_token_stream().to_string();
    for (param, value) in &owner_cfg.type_params {
        text = replace_ident(&text, param, value);
    }
    text.replace(' ', "")
}

fn replace_ident(text: &str, ident: &str, value: &str) -> String {
    let mut out = String::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            cur.push(c);
        } else {
            if cur == ident {
                out.push_str(value);
            } else {
                out.push_str(&cur);
            }
            cur.clear();
            out.push(c);
        }
    }
    if cur == ident {
        out.push_str(value);
    } else {
        out.push_str(&cur);
    }
    out
}

// ================= module emission + wiring =================

struct Wiring {
    top_ports: Vec<PortGroup>,
    wires: Vec<(String, u32)>,
    assigns: Vec<String>,
    driven: HashSet<String>,
    shapes: BTreeSet<String>,
}

impl Wiring {
    fn wire(&mut self, name: &str, width: u32) {
        if width > 0 && !self.wires.iter().any(|(n, _)| n == name) {
            self.wires.push((name.to_string(), width));
        }
    }
    fn assign(&mut self, lhs: &str, rhs: &str) -> Result<(), EmitError> {
        if !self.driven.insert(lhs.to_string()) {
            return err(format!(
                "hierarchy: internal net {lhs} driven twice (wiring bug or duplicate bind)"
            ));
        }
        self.assigns.push(format!("assign {lhs} = {rhs};"));
        Ok(())
    }
    fn top_port(&mut self, group: PortGroup) -> Result<(), EmitError> {
        if self.top_ports.iter().any(|g| g.prefix == group.prefix) {
            return err(format!(
                "hierarchy: top port name {} collides (two interfaces map to the same top-level name); rename a field/method or bind one of them",
                group.prefix
            ));
        }
        self.top_ports.push(group);
        Ok(())
    }
}

fn net_name(inst: &Inst, group: &PortGroup, suffix: &str) -> String {
    format!("w_{}_{}_{}", inst.instance_name(), group.prefix, suffix)
}

fn group_suffixes(group: &PortGroup) -> Vec<(&'static str, u32)> {
    let mut out = Vec::new();
    if !group.rdy_only {
        out.push(("valid", 1));
    }
    out.push(("ready", 1));
    if group.arg_width > 0 && !group.rdy_only {
        out.push(("arg", group.arg_width));
    }
    if group.ret_width > 0 && !group.rdy_only {
        out.push(("ret", group.ret_width));
    }
    out
}

impl<'w> Elab<'w> {
    fn emit(&mut self) -> Result<EmittedDesign, EmitError> {
        // Callee method_sites from bound caller instance counts,
        // iterated to a fixpoint: a caller's expanded count can
        // itself grow when its own callee methods gain sites
        // (caller sites inside a callee body repeat per callee
        // site). Counts only grow; a cycle that expands without
        // bound is a named error, not a hang.
        let user_overrides: std::collections::HashSet<(usize, String)> = self
            .insts
            .iter()
            .enumerate()
            .flat_map(|(i, inst)| {
                inst.cfg
                    .method_sites
                    .keys()
                    .map(move |m| (i, m.clone()))
            })
            .collect();
        let mut converged = false;
        for _round in 0..32 {
            let mut required_sites: BTreeMap<(usize, String), usize> = BTreeMap::new();
            for bind in self.binds.clone() {
                let sites = self.expanded_caller_sites(&bind.caller)?.max(1);
                if sites > 8192 {
                    return err(format!(
                        "hierarchy: bind {} -> {}: expanded caller instance count {sites} exceeds the structural bound (cyclic caller-site expansion?)",
                        self.endpoint_name(&bind.caller),
                        self.endpoint_name(&bind.callee)
                    ));
                }
                let key = (bind.callee.inst, bind.callee.name.clone());
                let e = required_sites.entry(key).or_insert(0);
                *e = (*e).max(sites);
            }
            let mut changed = false;
            for ((inst, method), sites) in &required_sites {
                if self.insts[*inst].external {
                    continue;
                }
                let current = self.insts[*inst]
                    .cfg
                    .method_sites
                    .get(method)
                    .copied()
                    .unwrap_or(1);
                if *sites > current {
                    if user_overrides.contains(&(*inst, method.clone())) {
                        return err(format!(
                            "hierarchy: {}.{} needs method_sites={sites} for its bound caller instances but the instance override sets {current}",
                            self.insts[*inst].display_path(),
                            method
                        ));
                    }
                    self.insts[*inst]
                        .cfg
                        .method_sites
                        .insert(method.clone(), *sites);
                    changed = true;
                }
            }
            if !changed {
                converged = true;
                break;
            }
        }
        if !converged {
            return err(
                "hierarchy: caller instance counts did not converge (cyclic caller-site expansion through callee bodies)",
            );
        }

        let top_module = self
            .cfg
            .top
            .module_name
            .clone()
            .unwrap_or_else(|| self.insts[0].component.clone());

        // Which instances contribute a core/leaf module?
        let mut has_module = vec![false; self.insts.len()];
        for id in 0..self.insts.len() {
            if self.insts[id].external {
                continue;
            }
            let comp = self.insts[id].component.clone();
            if !self.has_own_logic(&comp)? {
                continue;
            }
            let def = self.def(&comp)?;
            match def.component {
                Some(SynthClass::Synth) | Some(SynthClass::Blackbox) => {
                    has_module[id] = true;
                }
                _ if self.insts[id].cfg.latency_sim_model
                    && self.world.has_float_latency(&comp) =>
                {
                    // Plain float-latency component under the
                    // simulation-model opt-in: emits its core
                    // (NON-SYNTHESIZABLE real arithmetic,
                    // exact queue/countdown contract).
                    has_module[id] = true;
                }
                _ => {
                    // D1 opt-in is not weakened: an unmarked
                    // component with own logic is refused whether
                    // or not it also holds children; the message
                    // names the component path and the exact
                    // fixes (mark synth / externalize / split).
                    let path = self.insts[id].display_path();
                    let mixed = !self.insts[id].child_fields.is_empty();
                    let what = if mixed {
                        "has own logic and child instances (mixed logic+children)"
                    } else {
                        "has own logic"
                    };
                    let externalize = if self.insts[id].path.is_empty() {
                        "externalize is not available for the top component".to_string()
                    } else {
                        format!(
                            "externalize it with DesignConfig::externalize(\"{}\") so its interfaces become top ports and it is not instantiated",
                            self.insts[id].path
                        )
                    };
                    let split = if mixed {
                        format!(
                            "; or (3) split {comp}: move the own logic into a marked #[cl_component(synth)] child component and keep only the child CompHandle fields and wiring in {comp} (or move the children out and keep {comp} as the marked logic component)"
                        )
                    } else {
                        String::new()
                    };
                    let sim_hint = if self.world.has_float_latency(&comp) {
                        "; or (4) opt into DesignConfig::latency_sim_model(true) for a NON-SYNTHESIZABLE simulation model of its float #[latency] methods (same cycle contract/function), or substitute an exact-contract stdlib unit through the autosynth registry"
                    } else {
                        ""
                    };
                    return err(format!(
                        "hierarchy: instance {path} ({comp}) {what} but {comp} is not marked #[cl_component(synth)] or #[cl_component(blackbox)] (D1 opt-in); fix one of: (1) mark it #[cl_component(synth)] if the logic is in the synthesizable subset (#[cl_component(blackbox)] if the body is external); (2) {externalize}{split}{sim_hint}"
                    ));
                }
            }
        }

        // Emit modules, shared per specialization.
        let mut modules: Vec<Emitted> = Vec::new();
        let mut module_keys: HashMap<String, usize> = HashMap::new();
        let mut used_names: HashSet<String> = HashSet::new();
        used_names.insert(top_module.clone());
        let mut shapes: BTreeSet<String> = BTreeSet::new();
        for id in 0..self.insts.len() {
            if !has_module[id] {
                continue;
            }
            let comp = self.insts[id].component.clone();
            let has_children = !self.insts[id].child_fields.is_empty();
            let desired = self.insts[id].cfg.module_name.clone().unwrap_or_else(|| {
                if has_children {
                    format!("{comp}_core")
                } else {
                    comp.clone()
                }
            });
            let key = specialization_key(&self.insts[id].cfg, &desired);
            if let Some(&idx) = module_keys.get(&key) {
                self.insts[id].module = Some(idx);
                continue;
            }
            let mut name = desired.clone();
            let mut n = 2;
            while used_names.contains(&name) {
                name = format!("{desired}_{n}");
                n += 1;
            }
            used_names.insert(name.clone());
            let world = self.filtered_world(&comp)?;
            let mut cfg = self.insts[id].cfg.clone();
            cfg.component = comp.clone();
            cfg.expose_versions = self.cfg.expose_versions;
            cfg.module_name = Some(name);
            let emitted = emit_component(&world, &cfg).map_err(|e| {
                EmitError(format!(
                    "hierarchy: instance {} ({comp}): {}",
                    self.insts[id].display_path(),
                    e.0
                ))
            })?;
            shapes.extend(emitted.shapes.iter().cloned());
            let idx = modules.len();
            module_keys.insert(key, idx);
            modules.push(emitted);
            self.insts[id].module = Some(idx);
        }
        if self.insts.iter().filter(|i| !i.external).count() > 1 {
            shapes.insert("child-instance".to_string());
        }
        if self.insts.iter().any(|i| !i.aliases.is_empty()) {
            shapes.insert("shared-instance".to_string());
        }
        if self.insts.iter().any(|i| i.external) {
            shapes.insert("externalized-instance".to_string());
        }
        if self.insts.iter().any(|i| i.inferred) {
            shapes.insert("inferred-registration".to_string());
        }
        for id in 1..self.insts.len() {
            if !self.insts[id].external
                && self.def(&self.insts[id].component)?.component == Some(SynthClass::Blackbox)
            {
                shapes.insert("blackbox-child".to_string());
            }
        }

        // Instance-name collisions.
        let mut seen_names: HashMap<String, String> = HashMap::new();
        for id in 0..self.insts.len() {
            if self.insts[id].module.is_none() {
                continue;
            }
            let name = self.insts[id].instance_name();
            if let Some(prev) = seen_names.insert(name.clone(), self.insts[id].path.clone()) {
                return err(format!(
                    "hierarchy: instance name {name} collides between paths `{prev}` and `{}`",
                    self.insts[id].path
                ));
            }
        }

        let mut w = Wiring {
            top_ports: Vec::new(),
            wires: Vec::new(),
            assigns: Vec::new(),
            driven: HashSet::new(),
            shapes,
        };
        // Nets for every instantiated module port group. Instance
        // outputs drive their nets.
        for id in 0..self.insts.len() {
            if let Some(midx) = self.insts[id].module {
                for group in modules[midx].ports.clone() {
                    for (suffix, width) in group_suffixes(&group) {
                        w.wire(&net_name(&self.insts[id], &group, suffix), width);
                    }
                    match group.kind {
                        PortKind::Callee => {
                            w.driven.insert(net_name(&self.insts[id], &group, "ready"));
                            if group.ret_width > 0 {
                                w.driven.insert(net_name(&self.insts[id], &group, "ret"));
                            }
                        }
                        PortKind::Caller => {
                            if !group.rdy_only {
                                w.driven.insert(net_name(&self.insts[id], &group, "valid"));
                                if group.arg_width > 0 {
                                    w.driven.insert(net_name(&self.insts[id], &group, "arg"));
                                }
                            }
                        }
                    }
                }
            }
        }

        let bound_callees: HashSet<Endpoint> =
            self.binds.iter().map(|b| b.callee.clone()).collect();
        let bound_callers: HashSet<Endpoint> =
            self.binds.iter().map(|b| b.caller.clone()).collect();

        for bind in self.binds.clone() {
            self.wire_bind(&mut w, &modules, &bind)?;
        }
        self.wire_unbound(&mut w, &modules, &bound_callees, &bound_callers)?;

        // Defensive tie-off: every net must be driven.
        for (name, width) in w.wires.clone() {
            if !w.driven.contains(&name) {
                self.notes.push(format!(
                    "internal net {name} had no driver and was tied to 0"
                ));
                w.assign(&name, &format!("{width}'b0"))?;
            }
        }

        // Leaf-binding table for the design (C3): instance-path
        // prefixed leaves; obs ports are wrapper outputs wired
        // to each instance module's obs ports.
        let mut design_signals: Vec<(usize, VersionSignal)> = Vec::new();
        {
            let mut used: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for id in 0..self.insts.len() {
                if let Some(midx) = self.insts[id].module {
                    for sig in &modules[midx].signals {
                        let mut dsig = sig.clone();
                        if !self.insts[id].path.is_empty() {
                            dsig.leaf =
                                format!("{}.{}", self.insts[id].path, sig.leaf);
                        }
                        for (phase, slot) in [
                            ("q", &mut dsig.q),
                            ("v", &mut dsig.v),
                            ("c", &mut dsig.c),
                            ("d", &mut dsig.d),
                        ] {
                            if let Some(ps) = slot {
                                if self.cfg.expose_versions {
                                    let leaf_san: String = dsig
                                        .leaf
                                        .chars()
                                        .map(|c| {
                                            if c.is_ascii_alphanumeric()
                                                || c == '_'
                                            {
                                                c
                                            } else {
                                                '_'
                                            }
                                        })
                                        .collect();
                                    let base =
                                        format!("obs_{leaf_san}_{phase}");
                                    let mut name = base.clone();
                                    let mut n = 2;
                                    while !used.insert(name.clone()) {
                                        name = format!("{base}_{n}");
                                        n += 1;
                                    }
                                    // expr keeps the module obs port
                                    // name for wrapper wiring.
                                    ps.expr = ps.obs.clone().unwrap_or_default();
                                    ps.obs = Some(name);
                                } else {
                                    ps.obs = None;
                                }
                            }
                        }
                        design_signals.push((id, dsig));
                    }
                }
            }
            if self.cfg.expose_versions && !design_signals.is_empty() {
                w.shapes.insert("expose-versions".to_string());
            }
        }
        // A simulation-model module inside a design flags
        // the whole design header, not just its own module.
        for m in &modules {
            for n in &m.notes {
                if n.starts_with("NON-SYNTHESIZABLE") && !self.notes.contains(n) {
                    self.notes.push(n.clone());
                }
            }
        }
        let wrapper =
            self.assemble_wrapper(&top_module, &modules, &w, &design_signals);
        let mut sv = String::new();
        sv.push_str(&format!(
            "// Generated by ratchet-sv emit_design from top component {}.\n",
            self.insts[0].component
        ));
        sv.push_str(
            "// Hierarchy is elaborated into the flattened top wrapper (bind is\n// elaboration wiring, not module encapsulation); leaf/core modules\n// precede it. Async active-high rst (D9b) throughout.\n",
        );
        if self.cfg.top.dialect == Dialect::Vpp {
            sv.push_str(
                "// VPP dialect (.vpp): DO NOT EDIT -- re-emit from the Ratchet\n// source to reconfigure (widths/topology are baked per\n// specialization). Run through VPP (leaf modules first, as\n// emitted) to obtain Verilog.\n// UNOPTFLAT suppression spans the whole design: the wrapper\n// waiver alone comes after the leaf modules, but ready/valid\n// block-level cycles (logically acyclic, see leaf headers)\n// are attributed to leaf shadow regs.\n/*verilator lint_off UNOPTFLAT*/\n",
            );
        }
        for note in &self.notes {
            sv.push_str(&format!("// note: {note}\n"));
        }
        for m in &modules {
            sv.push('\n');
            sv.push_str(&m.sv);
        }
        sv.push('\n');
        sv.push_str(&wrapper);
        if self.cfg.top.dialect == Dialect::Vpp {
            sv.push_str("/*verilator lint_on UNOPTFLAT*/\n");
        }

        let mut cost = CostReport { sites: Vec::new() };
        for m in &modules {
            cost.sites.extend(m.cost_report.sites.iter().cloned());
        }
        let instances = (0..self.insts.len())
            .map(|id| InstanceInfo {
                path: self.insts[id].path.clone(),
                instance_name: self.insts[id].instance_name(),
                component: self.insts[id].component.clone(),
                module_name: match self.insts[id].module {
                    Some(midx) => modules[midx].module_name.clone(),
                    None if id == 0 => top_module.clone(),
                    None => String::new(),
                },
                external: self.insts[id].external,
            })
            .collect();
        Ok(EmittedDesign {
            sv,
            dialect: self.cfg.top.dialect,
            top_module,
            component: self.insts[0].component.clone(),
            ports: w.top_ports,
            instances,
            modules: modules.iter().map(|m| m.module_name.clone()).collect(),
            cost_report: cost,
            shapes: w.shapes,
            notes: self.notes.clone(),
            signals: design_signals
                .into_iter()
                .map(|(_, sig)| sig)
                .collect(),
        })
    }

    /// World with the component's handle fields and forwarded
    /// (zero-site) caller fields removed, for core emission.
    fn filtered_world(&self, component: &str) -> Result<World, EmitError> {
        let child_names: HashSet<String> = self
            .child_fields(component)?
            .into_iter()
            .map(|cf| cf.field)
            .collect();
        // Zero-site caller fields are forwarded interfaces and are
        // removed from the core — unless an action references the
        // field (caller-array len() shape read).
        let body_text: String = self
            .world
            .methods_of(component)
            .iter()
            .filter(|m| m.name != "construct")
            .map(|m| m.block.to_token_stream().to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let mut structs = self.world.structs.clone();
        if let Some(def) = structs.get_mut(component) {
            def.fields.retain(|f| {
                if child_names.contains(&f.name) {
                    return false;
                }
                if f.class == FieldClass::Caller
                    && caller_sites_in(self.world, component, &f.name) == 0
                    && !body_text.contains(&format!("self . {}", f.name))
                {
                    return false;
                }
                true
            });
        }
        Ok(World {
            structs,
            enums: self.world.enums.clone(),
            impls: self.world.impls.clone(),
            fns: self.world.fns.clone(),
            consts: self.world.consts.clone(),
            aliases: self.world.aliases.clone(),
            interfaces: self.world.interfaces.clone(),
            latency_units: self.world.latency_units.clone(),
        })
    }

    fn callee_groups(
        &self,
        modules: &[Emitted],
        inst: usize,
        method: &str,
        family_index: Option<usize>,
    ) -> Vec<PortGroup> {
        let Some(midx) = self.insts[inst].module else {
            return Vec::new();
        };
        let mut groups: Vec<PortGroup> = modules[midx]
            .ports
            .iter()
            .filter(|g| {
                g.kind == PortKind::Callee && g.name == method && g.family_index == family_index
            })
            .cloned()
            .collect();
        groups.sort_by_key(|g| g.site_index.unwrap_or(0));
        groups
    }

    fn caller_groups(
        &self,
        modules: &[Emitted],
        inst: usize,
        field: &str,
        caller_index: Option<usize>,
    ) -> Vec<PortGroup> {
        let Some(midx) = self.insts[inst].module else {
            return Vec::new();
        };
        let mut groups: Vec<PortGroup> = modules[midx]
            .ports
            .iter()
            .filter(|g| {
                g.kind == PortKind::Caller && g.name == field && g.caller_index == caller_index
            })
            .cloned()
            .collect();
        groups.sort_by_key(|g| g.site_index.unwrap_or(0));
        groups
    }

    fn wire_bind(
        &mut self,
        w: &mut Wiring,
        modules: &[Emitted],
        bind: &Bind,
    ) -> Result<(), EmitError> {
        let caller = &bind.caller;
        let callee = &bind.callee;
        let caller_external_inst =
            caller.inst != EXTERNAL_CALLER && self.insts[caller.inst].external;
        let callee_external = self.insts[callee.inst].external;
        if caller_external_inst && callee_external {
            self.notes.push(format!(
                "bind {} -> {} is entirely outside the design (both externalized); ignored",
                self.endpoint_name(caller),
                self.endpoint_name(callee)
            ));
            return Ok(());
        }
        let forwarded = self.is_forwarded(caller);
        let external_caller_side =
            forwarded || caller.inst == EXTERNAL_CALLER || caller_external_inst;
        w.shapes.insert("bind-wiring".to_string());
        if callee.index.is_some() {
            w.shapes.insert("callee-family-wiring".to_string());
        }
        if caller.index.is_some() {
            w.shapes.insert("caller-array-wiring".to_string());
        }

        if external_caller_side {
            if forwarded {
                w.shapes.insert("forwarded-interface".to_string());
            }
            // Base name for the top-level group(s).
            let base = if caller.inst == EXTERNAL_CALLER {
                caller.name.clone()
            } else if caller.inst == 0 {
                caller.name.clone()
            } else {
                format!(
                    "{}_{}",
                    self.insts[caller.inst].instance_name(),
                    caller.name
                )
            };
            let base = match caller.index {
                Some(i) => format!("{base}_{i}"),
                None => base,
            };
            if callee_external {
                if caller.inst == EXTERNAL_CALLER {
                    self.notes.push(format!(
                        "bind {} -> {} is entirely outside the design; ignored",
                        self.endpoint_name(caller),
                        self.endpoint_name(callee)
                    ));
                    return Ok(());
                }
                // Forwarded into an externalized instance:
                // feedthrough pair preserving exact semantics.
                w.shapes.insert("feedthrough".to_string());
                let (arg_w, ret_w, arg_t, ret_t, arg_slices, ret_slices) =
                    self.caller_field_types(caller.inst, &caller.name)?;
                let req = PortGroup {
                    prefix: format!("{base}_req"),
                    kind: PortKind::Callee,
                    name: caller.name.clone(),
                    family_index: None,
                    caller_index: caller.index,
                    site_index: None,
                    arg_width: arg_w,
                    ret_width: ret_w,
                    arg_type: arg_t.clone(),
                    ret_type: ret_t.clone(),
                    rdy_only: false,
                    arg_slices: arg_slices.clone(),
                    ret_slices: ret_slices.clone(),
                };
                let ext = PortGroup {
                    prefix: format!("{base}_ext"),
                    kind: PortKind::Caller,
                    name: caller.name.clone(),
                    family_index: None,
                    caller_index: caller.index,
                    site_index: None,
                    arg_width: arg_w,
                    ret_width: ret_w,
                    arg_type: arg_t,
                    ret_type: ret_t,
                    rdy_only: false,
                    arg_slices,
                    ret_slices,
                };
                w.assign(&format!("{base}_ext_valid"), &format!("{base}_req_valid"))?;
                w.assign(&format!("{base}_req_ready"), &format!("{base}_ext_ready"))?;
                if arg_w > 0 {
                    w.assign(&format!("{base}_ext_arg"), &format!("{base}_req_arg"))?;
                }
                if ret_w > 0 {
                    w.assign(&format!("{base}_req_ret"), &format!("{base}_ext_ret"))?;
                }
                w.top_port(req)?;
                w.top_port(ext)?;
                return Ok(());
            }
            // External/forwarded caller drives internal callee.
            let kgroups = self.callee_groups(modules, callee.inst, &callee.name, callee.index);
            if kgroups.is_empty() {
                return err(format!(
                    "hierarchy: bind callee {} has no port groups (component {} emitted no core module)",
                    self.endpoint_name(callee),
                    self.insts[callee.inst].component
                ));
            }
            let n_sites = if caller_external_inst {
                self.expanded_caller_sites(&caller.clone())?.max(1)
            } else {
                1
            };
            for (s, kg) in kgroups.iter().enumerate() {
                if s < n_sites {
                    let prefix = if n_sites > 1 {
                        format!("{base}_s{s}")
                    } else {
                        base.clone()
                    };
                    w.assign(
                        &net_name(&self.insts[callee.inst], kg, "valid"),
                        &format!("{prefix}_valid"),
                    )?;
                    w.assign(
                        &format!("{prefix}_ready"),
                        &net_name(&self.insts[callee.inst], kg, "ready"),
                    )?;
                    if kg.arg_width > 0 {
                        w.assign(
                            &net_name(&self.insts[callee.inst], kg, "arg"),
                            &format!("{prefix}_arg"),
                        )?;
                    }
                    if kg.ret_width > 0 {
                        w.assign(
                            &format!("{prefix}_ret"),
                            &net_name(&self.insts[callee.inst], kg, "ret"),
                        )?;
                    }
                    w.top_port(PortGroup {
                        prefix,
                        kind: PortKind::Callee,
                        name: caller.name.clone(),
                        family_index: callee.index,
                        caller_index: caller.index,
                        site_index: if n_sites > 1 { Some(s) } else { None },
                        arg_width: kg.arg_width,
                        ret_width: kg.ret_width,
                        arg_type: kg.arg_type.clone(),
                        ret_type: kg.ret_type.clone(),
                        rdy_only: false,
                        arg_slices: kg.arg_slices.clone(),
                        ret_slices: kg.ret_slices.clone(),
                    })?;
                } else {
                    self.tie_callee_site(w, callee.inst, kg)?;
                }
            }
            return Ok(());
        }

        // Internal caller with sites.
        let cgroups = self.caller_groups(modules, caller.inst, &caller.name, caller.index);
        if cgroups.is_empty() {
            return err(format!(
                "hierarchy: bind caller {} has no port groups (component {} emitted no core module, or the field has no call sites)",
                self.endpoint_name(caller),
                self.insts[caller.inst].component
            ));
        }
        if callee_external {
            // Binds into an externalized instance become top
            // Caller groups named after the caller endpoint.
            let base = if caller.inst == 0 {
                caller.name.clone()
            } else {
                format!(
                    "{}_{}",
                    self.insts[caller.inst].instance_name(),
                    caller.name
                )
            };
            let base = match caller.index {
                Some(i) => format!("{base}_{i}"),
                None => base,
            };
            for (s, cg) in cgroups.iter().enumerate() {
                let prefix = if cgroups.len() > 1 {
                    format!("{base}_s{s}")
                } else {
                    base.clone()
                };
                if cg.rdy_only {
                    w.assign(
                        &net_name(&self.insts[caller.inst], cg, "ready"),
                        &format!("{prefix}_ready"),
                    )?;
                } else {
                    w.assign(
                        &format!("{prefix}_valid"),
                        &net_name(&self.insts[caller.inst], cg, "valid"),
                    )?;
                    w.assign(
                        &net_name(&self.insts[caller.inst], cg, "ready"),
                        &format!("{prefix}_ready"),
                    )?;
                    if cg.arg_width > 0 {
                        w.assign(
                            &format!("{prefix}_arg"),
                            &net_name(&self.insts[caller.inst], cg, "arg"),
                        )?;
                    }
                    if cg.ret_width > 0 {
                        w.assign(
                            &net_name(&self.insts[caller.inst], cg, "ret"),
                            &format!("{prefix}_ret"),
                        )?;
                    }
                }
                w.top_port(PortGroup {
                    prefix,
                    kind: PortKind::Caller,
                    name: caller.name.clone(),
                    family_index: None,
                    caller_index: caller.index,
                    site_index: if cgroups.len() > 1 { Some(s) } else { None },
                    arg_width: cg.arg_width,
                    ret_width: cg.ret_width,
                    arg_type: cg.arg_type.clone(),
                    ret_type: cg.ret_type.clone(),
                    rdy_only: cg.rdy_only,
                    arg_slices: cg.arg_slices.clone(),
                    ret_slices: cg.ret_slices.clone(),
                })?;
            }
            return Ok(());
        }

        // Internal caller -> internal callee, site by site.
        let kgroups = self.callee_groups(modules, callee.inst, &callee.name, callee.index);
        if kgroups.is_empty() {
            return err(format!(
                "hierarchy: bind callee {} has no port groups (component {} emitted no core module)",
                self.endpoint_name(callee),
                self.insts[callee.inst].component
            ));
        }
        if cgroups.len() > kgroups.len() {
            return err(format!(
                "hierarchy: bind {} -> {}: caller has {} sites but callee emitted {} site groups",
                self.endpoint_name(caller),
                self.endpoint_name(callee),
                cgroups.len(),
                kgroups.len()
            ));
        }
        for (s, kg) in kgroups.iter().enumerate() {
            if s >= cgroups.len() {
                self.tie_callee_site(w, callee.inst, kg)?;
                continue;
            }
            let cg = &cgroups[s];
            if cg.arg_width != kg.arg_width || cg.ret_width != kg.ret_width {
                return err(format!(
                    "hierarchy: bind {} -> {} width mismatch: caller arg/ret {}/{} bits, callee {}/{} bits",
                    self.endpoint_name(caller),
                    self.endpoint_name(callee),
                    cg.arg_width,
                    cg.ret_width,
                    kg.arg_width,
                    kg.ret_width
                ));
            }
            if cg.rdy_only {
                // rdy site chains with valid tied low; ready is the
                // callee ready at this chain point.
                w.assign(&net_name(&self.insts[callee.inst], kg, "valid"), "1'b0")?;
                if kg.arg_width > 0 {
                    w.assign(
                        &net_name(&self.insts[callee.inst], kg, "arg"),
                        &format!("{}'b0", kg.arg_width),
                    )?;
                }
                w.assign(
                    &net_name(&self.insts[caller.inst], cg, "ready"),
                    &net_name(&self.insts[callee.inst], kg, "ready"),
                )?;
            } else {
                w.assign(
                    &net_name(&self.insts[callee.inst], kg, "valid"),
                    &net_name(&self.insts[caller.inst], cg, "valid"),
                )?;
                w.assign(
                    &net_name(&self.insts[caller.inst], cg, "ready"),
                    &net_name(&self.insts[callee.inst], kg, "ready"),
                )?;
                if kg.arg_width > 0 {
                    w.assign(
                        &net_name(&self.insts[callee.inst], kg, "arg"),
                        &net_name(&self.insts[caller.inst], cg, "arg"),
                    )?;
                }
                if kg.ret_width > 0 {
                    w.assign(
                        &net_name(&self.insts[caller.inst], cg, "ret"),
                        &net_name(&self.insts[callee.inst], kg, "ret"),
                    )?;
                }
            }
        }
        Ok(())
    }

    fn tie_callee_site(
        &self,
        w: &mut Wiring,
        inst: usize,
        kg: &PortGroup,
    ) -> Result<(), EmitError> {
        w.assign(&net_name(&self.insts[inst], kg, "valid"), "1'b0")?;
        if kg.arg_width > 0 {
            w.assign(
                &net_name(&self.insts[inst], kg, "arg"),
                &format!("{}'b0", kg.arg_width),
            )?;
        }
        Ok(())
    }

    fn wire_unbound(
        &mut self,
        w: &mut Wiring,
        modules: &[Emitted],
        bound_callees: &HashSet<Endpoint>,
        bound_callers: &HashSet<Endpoint>,
    ) -> Result<(), EmitError> {
        for id in 0..self.insts.len() {
            if self.insts[id].external {
                continue;
            }
            if let Some(midx) = self.insts[id].module {
                for group in modules[midx].ports.clone() {
                    match group.kind {
                        PortKind::Callee => {
                            let ep = Endpoint {
                                inst: id,
                                name: group.name.clone(),
                                index: group.family_index,
                            };
                            if bound_callees.contains(&ep) {
                                continue;
                            }
                            let base = if id == 0 {
                                group.name.clone()
                            } else {
                                format!("{}_{}", self.insts[id].instance_name(), group.name)
                            };
                            let mut prefix = base;
                            if let Some(i) = group.family_index {
                                prefix = format!("{prefix}_{i}");
                            }
                            if let Some(s) = group.site_index {
                                prefix = format!("{prefix}_s{s}");
                            }
                            w.assign(
                                &net_name(&self.insts[id], &group, "valid"),
                                &format!("{prefix}_valid"),
                            )?;
                            w.assign(
                                &format!("{prefix}_ready"),
                                &net_name(&self.insts[id], &group, "ready"),
                            )?;
                            if group.arg_width > 0 {
                                w.assign(
                                    &net_name(&self.insts[id], &group, "arg"),
                                    &format!("{prefix}_arg"),
                                )?;
                            }
                            if group.ret_width > 0 {
                                w.assign(
                                    &format!("{prefix}_ret"),
                                    &net_name(&self.insts[id], &group, "ret"),
                                )?;
                            }
                            w.top_port(PortGroup {
                                prefix,
                                ..group.clone()
                            })?;
                        }
                        PortKind::Caller => {
                            let ep = Endpoint {
                                inst: id,
                                name: group.name.clone(),
                                index: group.caller_index,
                            };
                            if bound_callers.contains(&ep) {
                                continue;
                            }
                            let base = if id == 0 {
                                group.name.clone()
                            } else {
                                format!("{}_{}", self.insts[id].instance_name(), group.name)
                            };
                            let mut prefix = base;
                            if let Some(i) = group.caller_index {
                                prefix = format!("{prefix}_{i}");
                            }
                            if let Some(s) = group.site_index {
                                prefix = format!("{prefix}_s{s}");
                            }
                            if group.rdy_only {
                                w.assign(
                                    &net_name(&self.insts[id], &group, "ready"),
                                    &format!("{prefix}_ready"),
                                )?;
                            } else {
                                w.assign(
                                    &format!("{prefix}_valid"),
                                    &net_name(&self.insts[id], &group, "valid"),
                                )?;
                                w.assign(
                                    &net_name(&self.insts[id], &group, "ready"),
                                    &format!("{prefix}_ready"),
                                )?;
                                if group.arg_width > 0 {
                                    w.assign(
                                        &format!("{prefix}_arg"),
                                        &net_name(&self.insts[id], &group, "arg"),
                                    )?;
                                }
                                if group.ret_width > 0 {
                                    w.assign(
                                        &net_name(&self.insts[id], &group, "ret"),
                                        &format!("{prefix}_ret"),
                                    )?;
                                }
                            }
                            w.top_port(PortGroup {
                                prefix,
                                ..group.clone()
                            })?;
                        }
                    }
                }
            }
            // Forwarded caller fields with no bind: external
            // interface to nothing — ready tied low.
            let comp = self.insts[id].component.clone();
            let caller_fields: Vec<String> = self
                .def(&comp)?
                .fields
                .iter()
                .filter(|f| f.class == FieldClass::Caller)
                .map(|f| f.name.clone())
                .collect();
            for field in caller_fields {
                if caller_sites_in(self.world, &comp, &field) > 0 {
                    continue;
                }
                let (is_array, len) = self
                    .caller_field_shape(id, &field)?
                    .unwrap_or((false, Some(1)));
                let len = len.unwrap_or(1);
                for elem in 0..len {
                    let ep = Endpoint {
                        inst: id,
                        name: field.clone(),
                        index: if is_array { Some(elem) } else { None },
                    };
                    if bound_callers.contains(&ep) {
                        continue;
                    }
                    let (arg_w, ret_w, arg_t, ret_t, arg_slices, ret_slices) =
                        self.caller_field_types(id, &field)?;
                    let base = if id == 0 {
                        field.clone()
                    } else {
                        format!("{}_{}", self.insts[id].instance_name(), field)
                    };
                    let prefix = if is_array {
                        format!("{base}_{elem}")
                    } else {
                        base
                    };
                    self.notes.push(format!(
                        "forwarded caller {} is unbound; top port {prefix} ready tied low",
                        self.endpoint_name(&ep)
                    ));
                    w.assign(&format!("{prefix}_ready"), "1'b0")?;
                    if ret_w > 0 {
                        w.assign(&format!("{prefix}_ret"), &format!("{ret_w}'b0"))?;
                    }
                    w.top_port(PortGroup {
                        prefix,
                        kind: PortKind::Callee,
                        name: field.clone(),
                        family_index: None,
                        caller_index: ep.index,
                        site_index: None,
                        arg_width: arg_w,
                        ret_width: ret_w,
                        arg_type: arg_t,
                        ret_type: ret_t,
                        rdy_only: false,
                        arg_slices,
                        ret_slices,
                    })?;
                }
            }
        }
        Ok(())
    }

    /// Arg/ret widths, type names, and packed leaf slices
    /// (populated under `expose_versions`) of a caller field.
    fn caller_field_types(
        &self,
        inst: usize,
        field: &str,
    ) -> Result<(u32, u32, String, String, Vec<PortSlice>, Vec<PortSlice>), EmitError> {
        let comp = &self.insts[inst].component;
        let def = self.def(comp)?;
        let fd = def.fields.iter().find(|f| f.name == field).ok_or_else(|| {
            EmitError(format!(
                "hierarchy: {} has no caller field {field}",
                self.insts[inst].display_path()
            ))
        })?;
        let elem = match &fd.ty {
            Type::Array(a) => (*a.elem).clone(),
            _ => {
                let (head, args, _) = type_head(&fd.ty).unwrap_or_default();
                if head == "Vec" && args.len() == 1 {
                    args[0].clone()
                } else {
                    fd.ty.clone()
                }
            }
        };
        let (head, args, _) = type_head(&elem).unwrap_or_default();
        let cfg = &self.insts[inst].cfg;
        let resolver = Resolver {
            world: self.world,
            cfg,
        };
        let subst = resolver.component_subst(def).map_err(|e| {
            EmitError(format!(
                "hierarchy: instance {} ({comp}): {}",
                self.insts[inst].display_path(),
                e.0
            ))
        })?;
        // Contract-typed caller (§3 API/impl) resolves arg/ret from
        // the interface declaration; chosen impl emits (Q1).
        let (arg, ret) = if head == "ContractCaller" && args.len() == 1 {
            resolver.contract_arg_ret(&args[0], &subst)?
        } else if head == "Caller" && args.len() == 2 {
            (
                resolver.resolve_type(&args[0], &subst)?,
                resolver.resolve_type(&args[1], &subst)?,
            )
        } else {
            return err(format!(
                "hierarchy: caller field {}.{field} is not Caller<A, R> or ContractCaller<Marker>",
                self.insts[inst].display_path()
            ));
        };
        let expose = self.cfg.expose_versions;
        Ok((
            arg.width(),
            ret.width(),
            arg.describe(),
            ret.describe(),
            port_slices(&arg, expose),
            port_slices(&ret, expose),
        ))
    }

    fn assemble_wrapper(
        &self,
        top_module: &str,
        modules: &[Emitted],
        w: &Wiring,
        design_signals: &[(usize, VersionSignal)],
    ) -> String {
        let dialect = self.cfg.top.dialect;
        let vpp = dialect == Dialect::Vpp;
        let mut out = String::new();
        out.push_str(&format!(
            "// Flattened hierarchy wrapper for {} ({} instance(s), {} top port group(s)).\n",
            self.insts[0].component,
            self.insts.iter().filter(|i| i.module.is_some()).count(),
            w.top_ports.len()
        ));
        if vpp {
            out.push_str(
                "// VPP dialect (.vpp): DO NOT EDIT -- re-emit from the Ratchet\n// source to reconfigure. Instances are PPINST with explicit\n// sig_map; wires are PPWIRE signal lists.\n\n",
            );
        } else {
            out.push_str("`timescale 1ns/1ps\n`default_nettype none\n\n");
        }
        let mut extras: Vec<ExtraPort> = Vec::new();
        for (_, sig) in design_signals {
            for slot in [&sig.q, &sig.v, &sig.c, &sig.d] {
                if let Some(ps) = slot {
                    if let Some(obs) = &ps.obs {
                        extras.push((obs.clone(), ps.width, None));
                    }
                }
            }
        }
        out.push_str(&render_module_header(
            top_module,
            &w.top_ports,
            &extras,
            dialect,
        ));
        out.push('\n');
        // Tie-off / feedthrough nets may be legitimately unused.
        // Ready/valid paths between component always_comb blocks
        // form block-level combinational cycles that are logically
        // acyclic (ready at a schedule point does not depend on
        // the valid it gates; the CL schedule is a DAG), so
        // Verilator's UNOPTFLAT is suppressed for the wrapper and
        // it settles by iteration.
        out.push_str("    /* verilator lint_off UNUSEDSIGNAL */\n");
        out.push_str("    /* verilator lint_off UNOPTFLAT */\n");
        if vpp {
            // One PPWIRE signal list per instance port group;
            // probe outputs (unconnected in the SV wrapper) get
            // a dedicated wire -- PPINST sig_map cannot stub an
            // output (verified against VPP: ""/0 still connect
            // the same-named net).
            for id in 0..self.insts.len() {
                if let Some(midx) = self.insts[id].module {
                    let m = &modules[midx];
                    let inst = self.insts[id].instance_name();
                    for group in &m.ports {
                        let sl_name = format!("{top_module}__w_{inst}_{}_if", group.prefix);
                        let items: Vec<(String, u32, bool)> = group_items(group)
                            .into_iter()
                            .map(|(suffix, width, is_input)| {
                                (suffix.to_string(), width, is_input)
                            })
                            .collect();
                        out.push_str(&vpp_defsl(&sl_name, &items));
                        out.push_str(&format!(
                            "`PPWIRE({sl_name}._clone(pfx=\"w_{inst}_{}_\"))\n",
                            group.prefix
                        ));
                    }
                    for pp in &m.probe_ports {
                        if pp.policy == crate::ProbePolicy::Ports {
                            let wire = format!("w_{inst}_{}", pp.name);
                            let sl_name = format!("{top_module}__{wire}_xif");
                            out.push_str(&vpp_defsl(
                                &sl_name,
                                &[(wire.clone(), pp.width, false)],
                            ));
                            out.push_str(&format!(
                                "`PPWIRE({sl_name}._clone(pfx=\"\"))\n"
                            ));
                        }
                    }
                }
            }
            out.push('\n');
        } else {
            for (name, width) in &w.wires {
                out.push_str(&format!("    {} {};\n", logic_decl(*width), name));
            }
            out.push('\n');
        }
        for id in 0..self.insts.len() {
            if let Some(midx) = self.insts[id].module {
                let m = &modules[midx];
                out.push_str(&format!(
                    "    // {} : {} ({})\n",
                    self.insts[id].display_path(),
                    self.insts[id].component,
                    m.module_name
                ));
                if vpp {
                    // Explicit sig_map for every port: unmapped
                    // ports would connect same-named nets.
                    let inst = self.insts[id].instance_name();
                    let mut sig_map: Vec<(String, String)> = vec![
                        ("clk".to_string(), "clk".to_string()),
                        ("rst".to_string(), "rst".to_string()),
                    ];
                    for group in &m.ports {
                        for (suffix, _) in group_suffixes(group) {
                            sig_map.push((
                                format!("{}_{suffix}", group.prefix),
                                net_name(&self.insts[id], group, suffix),
                            ));
                        }
                    }
                    for (sid, sig) in design_signals {
                        if *sid != id {
                            continue;
                        }
                        for slot in [&sig.q, &sig.v, &sig.c, &sig.d] {
                            if let Some(ps) = slot {
                                if let Some(obs) = &ps.obs {
                                    sig_map.push((ps.expr.clone(), obs.clone()));
                                }
                            }
                        }
                    }
                    for pp in &m.probe_ports {
                        if pp.policy == crate::ProbePolicy::Ports {
                            sig_map.push((
                                pp.name.clone(),
                                format!("w_{inst}_{}", pp.name),
                            ));
                        }
                    }
                    out.push_str(&format!(
                        "`PPINST({}, inst_name=\"{inst}\", sig_map=[\n",
                        m.module_name
                    ));
                    for (port, net) in &sig_map {
                        out.push_str(&format!("    (\"{port}\", \"{net}\"),\n"));
                    }
                    out.push_str("])\n\n");
                } else {
                    out.push_str(&format!(
                        "    {} {} (\n        .clk(clk),\n        .rst(rst)",
                        m.module_name,
                        self.insts[id].instance_name()
                    ));
                    for group in &m.ports {
                        for (suffix, _) in group_suffixes(group) {
                            out.push_str(&format!(
                                ",\n        .{}_{}({})",
                                group.prefix,
                                suffix,
                                net_name(&self.insts[id], group, suffix)
                            ));
                        }
                    }
                    for (sid, sig) in design_signals {
                        if *sid != id {
                            continue;
                        }
                        for slot in [&sig.q, &sig.v, &sig.c, &sig.d] {
                            if let Some(ps) = slot {
                                if let Some(obs) = &ps.obs {
                                    out.push_str(&format!(
                                        ",\n        .{}({obs})",
                                        ps.expr
                                    ));
                                }
                            }
                        }
                    }
                    out.push_str("\n    );\n\n");
                }
            }
        }
        for assign in &w.assigns {
            out.push_str(&format!("    {assign}\n"));
        }
        out.push_str("    /* verilator lint_on UNOPTFLAT */\n");
        out.push_str("    /* verilator lint_on UNUSEDSIGNAL */\n");
        if vpp {
            out.push_str("\nendmodule\n");
        } else {
            out.push_str("\nendmodule\n`default_nettype wire\n");
        }
        out
    }
}

fn logic_decl(width: u32) -> String {
    if width <= 1 {
        "logic".to_string()
    } else {
        format!("logic [{}:0]", width - 1)
    }
}

fn specialization_key(cfg: &EmitConfig, desired_name: &str) -> String {
    format!(
        "{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:?}",
        cfg.component,
        desired_name,
        cfg.type_params,
        cfg.const_params,
        cfg.field_lengths,
        cfg.config_values,
        cfg.method_sites,
        cfg.order_before,
        cfg.mutations,
        cfg.expose_versions,
        cfg.probe_policy
    ) + &format!("|{:?}|{}", cfg.dialect, cfg.latency_sim_model)
}
