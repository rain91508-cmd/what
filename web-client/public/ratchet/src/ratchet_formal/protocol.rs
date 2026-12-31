//! Protocol property packs (2026-12-28): ready/valid,
//! credit, APB, AXI channel, req/ack, deadlock/latency/
//! throughput templates as named `NamedProp` bundles over census
//! leaves. Packs are data, not a new discharge route:
//! asserts/assumptions/covers feed evaluator, SMT BMC,
//! monitor/native SVA, vacuity, and mutation exactly
//! like hand-written `sva!` statements. Liveness
//! obligations are assumptions only when explicitly
//! requested; safety packs never silently assume the
//! peer eventually responds.

use crate::prop::{NamedProp, Prop, PropExpr, PropKind};
use crate::ts::TransitionSystem;
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct ProtocolPack {
    pub name: String,
    pub props: Vec<NamedProp>,
}

impl ProtocolPack {
    pub fn asserts(&self) -> Vec<&NamedProp> {
        self.props
            .iter()
            .filter(|p| p.kind == PropKind::Assert)
            .collect()
    }
    pub fn assumptions(&self) -> Vec<&NamedProp> {
        self.props
            .iter()
            .filter(|p| matches!(p.kind, PropKind::Assume | PropKind::Restrict))
            .collect()
    }
    pub fn covers(&self) -> Vec<&NamedProp> {
        self.props
            .iter()
            .filter(|p| p.kind == PropKind::Cover)
            .collect()
    }
    pub fn names(&self) -> Vec<String> {
        self.props.iter().filter_map(|p| p.name.clone()).collect()
    }
    pub fn leaves(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for p in &self.props {
            p.leaves(&mut out);
        }
        out
    }
    pub fn validate(&self, ts: &TransitionSystem) -> Result<(), String> {
        for p in &self.props {
            p.validate_form()?;
            p.prop.validate(ts).map_err(|e| {
                format!(
                    "protocol pack {} statement {}: {e}",
                    self.name,
                    p.name.as_deref().unwrap_or("<unnamed>")
                )
            })?;
        }
        Ok(())
    }
    /// Concatenate packs; duplicate statement names refuse.
    pub fn merge(name: &str, packs: Vec<ProtocolPack>) -> Result<ProtocolPack, String> {
        let mut seen = BTreeSet::new();
        let mut props = Vec::new();
        for pack in packs {
            for p in pack.props {
                if let Some(n) = &p.name {
                    if !seen.insert(n.clone()) {
                        return Err(format!("protocol pack merge: duplicate statement name {n}"));
                    }
                }
                props.push(p);
            }
        }
        Ok(ProtocolPack {
            name: name.into(),
            props,
        })
    }
}

fn leaf(s: &str) -> Prop {
    Prop::leaf(s)
}
fn not(p: Prop) -> Prop {
    Prop::Not(Box::new(p))
}
fn and(v: Vec<Prop>) -> Prop {
    Prop::And(v)
}
fn or(v: Vec<Prop>) -> Prop {
    Prop::Or(v)
}
fn imp(a: Prop, b: Prop) -> Prop {
    Prop::Overlap(Box::new(a), Box::new(b))
}
fn imp_next(a: Prop, b: Prop) -> Prop {
    Prop::NonOverlap(Box::new(a), Box::new(b))
}
fn named(prefix: &str, rule: &str, kind: PropKind, prop: Prop) -> NamedProp {
    NamedProp::new(kind, Some(format!("{prefix}.{rule}")), prop)
}
fn disable(reset: &Option<String>, p: Prop) -> Prop {
    match reset {
        Some(r) => Prop::DisableIf(Box::new(leaf(r)), Box::new(p)),
        None => p,
    }
}
fn check_names(pack: &str, roles: &[(&str, &str)]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for (role, signal) in roles {
        if signal.trim().is_empty() {
            return Err(format!("protocol pack {pack}: {role} signal name is empty"));
        }
        if !seen.insert(*signal) {
            return Err(format!(
                "protocol pack {pack}: signal {signal} bound to multiple roles (second: {role})"
            ));
        }
    }
    Ok(())
}
fn opt_role<'a>(role: &'a str, s: &'a Option<String>) -> Option<(&'a str, &'a str)> {
    s.as_deref().map(|v| (role, v))
}

#[derive(Clone, Debug, Default)]
pub struct ReadyValid {
    pub prefix: String,
    pub valid: String,
    pub ready: String,
    pub data: Option<String>,
    pub reset: Option<String>,
    /// Assume sink eventually asserts ready while valid.
    pub assume_eventually_ready: bool,
    /// Assert ready within this many cycles of valid.
    pub max_stall: Option<u32>,
}

pub fn ready_valid(cfg: &ReadyValid) -> Result<ProtocolPack, String> {
    let mut roles = vec![("valid", cfg.valid.as_str()), ("ready", cfg.ready.as_str())];
    if let Some(r) = opt_role("data", &cfg.data) {
        roles.push(r);
    }
    if let Some(r) = opt_role("reset", &cfg.reset) {
        roles.push(r);
    }
    check_names("ready_valid", &roles)?;
    if cfg.prefix.trim().is_empty() {
        return Err("protocol pack ready_valid: prefix is empty".into());
    }
    if cfg.max_stall == Some(0) {
        return Err("protocol pack ready_valid: max_stall must be at least 1".into());
    }
    let (v, r) = (leaf(&cfg.valid), leaf(&cfg.ready));
    let stall = and(vec![v.clone(), not(r.clone())]);
    let mut props = vec![
        named(
            &cfg.prefix,
            "valid_stable_until_ready",
            PropKind::Assert,
            disable(&cfg.reset, imp_next(stall.clone(), v.clone())),
        ),
        named(
            &cfg.prefix,
            "cover_transfer",
            PropKind::Cover,
            and(vec![v.clone(), r.clone()]),
        ),
        named(&cfg.prefix, "cover_stall", PropKind::Cover, stall.clone()),
    ];
    if let Some(data) = &cfg.data {
        props.insert(
            1,
            named(
                &cfg.prefix,
                "data_stable_until_ready",
                PropKind::Assert,
                disable(&cfg.reset, imp_next(stall.clone(), Prop::stable(data))),
            ),
        );
    }
    if let Some(reset) = &cfg.reset {
        props.push(named(
            &cfg.prefix,
            "valid_low_after_reset",
            PropKind::Assert,
            imp_next(leaf(reset), not(v.clone())),
        ));
    }
    if cfg.assume_eventually_ready {
        props.push(named(
            &cfg.prefix,
            "assume_eventually_ready",
            PropKind::Assume,
            disable(
                &cfg.reset,
                imp(v.clone(), Prop::StrongEventually(Box::new(r.clone()))),
            ),
        ));
    }
    if let Some(n) = cfg.max_stall {
        props.push(named(
            &cfg.prefix,
            "ready_within_bound",
            PropKind::Assert,
            disable(
                &cfg.reset,
                imp(v, Prop::RangedEventually(0, Some(n), true, Box::new(r))),
            ),
        ));
    }
    Ok(ProtocolPack {
        name: cfg.prefix.clone(),
        props,
    })
}

#[derive(Clone, Debug, Default)]
pub struct AxiChannel {
    pub prefix: String,
    pub valid: String,
    pub ready: String,
    pub payload: Vec<String>,
    pub last: Option<String>,
    pub reset: Option<String>,
    pub assume_eventually_ready: bool,
    pub max_stall: Option<u32>,
}

/// AXI VALID/READY channel rules observable at cycle
/// granularity. Boundary: "VALID must not wait for
/// READY" is a combinational-dependency rule, not
/// observable from cycle traces; it is not asserted.
pub fn axi_channel(cfg: &AxiChannel) -> Result<ProtocolPack, String> {
    let mut roles = vec![("valid", cfg.valid.as_str()), ("ready", cfg.ready.as_str())];
    for p in &cfg.payload {
        roles.push(("payload", p.as_str()));
    }
    if let Some(r) = opt_role("last", &cfg.last) {
        roles.push(r);
    }
    if let Some(r) = opt_role("reset", &cfg.reset) {
        roles.push(r);
    }
    check_names("axi_channel", &roles)?;
    let base = ready_valid(&ReadyValid {
        prefix: cfg.prefix.clone(),
        valid: cfg.valid.clone(),
        ready: cfg.ready.clone(),
        data: None,
        reset: cfg.reset.clone(),
        assume_eventually_ready: cfg.assume_eventually_ready,
        max_stall: cfg.max_stall,
    })?;
    let stall = and(vec![leaf(&cfg.valid), not(leaf(&cfg.ready))]);
    let mut props = base.props;
    for p in &cfg.payload {
        props.push(named(
            &cfg.prefix,
            &format!("payload_stable_{p}"),
            PropKind::Assert,
            disable(&cfg.reset, imp_next(stall.clone(), Prop::stable(p))),
        ));
    }
    if let Some(last) = &cfg.last {
        props.push(named(
            &cfg.prefix,
            "last_stable_until_ready",
            PropKind::Assert,
            disable(&cfg.reset, imp_next(stall, Prop::stable(last))),
        ));
        props.push(named(
            &cfg.prefix,
            "cover_last_transfer",
            PropKind::Cover,
            and(vec![leaf(&cfg.valid), leaf(&cfg.ready), leaf(last)]),
        ));
    }
    Ok(ProtocolPack {
        name: cfg.prefix.clone(),
        props,
    })
}

#[derive(Clone, Debug, Default)]
pub struct Credit {
    pub prefix: String,
    pub send: String,
    pub credit_return: String,
    pub outstanding: String,
    pub capacity: u32,
    pub reset: Option<String>,
}

/// Credit flow control: `outstanding` counts sends not
/// yet returned; capacity is the credit pool size.
pub fn credit(cfg: &Credit) -> Result<ProtocolPack, String> {
    let mut roles = vec![
        ("send", cfg.send.as_str()),
        ("credit_return", cfg.credit_return.as_str()),
        ("outstanding", cfg.outstanding.as_str()),
    ];
    if let Some(r) = opt_role("reset", &cfg.reset) {
        roles.push(r);
    }
    check_names("credit", &roles)?;
    if cfg.prefix.trim().is_empty() {
        return Err("protocol pack credit: prefix is empty".into());
    }
    if cfg.capacity == 0 {
        return Err("protocol pack credit: capacity must be at least 1".into());
    }
    let cap = cfg.capacity as i128;
    let (send, ret) = (leaf(&cfg.send), leaf(&cfg.credit_return));
    let count = |op: &'static str, v: i128| Prop::cmp(&cfg.outstanding, op, v);
    let past = PropExpr::Past(Box::new(PropExpr::Leaf(cfg.outstanding.clone())), 1);
    let update = |delta: i128| Prop::ArithCmp {
        lhs: PropExpr::Leaf(cfg.outstanding.clone()),
        op: "==",
        rhs: PropExpr::Bin(
            "+",
            Box::new(past.clone()),
            Box::new(PropExpr::Const(delta)),
        ),
    };
    let case = |s: bool, r: bool, d: i128| {
        let a = and(vec![
            if s { send.clone() } else { not(send.clone()) },
            if r { ret.clone() } else { not(ret.clone()) },
        ]);
        disable(&cfg.reset, imp_next(a, update(d)))
    };
    let mut props = vec![
        named(
            &cfg.prefix,
            "outstanding_within_capacity",
            PropKind::Assert,
            count("<=", cap),
        ),
        named(
            &cfg.prefix,
            "no_send_when_full",
            PropKind::Assert,
            imp(send.clone(), or(vec![count("<", cap), ret.clone()])),
        ),
        named(
            &cfg.prefix,
            "no_return_when_empty",
            PropKind::Assert,
            imp(ret.clone(), or(vec![count(">", 0), send.clone()])),
        ),
        named(
            &cfg.prefix,
            "count_send",
            PropKind::Assert,
            case(true, false, 1),
        ),
        named(
            &cfg.prefix,
            "count_return",
            PropKind::Assert,
            case(false, true, -1),
        ),
        named(
            &cfg.prefix,
            "count_hold",
            PropKind::Assert,
            case(false, false, 0),
        ),
        named(
            &cfg.prefix,
            "count_both",
            PropKind::Assert,
            case(true, true, 0),
        ),
        named(&cfg.prefix, "cover_full", PropKind::Cover, count("==", cap)),
        named(&cfg.prefix, "cover_empty", PropKind::Cover, count("==", 0)),
        named(
            &cfg.prefix,
            "cover_send_return",
            PropKind::Cover,
            and(vec![send, ret]),
        ),
    ];
    if let Some(reset) = &cfg.reset {
        props.push(named(
            &cfg.prefix,
            "outstanding_zero_after_reset",
            PropKind::Assert,
            imp_next(leaf(reset), count("==", 0)),
        ));
    }
    Ok(ProtocolPack {
        name: cfg.prefix.clone(),
        props,
    })
}

#[derive(Clone, Debug, Default)]
pub struct Apb {
    pub prefix: String,
    pub psel: String,
    pub penable: String,
    pub pready: String,
    pub pwrite: String,
    pub paddr: String,
    pub pwdata: Option<String>,
    pub pslverr: Option<String>,
    pub reset: Option<String>,
}

/// APB setup/access phase rules (single completer).
pub fn apb(cfg: &Apb) -> Result<ProtocolPack, String> {
    let mut roles = vec![
        ("psel", cfg.psel.as_str()),
        ("penable", cfg.penable.as_str()),
        ("pready", cfg.pready.as_str()),
        ("pwrite", cfg.pwrite.as_str()),
        ("paddr", cfg.paddr.as_str()),
    ];
    if let Some(r) = opt_role("pwdata", &cfg.pwdata) {
        roles.push(r);
    }
    if let Some(r) = opt_role("pslverr", &cfg.pslverr) {
        roles.push(r);
    }
    if let Some(r) = opt_role("reset", &cfg.reset) {
        roles.push(r);
    }
    check_names("apb", &roles)?;
    if cfg.prefix.trim().is_empty() {
        return Err("protocol pack apb: prefix is empty".into());
    }
    let (sel, en, rdy, wr) = (
        leaf(&cfg.psel),
        leaf(&cfg.penable),
        leaf(&cfg.pready),
        leaf(&cfg.pwrite),
    );
    let setup = and(vec![sel.clone(), not(en.clone())]);
    let wait = and(vec![sel.clone(), en.clone(), not(rdy.clone())]);
    let complete = and(vec![sel.clone(), en.clone(), rdy.clone()]);
    let mut props = vec![
        named(
            &cfg.prefix,
            "penable_requires_psel",
            PropKind::Assert,
            imp(en.clone(), sel.clone()),
        ),
        named(
            &cfg.prefix,
            "setup_then_access",
            PropKind::Assert,
            disable(&cfg.reset, imp_next(setup.clone(), en.clone())),
        ),
        named(
            &cfg.prefix,
            "wait_holds_access",
            PropKind::Assert,
            disable(
                &cfg.reset,
                imp_next(wait.clone(), and(vec![sel.clone(), en.clone()])),
            ),
        ),
        named(
            &cfg.prefix,
            "complete_drops_penable",
            PropKind::Assert,
            disable(&cfg.reset, imp_next(complete.clone(), not(en.clone()))),
        ),
        named(
            &cfg.prefix,
            "penable_rose_after_setup",
            PropKind::Assert,
            disable(
                &cfg.reset,
                imp(
                    Prop::rose(&cfg.penable),
                    Prop::Past(Box::new(setup.clone())),
                ),
            ),
        ),
        named(
            &cfg.prefix,
            "addr_stable_setup_access",
            PropKind::Assert,
            disable(
                &cfg.reset,
                imp_next(setup.clone(), Prop::stable(&cfg.paddr)),
            ),
        ),
        named(
            &cfg.prefix,
            "write_stable_setup_access",
            PropKind::Assert,
            disable(&cfg.reset, imp_next(setup, Prop::stable(&cfg.pwrite))),
        ),
        named(
            &cfg.prefix,
            "addr_stable_wait",
            PropKind::Assert,
            disable(&cfg.reset, imp_next(wait.clone(), Prop::stable(&cfg.paddr))),
        ),
        named(
            &cfg.prefix,
            "write_stable_wait",
            PropKind::Assert,
            disable(
                &cfg.reset,
                imp_next(wait.clone(), Prop::stable(&cfg.pwrite)),
            ),
        ),
        named(
            &cfg.prefix,
            "cover_read_complete",
            PropKind::Cover,
            and(vec![complete.clone(), not(wr.clone())]),
        ),
        named(
            &cfg.prefix,
            "cover_write_complete",
            PropKind::Cover,
            and(vec![complete.clone(), wr.clone()]),
        ),
        named(&cfg.prefix, "cover_wait", PropKind::Cover, wait.clone()),
    ];
    if let Some(wdata) = &cfg.pwdata {
        props.push(named(
            &cfg.prefix,
            "wdata_stable_wait_write",
            PropKind::Assert,
            disable(
                &cfg.reset,
                imp_next(and(vec![wait, wr]), Prop::stable(wdata)),
            ),
        ));
    }
    if let Some(err) = &cfg.pslverr {
        props.push(named(
            &cfg.prefix,
            "pslverr_only_on_complete",
            PropKind::Assert,
            imp(leaf(err), complete),
        ));
    }
    if let Some(reset) = &cfg.reset {
        props.push(named(
            &cfg.prefix,
            "idle_after_reset",
            PropKind::Assert,
            imp_next(leaf(reset), and(vec![not(sel), not(en)])),
        ));
    }
    Ok(ProtocolPack {
        name: cfg.prefix.clone(),
        props,
    })
}

#[derive(Clone, Debug, Default)]
pub struct ReqAck {
    pub prefix: String,
    pub req: String,
    pub ack: String,
    pub reset: Option<String>,
    pub assume_eventually_ack: bool,
}

/// Four-phase req/ack handshake.
pub fn req_ack(cfg: &ReqAck) -> Result<ProtocolPack, String> {
    let mut roles = vec![("req", cfg.req.as_str()), ("ack", cfg.ack.as_str())];
    if let Some(r) = opt_role("reset", &cfg.reset) {
        roles.push(r);
    }
    check_names("req_ack", &roles)?;
    if cfg.prefix.trim().is_empty() {
        return Err("protocol pack req_ack: prefix is empty".into());
    }
    let (req, ack) = (leaf(&cfg.req), leaf(&cfg.ack));
    let mut props = vec![
        named(
            &cfg.prefix,
            "req_held_until_ack",
            PropKind::Assert,
            disable(
                &cfg.reset,
                imp_next(and(vec![req.clone(), not(ack.clone())]), req.clone()),
            ),
        ),
        named(
            &cfg.prefix,
            "ack_requires_req",
            PropKind::Assert,
            imp(ack.clone(), req.clone()),
        ),
        named(
            &cfg.prefix,
            "ack_drops_after_req",
            PropKind::Assert,
            disable(&cfg.reset, imp_next(not(req.clone()), not(ack.clone()))),
        ),
        named(
            &cfg.prefix,
            "cover_handshake",
            PropKind::Cover,
            and(vec![req.clone(), ack]),
        ),
    ];
    if cfg.assume_eventually_ack {
        props.push(named(
            &cfg.prefix,
            "assume_eventually_ack",
            PropKind::Assume,
            disable(
                &cfg.reset,
                imp(req, Prop::StrongEventually(Box::new(leaf(&cfg.ack)))),
            ),
        ));
    }
    Ok(ProtocolPack {
        name: cfg.prefix.clone(),
        props,
    })
}

/// Deadlock/livelock template: pending work eventually
/// progresses. As an assumption it is the fairness
/// input to Büchi/ranking; as an assert it is the
/// liveness obligation itself.
pub fn eventually_progress(
    prefix: &str,
    pending: &str,
    progress: &str,
    assume: bool,
) -> Result<ProtocolPack, String> {
    check_names(
        "eventually_progress",
        &[("pending", pending), ("progress", progress)],
    )?;
    if prefix.trim().is_empty() {
        return Err("protocol pack eventually_progress: prefix is empty".into());
    }
    let kind = if assume {
        PropKind::Assume
    } else {
        PropKind::Assert
    };
    Ok(ProtocolPack {
        name: prefix.into(),
        props: vec![
            named(
                prefix,
                "pending_eventually_progresses",
                kind,
                imp(
                    leaf(pending),
                    Prop::StrongEventually(Box::new(leaf(progress))),
                ),
            ),
            named(prefix, "cover_progress", PropKind::Cover, leaf(progress)),
        ],
    })
}

/// Bounded latency template: request answered within
/// `bound` cycles (0 = same cycle).
pub fn latency_bound(
    prefix: &str,
    request: &str,
    response: &str,
    bound: u32,
) -> Result<ProtocolPack, String> {
    check_names(
        "latency_bound",
        &[("request", request), ("response", response)],
    )?;
    if prefix.trim().is_empty() {
        return Err("protocol pack latency_bound: prefix is empty".into());
    }
    if bound > 128 {
        return Err(format!(
            "protocol pack latency_bound: bound {bound} exceeds window cap 128"
        ));
    }
    Ok(ProtocolPack {
        name: prefix.into(),
        props: vec![
            named(
                prefix,
                "response_within_bound",
                PropKind::Assert,
                imp(
                    leaf(request),
                    Prop::RangedEventually(0, Some(bound), true, Box::new(leaf(response))),
                ),
            ),
            named(prefix, "cover_response", PropKind::Cover, leaf(response)),
        ],
    })
}

/// Throughput templates: the rate dual of
/// `latency_bound`. `throughput_at_least` asserts at
/// least `count` event cycles in every `window`-cycle
/// span where demand holds throughout (sustained
/// service; demand `None` = every span);
/// `throughput_at_most` asserts at most `count`
/// (bandwidth cap). The pack form is data for the
/// evaluator / SMT BMC / monitor / native SVA routes:
/// demand at every offset implies a cycle-bounded goto
/// repetition of the event (`event[->count within
/// window - 1]`: the goto bound is the last offset,
/// so the span is exactly `window` cycles), resp.
/// forbids the `count + 1`-th event
/// inside the span. The unbounded proof route over a
/// transition system is `crate::throughput`
/// (`prove_throughput`, IC3 over a history monitor);
/// both spell the same window predicate and the
/// differential tests pin them against one hand
/// predicate. Trivial bounds refuse by name, matching
/// `ThroughputBound::validate`.
fn throughput_pack(
    prefix: &str,
    event: &str,
    demand: Option<&str>,
    count: u32,
    window: u32,
    at_least: bool,
) -> Result<ProtocolPack, String> {
    let pack = if at_least {
        "throughput_at_least"
    } else {
        "throughput_at_most"
    };
    let mut roles = vec![("event", event)];
    if let Some(d) = demand {
        roles.push(("demand", d));
    }
    check_names(pack, &roles)?;
    if prefix.trim().is_empty() {
        return Err(format!("protocol pack {pack}: prefix is empty"));
    }
    if window == 0 || window > 128 {
        return Err(format!(
            "protocol pack {pack}: window {window} outside 1..=128 (refused by name)"
        ));
    }
    if at_least && count == 0 {
        return Err(format!(
            "protocol pack {pack}: at-least count 0 is trivially true (refused by name)"
        ));
    }
    if at_least && count > window {
        return Err(format!(
            "protocol pack {pack}: at-least count {count} exceeds window {window} for a Bool event (refused by name)"
        ));
    }
    if !at_least && count >= window {
        return Err(format!(
            "protocol pack {pack}: at-most count {count} in a {window}-cycle window is trivially true for a Bool event (refused by name)"
        ));
    }
    let consequent = if at_least {
        Prop::Goto(Box::new(leaf(event)), count, window - 1)
    } else {
        not(Prop::Goto(Box::new(leaf(event)), count + 1, window - 1))
    };
    // Property implication, not sequence overlap: the
    // demand conjunction spans the whole window, and
    // the goto consequent is attempted at the same
    // cycle (overlap would start it at the demand
    // sequence's match end, a window too late).
    let assertion = match demand {
        None => consequent,
        Some(d) => Prop::Implies(
            Box::new(and(
                (0..window)
                    .map(|i| {
                        if i == 0 {
                            leaf(d)
                        } else {
                            Prop::Delay(i, Box::new(leaf(d)))
                        }
                    })
                    .collect(),
            )),
            Box::new(consequent),
        ),
    };
    Ok(ProtocolPack {
        name: prefix.into(),
        props: vec![
            named(
                prefix,
                if at_least {
                    "throughput_at_least"
                } else {
                    "throughput_at_most"
                },
                PropKind::Assert,
                assertion,
            ),
            named(prefix, "cover_event", PropKind::Cover, leaf(event)),
        ],
    })
}

pub fn throughput_at_least(
    prefix: &str,
    event: &str,
    demand: Option<&str>,
    count: u32,
    window: u32,
) -> Result<ProtocolPack, String> {
    throughput_pack(prefix, event, demand, count, window, true)
}

pub fn throughput_at_most(
    prefix: &str,
    event: &str,
    demand: Option<&str>,
    count: u32,
    window: u32,
) -> Result<ProtocolPack, String> {
    throughput_pack(prefix, event, demand, count, window, false)
}
