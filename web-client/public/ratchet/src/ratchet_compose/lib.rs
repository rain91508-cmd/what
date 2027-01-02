//! SoC composition layer (docs/COMPOSE.md): elaboration-time
//! parameter negotiation over interface contracts, Syntheke-shaped,
//! lowering to ordinary Ratchet construct/bind elaboration unchanged.
//!
//! Rulings (2026-12-25): SoC assembly first; every negotiated node
//! carries a `#[cl_interface]` contract (Protocol::CONTRACT, required
//! and checked); const-generic specialization sets are declared
//! per generator; derive direction is runtime-checked by the builder
//! with locations; frozen wrappers are in scope; pending checks are
//! boundary-only.
//!
//! Negotiation: structure check, parameter dependency graph
//! (topological order, cycle = named error, no fixpoint), propagate,
//! per-bind settle, per-generator parameter assembly, elaborate.
//! Negotiated values are elaboration constants: no runtime cost, no
//! schedule change, topology-is-config preserved.

pub mod protocols;

use ratchet::design::ComposeEdgeSnapshot;
use ratchet::Sim;
use std::any::Any;
use std::collections::HashMap;
use std::fmt::Debug;
use std::panic::Location;
use std::rc::Rc;

pub type ComposeResult<T> = Result<T, String>;
type Erased = Rc<dyn Any>;

fn loc(l: &'static Location<'static>) -> String {
    format!("{}:{}", l.file(), l.line())
}

/// One negotiated boundary kind. `CONTRACT` names the
/// `#[cl_interface]` contract the node carries (required, Q2): the
/// contract is the single boundary definition (method set + summary
/// bounds, checked by existing elaboration); the protocol adds
/// parameter negotiation over the same boundary. Bare caller/callee
/// groups cannot be negotiated nodes.
pub trait Protocol: 'static {
    const CONTRACT: &'static str;
    type Down: Clone + Debug + PartialEq + 'static;
    type Up: Clone + Debug + PartialEq + 'static;
    type Edge: Clone + Debug + PartialEq + 'static;
    fn negotiate(down: &Self::Down, up: &Self::Up, check: &mut Check)
        -> ComposeResult<Self::Edge>;
    /// Frozen-boundary completion: may a boundary edge settled
    /// with pending checks inside a frozen wrapper re-settle to
    /// `resettled` at placement? Consulted only when the frozen
    /// boundary actually recorded pending checks; default is exact
    /// equality (a changed frozen edge is a named error). A
    /// protocol overriding this asserts its interior parameters do
    /// not consume the fields completion fills in (e.g. address-map
    /// base assignment: decode lives in the interconnect, the
    /// frozen device consumes only its extent).
    fn frozen_edge_accepts(frozen: &Self::Edge, resettled: &Self::Edge) -> bool {
        frozen == resettled
    }
}

/// Settle-time check sink (Syntheke `check`): false rejects, pending
/// defers — legal only at boundaries (Q6).
#[derive(Default)]
pub struct Check {
    failures: Vec<String>,
    pending: Vec<String>,
}

impl Check {
    pub fn check(&mut self, ok: bool, msg: impl Into<String>) {
        if !ok {
            self.failures.push(msg.into());
        }
    }
    pub fn pending(&mut self, msg: impl Into<String>) {
        self.pending.push(msg.into());
    }
    /// Recorded settle-check failures (the bind rejects at
    /// settle time when this is non-empty). Exposed for the
    /// composition formal gate differential, which classifies
    /// a direct negotiate call exactly as settle does.
    pub fn failures(&self) -> &[String] {
        &self.failures
    }
    /// Recorded pending checks (legal only at boundaries).
    pub fn pending_checks(&self) -> &[String] {
        &self.pending
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Supplies Down, receives Up (producer side).
    Outward,
    /// Receives Down, supplies Up (consumer side).
    Inward,
}


/// Read access to a generator's opposite-direction parameters inside
/// a derive closure. Reading a same-direction parameter is a named
/// runtime error (Q4: builder-checked direction).
pub struct ParamView<'a> {
    gen: &'a str,
    reading: Direction,
    downs: &'a HashMap<String, Erased>,
    ups: &'a HashMap<String, Erased>,
}

impl ParamView<'_> {
    pub fn down<P: Protocol>(&self, node: &str) -> ComposeResult<&P::Down> {
        if self.reading == Direction::Outward {
            return Err(format!(
                "compose: derive in generator '{}' reads Down of node '{node}' while computing Down — derive reads opposite-direction parameters only",
                self.gen
            ));
        }
        self.downs
            .get(node)
            .and_then(|v| v.downcast_ref::<P::Down>())
            .ok_or_else(|| format!("compose: generator '{}' has no Down parameter at node '{node}' (not yet computed or wrong protocol)", self.gen))
    }
    pub fn up<P: Protocol>(&self, node: &str) -> ComposeResult<&P::Up> {
        if self.reading == Direction::Inward {
            return Err(format!(
                "compose: derive in generator '{}' reads Up of node '{node}' while computing Up — derive reads opposite-direction parameters only",
                self.gen
            ));
        }
        self.ups
            .get(node)
            .and_then(|v| v.downcast_ref::<P::Up>())
            .ok_or_else(|| format!("compose: generator '{}' has no Up parameter at node '{node}' (not yet computed or wrong protocol)", self.gen))
    }
}

/// Settled edges of one generator, by node name.
pub struct EdgeView<'a> {
    gen: &'a str,
    edges: &'a HashMap<String, Erased>,
}

impl EdgeView<'_> {
    pub fn edge<P: Protocol>(&self, node: &str) -> ComposeResult<&P::Edge> {
        self.edges
            .get(node)
            .and_then(|v| v.downcast_ref::<P::Edge>())
            .ok_or_else(|| format!("compose: generator '{}' node '{node}' has no settled edge (pending boundary or wrong protocol)", self.gen))
    }
    pub fn has_edge(&self, node: &str) -> bool {
        self.edges.contains_key(node)
    }
}

type NegotiateFn = Rc<dyn Fn(&dyn Any, &dyn Any, &mut Check) -> ComposeResult<Erased>>;
type EdgeEqFn = Rc<dyn Fn(&dyn Any, &dyn Any) -> bool>;
type EdgeAcceptsFn = Rc<dyn Fn(&dyn Any, &dyn Any) -> bool>;
type EdgeDebugFn = Rc<dyn Fn(&dyn Any) -> String>;
type DeriveFn = Box<dyn Fn(&ParamView) -> ComposeResult<Erased>>;

enum Source {
    Fixed(Erased),
    Derive(DeriveFn),
    AcrossBind,
    Boundary(Option<Erased>),
}

pub struct NodeDef {
    name: String,
    direction: Direction,
    contract: &'static str,
    protocol: &'static str,
    down_source: Source,
    up_source: Source,
    negotiate: NegotiateFn,
    edge_eq: EdgeEqFn,
    edge_accepts: EdgeAcceptsFn,
    edge_debug: EdgeDebugFn,
    location: String,
}

fn node_base<P: Protocol>(name: &str, direction: Direction, location: String) -> NodeDef {
    assert!(
        !P::CONTRACT.is_empty(),
        "compose: protocol {} declares no interface contract — negotiated nodes require a #[cl_interface] contract (Q2)",
        std::any::type_name::<P>()
    );
    NodeDef {
        name: name.to_string(),
        direction,
        contract: P::CONTRACT,
        protocol: std::any::type_name::<P>(),
        down_source: Source::AcrossBind,
        up_source: Source::AcrossBind,
        negotiate: Rc::new(|d, u, check| {
            let d = d.downcast_ref::<P::Down>().expect("down type");
            let u = u.downcast_ref::<P::Up>().expect("up type");
            Ok(Rc::new(P::negotiate(d, u, check)?) as Erased)
        }),
        edge_eq: Rc::new(|a, b| match (a.downcast_ref::<P::Edge>(), b.downcast_ref::<P::Edge>()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }),
        edge_accepts: Rc::new(|a, b| match (a.downcast_ref::<P::Edge>(), b.downcast_ref::<P::Edge>()) {
            (Some(a), Some(b)) => P::frozen_edge_accepts(a, b),
            _ => false,
        }),
        edge_debug: Rc::new(|e| match e.downcast_ref::<P::Edge>() {
            Some(e) => format!("{e:?}"),
            None => "<wrong protocol>".to_string(),
        }),
        location,
    }
}

impl NodeDef {
    /// Outward node with fixed Down; Up arrives across the bind.
    #[track_caller]
    pub fn outward_fixed<P: Protocol>(name: &str, down: P::Down) -> NodeDef {
        let mut n = node_base::<P>(name, Direction::Outward, loc(Location::caller()));
        n.down_source = Source::Fixed(Rc::new(down));
        n
    }
    /// Inward node with fixed Up; Down arrives across the bind.
    #[track_caller]
    pub fn inward_fixed<P: Protocol>(name: &str, up: P::Up) -> NodeDef {
        let mut n = node_base::<P>(name, Direction::Inward, loc(Location::caller()));
        n.up_source = Source::Fixed(Rc::new(up));
        n
    }
    /// Outward node whose Down derives from this generator's inward
    /// Up parameters.
    #[track_caller]
    pub fn outward_derive<P: Protocol>(
        name: &str,
        f: impl Fn(&ParamView) -> ComposeResult<P::Down> + 'static,
    ) -> NodeDef {
        let mut n = node_base::<P>(name, Direction::Outward, loc(Location::caller()));
        n.down_source = Source::Derive(Box::new(move |v| Ok(Rc::new(f(v)?) as Erased)));
        n
    }
    /// Inward node whose Up derives from this generator's outward
    /// Down parameters.
    #[track_caller]
    pub fn inward_derive<P: Protocol>(
        name: &str,
        f: impl Fn(&ParamView) -> ComposeResult<P::Up> + 'static,
    ) -> NodeDef {
        let mut n = node_base::<P>(name, Direction::Inward, loc(Location::caller()));
        n.up_source = Source::Derive(Box::new(move |v| Ok(Rc::new(f(v)?) as Erased)));
        n
    }
    /// Boundary node forwarded out of the wrapper; external peer
    /// parameter absent = pending until placement.
    #[track_caller]
    pub fn boundary_outward<P: Protocol>(name: &str, down: P::Down, external_up: Option<P::Up>) -> NodeDef {
        let mut n = node_base::<P>(name, Direction::Outward, loc(Location::caller()));
        n.down_source = Source::Fixed(Rc::new(down));
        n.up_source = Source::Boundary(external_up.map(|u| Rc::new(u) as Erased));
        n
    }
    #[track_caller]
    pub fn boundary_inward<P: Protocol>(name: &str, up: P::Up, external_down: Option<P::Down>) -> NodeDef {
        let mut n = node_base::<P>(name, Direction::Inward, loc(Location::caller()));
        n.up_source = Source::Fixed(Rc::new(up));
        n.down_source = Source::Boundary(external_down.map(|d| Rc::new(d) as Erased));
        n
    }
    fn is_boundary(&self) -> bool {
        matches!(self.down_source, Source::Boundary(_)) || matches!(self.up_source, Source::Boundary(_))
    }
}

struct SpecSet {
    param: String,
    values: Vec<usize>,
    extract: Box<dyn Fn(&dyn Any) -> Option<usize>>,
}

type ParamsFn = Box<dyn Fn(&EdgeView) -> ComposeResult<Erased>>;
type ElaborateFn = Box<dyn Fn(&dyn Any, &mut Sim) -> ComposeResult<Box<dyn Any>>>;

/// One generator instance: nodes, parameter assembly, per-generator
/// declared specialization sets (Q3), elaborate closure.
pub struct GeneratorDef {
    name: String,
    nodes: Vec<NodeDef>,
    spec_sets: Vec<SpecSet>,
    params_fn: Option<ParamsFn>,
    elaborate_fn: Option<ElaborateFn>,
    frozen: Option<Box<FrozenInner>>,
}

struct FrozenInner {
    design: NegotiatedDesign,
    boundary_edges: HashMap<String, Erased>,
    boundary_edge_debug: HashMap<String, String>,
    /// Boundaries that settled with pending checks: only these may
    /// complete via `Protocol::frozen_edge_accepts` at placement.
    pending_boundaries: std::collections::HashSet<String>,
}

impl GeneratorDef {
    pub fn new(name: &str) -> GeneratorDef {
        GeneratorDef {
            name: name.to_string(),
            nodes: Vec::new(),
            spec_sets: Vec::new(),
            params_fn: None,
            elaborate_fn: None,
            frozen: None,
        }
    }
    pub fn node(mut self, node: NodeDef) -> GeneratorDef {
        self.nodes.push(node);
        self
    }
    pub fn params<P: 'static>(
        mut self,
        f: impl Fn(&EdgeView) -> ComposeResult<P> + 'static,
    ) -> GeneratorDef {
        self.params_fn = Some(Box::new(move |v| Ok(Rc::new(f(v)?) as Erased)));
        self
    }
    /// Declare a const-generic specialization set for this generator
    /// (Q3): negotiated value must lie in `values`, else named error
    /// naming generator, parameter, value, set — never silent
    /// widening. Elaborate dispatches via `ratchet::specialize!`.
    pub fn specialization<P: 'static>(
        mut self,
        param: &str,
        values: &[usize],
        extract: impl Fn(&P) -> usize + 'static,
    ) -> GeneratorDef {
        assert!(values.len() <= 32, "compose: specialization set for '{param}' exceeds 32 values");
        assert!(!values.is_empty(), "compose: specialization set for '{param}' is empty");
        self.spec_sets.push(SpecSet {
            param: param.to_string(),
            values: values.to_vec(),
            extract: Box::new(move |p| p.downcast_ref::<P>().map(|p| extract(p))),
        });
        self
    }
    /// Construct components in `sim` from assembled parameters;
    /// return handles for bind closures.
    pub fn elaborate<P: 'static, H: 'static>(
        mut self,
        f: impl Fn(&P, &mut Sim) -> ComposeResult<H> + 'static,
    ) -> GeneratorDef {
        self.elaborate_fn = Some(Box::new(move |p, sim| {
            let p = p.downcast_ref::<P>().ok_or("compose: elaborate parameter type mismatch")?;
            Ok(Box::new(f(p, sim)?) as Box<dyn Any>)
        }));
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeRef {
    wrapper: usize,
    gen: usize,
    node: usize,
}

type BindFn = Box<dyn Fn(&dyn Any, &dyn Any, &mut Sim) -> ComposeResult<()>>;

struct Bind {
    source: NodeRef,
    target: NodeRef,
    bind_fn: Option<BindFn>,
    location: String,
}

/// A wrapper under construction: generator instances + binds.
pub struct Wrapper {
    id: usize,
    name: String,
    generators: Vec<GeneratorDef>,
    binds: Vec<Bind>,
    invalid_binds: Vec<String>,
}

impl Wrapper {
    pub fn new(name: &str) -> Wrapper {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        Wrapper { id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), name: name.to_string(), generators: Vec::new(), binds: Vec::new(), invalid_binds: Vec::new() }
    }
    pub fn add(&mut self, def: GeneratorDef) -> usize {
        self.generators.push(def);
        self.generators.len() - 1
    }
    pub fn node(&self, gen: usize, name: &str) -> NodeRef {
        let g = &self.generators[gen];
        let node = g
            .nodes
            .iter()
            .position(|n| n.name == name)
            .unwrap_or_else(|| panic!("compose: generator '{}' has no node '{name}'", g.name));
        NodeRef { wrapper: self.id, gen, node }
    }
    #[track_caller]
    pub fn bind(&mut self, source: NodeRef, target: NodeRef) {
        self.check_foreign(source, target);
        self.binds.push(Bind { source, target, bind_fn: None, location: loc(Location::caller()) });
    }
    /// Bind with elaboration wiring closure (today's
    /// `bind`/`bind_contract` over both generators' handles).
    #[track_caller]
    pub fn bind_with<HS: 'static, HT: 'static>(
        &mut self,
        source: NodeRef,
        target: NodeRef,
        f: impl Fn(&HS, &HT, &mut Sim) -> ComposeResult<()> + 'static,
    ) {
        self.check_foreign(source, target);
        self.binds.push(Bind {
            source,
            target,
            bind_fn: Some(Box::new(move |s, t, sim| {
                let s = s.downcast_ref::<HS>().ok_or("compose: bind source handle type mismatch")?;
                let t = t.downcast_ref::<HT>().ok_or("compose: bind target handle type mismatch")?;
                f(s, t, sim)
            })),
            location: loc(Location::caller()),
        });
    }
    /// Place a frozen wrapper as one generator instance: boundary
    /// nodes keep direction, interior sealed. Parent binds re-settle
    /// boundary edges; changed frozen edge = named error.
    pub fn place_frozen(&mut self, name: &str, frozen: FrozenWrapper) -> usize {
        let mut def = GeneratorDef::new(name);
        for b in &frozen.boundaries {
            let mut n = NodeDef {
                name: b.name.clone(),
                direction: b.direction,
                contract: b.contract,
                protocol: b.protocol,
                down_source: Source::AcrossBind,
                up_source: Source::AcrossBind,
                negotiate: b.negotiate.clone(),
                edge_eq: b.edge_eq.clone(),
                edge_accepts: b.edge_accepts.clone(),
                edge_debug: b.edge_debug.clone(),
                location: b.location.clone(),
            };
            match b.direction {
                Direction::Outward => n.down_source = Source::Fixed(b.own_param.clone()),
                Direction::Inward => n.up_source = Source::Fixed(b.own_param.clone()),
            }
            def.nodes.push(n);
        }
        def.frozen = Some(Box::new(frozen.inner));
        self.add(def)
    }

    fn check_foreign(&mut self, source: NodeRef, target: NodeRef) {
        for r in [source, target] {
            if r.wrapper != self.id {
                self.invalid_binds.push(format!(
                    "compose: foreign node handle (generator {}, node {}) bound in wrapper '{}' - handles belong to their own wrapper",
                    r.gen, r.node, self.name
                ));
            }
        }
    }
    fn node_def(&self, r: NodeRef) -> &NodeDef {
        &self.generators[r.gen].nodes[r.node]
    }
    fn node_id(&self, r: NodeRef) -> String {
        format!("{}.{}", self.generators[r.gen].name, self.node_def(r).name)
    }

    /// Structure check, propagate, settle, assemble parameters.
    pub fn negotiate(self) -> ComposeResult<NegotiatedDesign> {
        if let Some(e) = self.invalid_binds.first() { return Err(e.clone()); }
        // ---- structure ----
        let mut seen = std::collections::HashSet::new();
        for g in &self.generators {
            if !seen.insert(g.name.clone()) {
                return Err(format!("compose: duplicate generator name '{}' in wrapper '{}'", g.name, self.name));
            }
            let mut nodes = std::collections::HashSet::new();
            for n in &g.nodes {
                if !nodes.insert(n.name.clone()) {
                    return Err(format!("compose: duplicate node name '{}.{}'", g.name, n.name));
                }
            }
        }
        let mut bound: HashMap<NodeRef, usize> = HashMap::new();
        for (i, b) in self.binds.iter().enumerate() {
            let (s, t) = (self.node_def(b.source), self.node_def(b.target));
            if s.direction != Direction::Outward || t.direction != Direction::Inward {
                return Err(format!(
                    "compose: bind {} -> {} must join outward to inward (at {})",
                    self.node_id(b.source), self.node_id(b.target), b.location
                ));
            }
            if s.protocol != t.protocol || s.contract != t.contract {
                return Err(format!(
                    "compose: bind {} (protocol {}, contract {}) -> {} (protocol {}, contract {}) joins different protocols (at {})",
                    self.node_id(b.source), s.protocol, s.contract,
                    self.node_id(b.target), t.protocol, t.contract, b.location
                ));
            }
            for r in [b.source, b.target] {
                if self.node_def(r).is_boundary() {
                    return Err(format!("compose: boundary node {} cannot be bound inside its wrapper", self.node_id(r)));
                }
                if bound.insert(r, i).is_some() {
                    return Err(format!("compose: node {} is in more than one bind", self.node_id(r)));
                }
            }
        }
        for (gi, g) in self.generators.iter().enumerate() {
            for (ni, n) in g.nodes.iter().enumerate() {
                if !n.is_boundary() && !bound.contains_key(&NodeRef { wrapper: self.id, gen: gi, node: ni }) {
                    return Err(format!(
                        "compose: node {}.{} is not bound and not a boundary (at {})",
                        g.name, n.name, n.location
                    ));
                }
            }
        }

        // ---- parameter slots + dependency graph ----
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        struct Slot(usize, usize, bool);
        let peer = |r: NodeRef| -> Option<NodeRef> {
            bound.get(&r).map(|&i| {
                let b = &self.binds[i];
                if b.source == r { b.target } else { b.source }
            })
        };
        let mut deps: HashMap<Slot, Vec<Slot>> = HashMap::new();
        for (gi, g) in self.generators.iter().enumerate() {
            for (ni, n) in g.nodes.iter().enumerate() {
                for is_down in [true, false] {
                    let src = if is_down { &n.down_source } else { &n.up_source };
                    let d = match src {
                        Source::Fixed(_) | Source::Boundary(_) => Vec::new(),
                        Source::AcrossBind => peer(NodeRef { wrapper: self.id, gen: gi, node: ni })
                            .map(|p| vec![Slot(p.gen, p.node, is_down)])
                            .unwrap_or_default(),
                        // Derive conservatively reads all
                        // opposite-direction slots of the generator;
                        // direction checked in ParamView.
                        Source::Derive(_) => g
                            .nodes
                            .iter()
                            .enumerate()
                            .filter(|(_, m)| m.direction != n.direction)
                            .map(|(mi, _)| Slot(gi, mi, !is_down))
                            .collect(),
                    };
                    deps.insert(Slot(gi, ni, is_down), d);
                }
            }
        }
        let slot_name = |s: Slot| {
            format!(
                "{}.{} {}",
                self.generators[s.0].name,
                self.generators[s.0].nodes[s.1].name,
                if s.2 { "Down" } else { "Up" }
            )
        };
        let mut order: Vec<Slot> = Vec::new();
        let mut state: HashMap<Slot, u8> = HashMap::new();
        fn visit(
            s: Slot,
            deps: &HashMap<Slot, Vec<Slot>>,
            state: &mut HashMap<Slot, u8>,
            order: &mut Vec<Slot>,
            stack: &mut Vec<Slot>,
            names: &dyn Fn(Slot) -> String,
        ) -> ComposeResult<()> {
            match state.get(&s) {
                Some(2) => return Ok(()),
                Some(1) => {
                    let cycle: Vec<String> =
                        stack.iter().skip_while(|&&x| x != s).map(|&x| names(x)).collect();
                    return Err(format!(
                        "compose: parameter dependency cycle: {} — negotiation is acyclic, no fixpoint",
                        cycle.join(" -> ")
                    ));
                }
                _ => {}
            }
            state.insert(s, 1);
            stack.push(s);
            for &d in &deps[&s] {
                visit(d, deps, state, order, stack, names)?;
            }
            stack.pop();
            state.insert(s, 2);
            order.push(s);
            Ok(())
        }
        let mut stack = Vec::new();
        for s in deps.keys().copied().collect::<Vec<_>>() {
            visit(s, &deps, &mut state, &mut order, &mut stack, &slot_name)?;
        }

        // ---- propagate ----
        let mut values: HashMap<Slot, Option<Erased>> = HashMap::new();
        for &slot in &order {
            let Slot(gi, ni, is_down) = slot;
            let g = &self.generators[gi];
            let n = &g.nodes[ni];
            let src = if is_down { &n.down_source } else { &n.up_source };
            let value: Option<Erased> = match src {
                Source::Fixed(v) => Some(v.clone()),
                Source::Boundary(v) => v.clone(),
                Source::AcrossBind => peer(NodeRef { wrapper: self.id, gen: gi, node: ni })
                    .and_then(|p| values.get(&Slot(p.gen, p.node, is_down)).cloned().flatten()),
                Source::Derive(f) => {
                    let mut downs: HashMap<String, Erased> = HashMap::new();
                    let mut ups: HashMap<String, Erased> = HashMap::new();
                    for (mi, m) in g.nodes.iter().enumerate() {
                        if let Some(Some(v)) = values.get(&Slot(gi, mi, true)) {
                            downs.insert(m.name.clone(), v.clone());
                        }
                        if let Some(Some(v)) = values.get(&Slot(gi, mi, false)) {
                            ups.insert(m.name.clone(), v.clone());
                        }
                    }
                    let view = ParamView {
                        gen: &g.name,
                        reading: if is_down { Direction::Outward } else { Direction::Inward },
                        downs: &downs,
                        ups: &ups,
                    };
                    Some(f(&view).map_err(|e| {
                        format!(
                            "compose: derive {}.{} {} failed: {e}",
                            g.name,
                            n.name,
                            if is_down { "Down" } else { "Up" }
                        )
                    })?)
                }
            };
            values.insert(slot, value);
        }
        let slot_val = |gi: usize, ni: usize, is_down: bool| {
            values.get(&Slot(gi, ni, is_down)).cloned().flatten()
        };

        // ---- settle binds ----
        let mut edges: Vec<SettledEdge> = Vec::new();
        let mut gen_edges: Vec<HashMap<String, Erased>> =
            self.generators.iter().map(|_| HashMap::new()).collect();
        let mut pending: Vec<String> = Vec::new();
        for b in &self.binds {
            let s = self.node_def(b.source);
            let down = slot_val(b.source.gen, b.source.node, true);
            let up = slot_val(b.target.gen, b.target.node, false);
            let (down, up) = match (down, up) {
                (Some(d), Some(u)) => (d, u),
                _ => {
                    return Err(format!(
                        "compose: bind {} -> {} cannot settle: parameter missing (pending boundary inside?)",
                        self.node_id(b.source),
                        self.node_id(b.target)
                    ))
                }
            };
            let mut check = Check::default();
            let edge = (s.negotiate)(down.as_ref(), up.as_ref(), &mut check).map_err(|e| {
                format!(
                    "compose: bind {} -> {} rejected: {e} (at {})",
                    self.node_id(b.source),
                    self.node_id(b.target),
                    b.location
                )
            })?;
            if !check.failures.is_empty() {
                return Err(format!(
                    "compose: bind {} -> {} rejected: {} (at {})",
                    self.node_id(b.source),
                    self.node_id(b.target),
                    check.failures.join("; "),
                    b.location
                ));
            }
            if !check.pending.is_empty() {
                return Err(format!(
                    "compose: bind {} -> {} has pending checks ({}) on a non-boundary bind — pending is boundary-only",
                    self.node_id(b.source),
                    self.node_id(b.target),
                    check.pending.join("; ")
                ));
            }
            for r in [b.source, b.target] {
                if let Some(frozen) = &self.generators[r.gen].frozen {
                    let node_name = &self.node_def(r).name;
                    if let Some(frozen_edge) = frozen.boundary_edges.get(node_name) {
                        let node = self.node_def(r);
                        let unchanged = (node.edge_eq)(frozen_edge.as_ref(), edge.as_ref());
                        let completes = !unchanged
                            && frozen.pending_boundaries.contains(node_name)
                            && (node.edge_accepts)(frozen_edge.as_ref(), edge.as_ref());
                        if !unchanged && !completes {
                            return Err(format!(
                                "compose: bind {} -> {} changes the frozen edge of {}.{}: frozen {}, re-settled {}",
                                self.node_id(b.source),
                                self.node_id(b.target),
                                self.generators[r.gen].name,
                                node_name,
                                frozen.boundary_edge_debug.get(node_name).cloned().unwrap_or_default(),
                                (self.node_def(r).edge_debug)(edge.as_ref())
                            ));
                        }
                    }
                }
            }
            edges.push(SettledEdge {
                wrapper: self.name.clone(),
                bind: format!("{} -> {}", self.node_id(b.source), self.node_id(b.target)),
                protocol: s.protocol.to_string(),
                contract: s.contract.to_string(),
                edge: (s.edge_debug)(edge.as_ref()),
            });
            gen_edges[b.source.gen].insert(s.name.clone(), edge.clone());
            gen_edges[b.target.gen].insert(self.node_def(b.target).name.clone(), edge);
        }

        // ---- settle boundaries ----
        let mut boundaries: Vec<BoundaryInfo> = Vec::new();
        for (gi, g) in self.generators.iter().enumerate() {
            for (ni, n) in g.nodes.iter().enumerate() {
                if !n.is_boundary() {
                    continue;
                }
                let down = slot_val(gi, ni, true);
                let up = slot_val(gi, ni, false);
                let own = match n.direction {
                    Direction::Outward => down.clone(),
                    Direction::Inward => up.clone(),
                }
                .expect("boundary own parameter is fixed");
                let mut settled: Option<Erased> = None;
                let mut had_pending = false;
                if let (Some(d), Some(u)) = (down, up) {
                    let mut check = Check::default();
                    let edge = (n.negotiate)(d.as_ref(), u.as_ref(), &mut check).map_err(|e| {
                        format!("compose: boundary {}.{} rejected: {e}", g.name, n.name)
                    })?;
                    if !check.failures.is_empty() {
                        return Err(format!(
                            "compose: boundary {}.{} rejected: {}",
                            g.name,
                            n.name,
                            check.failures.join("; ")
                        ));
                    }
                    had_pending = !check.pending.is_empty();
                    for p in check.pending {
                        pending.push(format!("{}.{}: {p}", g.name, n.name));
                    }
                    edges.push(SettledEdge {
                        wrapper: self.name.clone(),
                        bind: format!("{}.{} (boundary)", g.name, n.name),
                        protocol: n.protocol.to_string(),
                        contract: n.contract.to_string(),
                        edge: (n.edge_debug)(edge.as_ref()),
                    });
                    gen_edges[gi].insert(n.name.clone(), edge.clone());
                    settled = Some(edge);
                } else {
                    pending.push(format!("{}.{}: awaiting peer parameter", g.name, n.name));
                }
                boundaries.push(BoundaryInfo {
                    name: n.name.clone(),
                    direction: n.direction,
                    contract: n.contract,
                    protocol: n.protocol,
                    location: n.location.clone(),
                    own_param: own,
                    settled_edge: settled,
                    pending: had_pending,
                    negotiate: n.negotiate.clone(),
                    edge_eq: n.edge_eq.clone(),
                    edge_accepts: n.edge_accepts.clone(),
                    edge_debug: n.edge_debug.clone(),
                });
            }
        }

        // ---- assemble parameters + specialization sets ----
        let mut gen_params: Vec<Option<Erased>> = Vec::new();
        for (gi, g) in self.generators.iter().enumerate() {
            if g.frozen.is_some() {
                gen_params.push(None);
                continue;
            }
            let params = match &g.params_fn {
                Some(f) => {
                    let view = EdgeView { gen: &g.name, edges: &gen_edges[gi] };
                    Some(f(&view).map_err(|e| {
                        format!("compose: generator '{}' parameter assembly failed: {e}", g.name)
                    })?)
                }
                None => None,
            };
            if let Some(p) = &params {
                for set in &g.spec_sets {
                    let v = (set.extract)(p.as_ref()).ok_or_else(|| {
                        format!(
                            "compose: generator '{}' specialization parameter '{}' extract type mismatch",
                            g.name, set.param
                        )
                    })?;
                    if !set.values.contains(&v) {
                        return Err(format!(
                            "compose: generator '{}' negotiated {}={} not in declared specialization set {:?} — never silent widening",
                            g.name, set.param, v, set.values
                        ));
                    }
                }
            }
            gen_params.push(params);
        }

        Ok(NegotiatedDesign {
            wrapper: self.name.clone(),
            generators: self.generators,
            binds: self.binds,
            gen_params,
            edges,
            pending,
            boundaries,
        })
    }
}

/// One settled bind/boundary, recorded for traceability.
#[derive(Clone, Debug)]
pub struct SettledEdge {
    /// Wrapper the bind/boundary was negotiated in (frozen
    /// interiors keep their own wrapper name).
    pub wrapper: String,
    pub bind: String,
    pub protocol: String,
    pub contract: String,
    pub edge: String,
}

struct BoundaryInfo {
    name: String,
    direction: Direction,
    contract: &'static str,
    protocol: &'static str,
    location: String,
    own_param: Erased,
    settled_edge: Option<Erased>,
    pending: bool,
    negotiate: NegotiateFn,
    edge_eq: EdgeEqFn,
    edge_accepts: EdgeAcceptsFn,
    edge_debug: EdgeDebugFn,
}

/// A negotiated wrapper: settled edges, assembled parameters,
/// pending boundary checks.
pub struct NegotiatedDesign {
    wrapper: String,
    generators: Vec<GeneratorDef>,
    binds: Vec<Bind>,
    gen_params: Vec<Option<Erased>>,
    edges: Vec<SettledEdge>,
    pending: Vec<String>,
    boundaries: Vec<BoundaryInfo>,
}

impl NegotiatedDesign {
    pub fn wrapper(&self) -> &str {
        &self.wrapper
    }
    pub fn edges(&self) -> &[SettledEdge] {
        &self.edges
    }
    pub fn pending(&self) -> &[String] {
        &self.pending
    }
    pub fn params<P: 'static>(&self, generator: &str) -> Option<&P> {
        let gi = self.generators.iter().position(|g| g.name == generator)?;
        self.gen_params[gi].as_ref()?.downcast_ref::<P>()
    }
    /// Construct all generators, then run bind wiring closures.
    /// Lowers to today's elaboration unchanged.
    pub fn elaborate(mut self, sim: &mut Sim) -> ComposeResult<HashMap<String, Box<dyn Any>>> {
        // Settled edges export to the design snapshot / KDB listing
        // (probe-record precedent: listing records, not signals).
        // Frozen interiors record their own edges on recursion.
        for e in &self.edges {
            sim.record_compose_edge(ComposeEdgeSnapshot {
                wrapper: e.wrapper.clone(),
                bind: e.bind.clone(),
                protocol: e.protocol.clone(),
                contract: e.contract.clone(),
                edge: e.edge.clone(),
            });
        }
        let mut handles: Vec<Box<dyn Any>> = Vec::new();
        for (gi, g) in self.generators.iter_mut().enumerate() {
            if let Some(frozen) = g.frozen.take() {
                let inner = frozen.design.elaborate(sim)?;
                handles.push(Box::new(inner) as Box<dyn Any>);
                continue;
            }
            let handle = match (&g.elaborate_fn, &self.gen_params[gi]) {
                (Some(f), Some(p)) => f(p.as_ref(), sim)
                    .map_err(|e| format!("compose: generator '{}' elaborate failed: {e}", g.name))?,
                (Some(_), None) => {
                    return Err(format!("compose: generator '{}' has elaborate but no parameters", g.name))
                }
                _ => Box::new(()) as Box<dyn Any>,
            };
            handles.push(handle);
        }
        for b in &self.binds {
            if let Some(f) = &b.bind_fn {
                f(handles[b.source.gen].as_ref(), handles[b.target.gen].as_ref(), sim)?;
            }
        }
        Ok(self.generators.iter().map(|g| g.name.clone()).zip(handles).collect())
    }
    /// Seal as a frozen wrapper (IP block) for parent placement.
    pub fn freeze(self) -> FrozenWrapper {
        let mut boundary_edges = HashMap::new();
        let mut boundary_edge_debug = HashMap::new();
        let mut pending_boundaries = std::collections::HashSet::new();
        let mut boundaries = Vec::new();
        for b in &self.boundaries {
            if b.pending {
                pending_boundaries.insert(b.name.clone());
            }
            if let Some(e) = &b.settled_edge {
                boundary_edges.insert(b.name.clone(), e.clone());
                boundary_edge_debug.insert(b.name.clone(), (b.edge_debug)(e.as_ref()));
            }
            boundaries.push(FrozenBoundary {
                name: b.name.clone(),
                direction: b.direction,
                contract: b.contract,
                protocol: b.protocol,
                location: b.location.clone(),
                own_param: b.own_param.clone(),
                negotiate: b.negotiate.clone(),
                edge_eq: b.edge_eq.clone(),
                edge_accepts: b.edge_accepts.clone(),
                edge_debug: b.edge_debug.clone(),
            });
        }
        FrozenWrapper {
            boundaries,
            inner: FrozenInner { design: self, boundary_edges, boundary_edge_debug, pending_boundaries },
        }
    }
}

struct FrozenBoundary {
    name: String,
    direction: Direction,
    contract: &'static str,
    protocol: &'static str,
    location: String,
    own_param: Erased,
    negotiate: NegotiateFn,
    edge_eq: EdgeEqFn,
    edge_accepts: EdgeAcceptsFn,
    edge_debug: EdgeDebugFn,
}

/// A sealed negotiated wrapper: place with `Wrapper::place_frozen`.
pub struct FrozenWrapper {
    boundaries: Vec<FrozenBoundary>,
    inner: FrozenInner,
}
