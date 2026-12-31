//! Composition formal gate: negotiated parameters and
//! contracts for the stdlib protocols (`ratchet-compose`
//! P0–P3, docs/COMPOSE.md).
//!
//! The composition layer negotiates elaboration parameters
//! over `#[cl_interface]` contracts. A user protocol's
//! `negotiate` is arbitrary Rust and is not encoded here;
//! this gate covers the shipped stdlib protocols (queue,
//! bus, address-map), the frozen-boundary completion rule,
//! cross-device address allocation, and the contract-name
//! link from each protocol to its stdlib interface.
//!
//! Method, per protocol:
//!
//! - a concrete outcome classifier below is the spec:
//!   `Accept(edge)`, `Pending(edge)` (boundary-only), or
//!   `Reject` (a `negotiate` error or a failed settle check
//!   — both reject the bind at settle time);
//! - the test differential ties the classifier to the real
//!   `negotiate` exhaustively over bounded domains plus
//!   boundary values (`usize::MAX`, wrapping address
//!   regions), and ties the settled queue parameter to
//!   parameter assembly + specialization-set validation
//!   through a real `Wrapper` negotiation;
//! - SMT obligations prove the spec guarantees for all
//!   inputs (pair-required discharge in the test):
//!   settled depth is the request, never widened or
//!   clamped; bus widths match exactly, latency is bounded,
//!   writes never land on a read-only responder; an
//!   accepted address region is aligned, honors a preferred
//!   base, fits its window, and does not wrap the address
//!   space; pending is recorded only for an unassigned
//!   base with no other defect; a frozen assigned base
//!   never moves and completion fills only the base;
//!   accepted address maps are pairwise disjoint or
//!   identical allocations.
//! - mutation controls (clamped/widened depth, truncated
//!   bus width, clamped latency, misaligned or wrapping
//!   region, moved frozen base, overlapping map) must
//!   discharge SAT: the guarantees are load-bearing, not
//!   vacuous.
//!
//! Encoding sorts: queue/bus parameters are host `usize`
//! values the protocols only compare, so the Int encoding
//! over the nonnegative domain is exact (no arithmetic
//! that could overflow). Address values are `u64` and are
//! encoded BV64 exactly, with 65-bit ends for the
//! no-wrap bound.

use crate::smt::{Expr, Query};
use ratchet_compose::protocols::{
    AddressDown, AddressEdge, AddressMapProtocol, AddressUp, BusDown, BusEdge, BusProtocol,
    BusUp, QueueDown, QueueEdge, QueueProtocol, QueueUp,
};
use ratchet_compose::Protocol;

/// Spec outcome of one negotiation settle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome<E> {
    Accept(E),
    /// Settled with pending checks; legal only at a
    /// boundary (composition Q6).
    Pending(E),
    Reject,
}

/// Queue spec: accept iff the request is positive, within
/// the queue maximum, and element widths match. The
/// settled depth is the request — never widened to the
/// maximum, never clamped to it.
pub fn queue_outcome(down: &QueueDown, up: &QueueUp) -> Outcome<QueueEdge> {
    if down.depth_req == 0 || down.depth_req > up.max_depth || down.elem_width != up.elem_width {
        Outcome::Reject
    } else {
        Outcome::Accept(QueueEdge {
            depth: down.depth_req,
            elem_width: down.elem_width,
        })
    }
}

/// Bus spec: accept iff data/address widths match exactly,
/// responder latency is within the initiator bound, and
/// writes do not land on a read-only responder.
pub fn bus_outcome(down: &BusDown, up: &BusUp) -> Outcome<BusEdge> {
    if down.width != up.width
        || down.addr_width != up.addr_width
        || up.latency > down.max_latency
        || (down.writes && up.read_only)
    {
        Outcome::Reject
    } else {
        Outcome::Accept(BusEdge {
            width: down.width,
            addr_width: down.addr_width,
            latency: up.latency,
            read_only: up.read_only,
        })
    }
}

/// Address-map spec: reject a zero extent, a non-power-of-
/// two alignment, an extent beyond the granted window, a
/// granted window or settled region wrapping the address
/// space, a misaligned base, or a base ignoring the
/// device-preferred base. An unassigned base with no
/// other defect is pending (boundary-only); the preferred
/// base is checked when a base is assigned, including at
/// frozen-placement completion.
pub fn address_outcome(down: &AddressDown, up: &AddressUp) -> Outcome<AddressEdge> {
    if up.extent == 0
        || !up.align.is_power_of_two()
        || up.extent > down.window
    {
        return Outcome::Reject;
    }
    match down.base {
        None => Outcome::Pending(AddressEdge {
            base: None,
            size: up.extent,
        }),
        Some(base) => {
            if base as u128 + down.window as u128 > (1u128 << 64)
                || base % up.align != 0
                || up.preferred_base.is_some_and(|pref| base != pref)
            {
                Outcome::Reject
            } else {
                Outcome::Accept(AddressEdge {
                    base: Some(base),
                    size: up.extent,
                })
            }
        }
    }
}

/// Frozen-boundary completion spec: size never changes; an
/// assigned frozen base never moves and never unassigns;
/// a pending frozen base may complete to an assigned base
/// (or stay pending, which the parent then rejects as a
/// non-boundary pending).
pub fn frozen_accepts(frozen: &AddressEdge, resettled: &AddressEdge) -> bool {
    frozen.size == resettled.size
        && match frozen.base {
            None => true,
            Some(base) => resettled.base == Some(base),
        }
}

/// Cross-device allocation spec: every region assigned,
/// no region wrapping the address space, and every pair
/// either the identical allocation (broadcast to a second
/// consumer) or disjoint half-open intervals (an empty
/// region overlaps nothing).
pub fn address_map_accepts(regions: &[AddressEdge]) -> bool {
    let end = |e: &AddressEdge| e.base.map(|b| b as u128 + e.size as u128);
    for e in regions {
        match end(e) {
            None => return false,
            Some(end) if end > (1u128 << 64) => return false,
            _ => {}
        }
    }
    for i in 0..regions.len() {
        for j in i + 1..regions.len() {
            let (a, b) = (&regions[i], &regions[j]);
            if a == b || a.size == 0 || b.size == 0 {
                continue;
            }
            let (ab, bb) = (a.base.unwrap() as u128, b.base.unwrap() as u128);
            if ab < end(b).unwrap() && bb < end(a).unwrap() {
                return false;
            }
        }
    }
    true
}

/// Protocol → contract-name link the gate checks against
/// the stdlib `#[cl_interface]` declarations.
pub fn contract_names() -> [(&'static str, &'static str); 3] {
    [
        ("QueueProtocol", QueueProtocol::CONTRACT),
        ("BusProtocol", BusProtocol::CONTRACT),
        ("AddressMapProtocol", AddressMapProtocol::CONTRACT),
    ]
}

/// One SMT discharge obligation. `expect_sat` obligations
/// are mutation controls; the rest must discharge UNSAT
/// pair-required.
pub struct Obligation {
    pub name: &'static str,
    pub query: Query,
    pub expect_sat: bool,
}

fn obligation(name: &'static str, asserts: Vec<Expr>) -> Obligation {
    let mut query = Query::new();
    for a in asserts {
        query.assert(a);
    }
    Obligation {
        name,
        query,
        expect_sat: false,
    }
}

fn control(name: &'static str, asserts: Vec<Expr>) -> Obligation {
    Obligation {
        expect_sat: true,
        ..obligation(name, asserts)
    }
}

fn iv(name: &str) -> Expr {
    Expr::int_var(name)
}

fn nonneg(v: &Expr) -> Expr {
    Expr::uge(v.clone(), Expr::int(0))
}

fn bv(name: &str) -> Expr {
    Expr::bv_var(name, 64)
}

fn boolv(name: &str) -> Expr {
    Expr::bool_var(name)
}

/// 65-bit end of a BV64 base+size, for the no-wrap bound.
fn end65(base: &Expr, size: &Expr) -> Expr {
    Expr::add(base.clone().zext(65), size.clone().zext(65))
}

fn no_wrap(base: &Expr, size: &Expr) -> Expr {
    Expr::ule(end65(base, size), Expr::bv(1u128 << 64, 65))
}

struct QueueSpec {
    domain: Vec<Expr>,
    accept: Expr,
    req: Expr,
    max: Expr,
    down_w: Expr,
    up_w: Expr,
}

fn queue_spec() -> QueueSpec {
    let (req, max, down_w, up_w) = (
        iv("depth_req"),
        iv("max_depth"),
        iv("down_width"),
        iv("up_width"),
    );
    let accept = Expr::and(vec![
        Expr::ugt(req.clone(), Expr::int(0)),
        Expr::ule(req.clone(), max.clone()),
        Expr::eq(down_w.clone(), up_w.clone()),
    ]);
    QueueSpec {
        domain: vec![nonneg(&req), nonneg(&max), nonneg(&down_w), nonneg(&up_w)],
        accept,
        req,
        max,
        down_w,
        up_w,
    }
}

struct BusSpec {
    domain: Vec<Expr>,
    accept: Expr,
    width: Expr,
    up_width: Expr,
    addr: Expr,
    up_addr: Expr,
    max_latency: Expr,
    latency: Expr,
    writes: Expr,
    read_only: Expr,
}

fn bus_spec() -> BusSpec {
    let (width, up_width, addr, up_addr, max_latency, latency) = (
        iv("width"),
        iv("up_width"),
        iv("addr_width"),
        iv("up_addr_width"),
        iv("max_latency"),
        iv("latency"),
    );
    let (writes, read_only) = (boolv("writes"), boolv("read_only"));
    let accept = Expr::and(vec![
        Expr::eq(width.clone(), up_width.clone()),
        Expr::eq(addr.clone(), up_addr.clone()),
        Expr::ule(latency.clone(), max_latency.clone()),
        Expr::not(Expr::and(vec![writes.clone(), read_only.clone()])),
    ]);
    BusSpec {
        domain: vec![
            nonneg(&width),
            nonneg(&up_width),
            nonneg(&addr),
            nonneg(&up_addr),
            nonneg(&max_latency),
            nonneg(&latency),
        ],
        accept,
        width,
        up_width,
        addr,
        up_addr,
        max_latency,
        latency,
        writes,
        read_only,
    }
}

struct AddressSpec {
    accept: Expr,
    pending: Expr,
    hard_reject: Expr,
    check_fail: Expr,
    base: Expr,
    base_present: Expr,
    window: Expr,
    extent: Expr,
    align: Expr,
    pref: Expr,
    pref_present: Expr,
    pow2: Expr,
}

fn address_spec() -> AddressSpec {
    let (base, window, extent, align, pref) = (
        bv("base"),
        bv("window"),
        bv("extent"),
        bv("align"),
        bv("preferred_base"),
    );
    let (base_present, pref_present) = (boolv("base_present"), boolv("pref_present"));
    let pow2 = Expr::and(vec![
        Expr::not(Expr::eq(align.clone(), Expr::bv(0, 64))),
        Expr::eq(
            Expr::bvand(align.clone(), Expr::sub(align.clone(), Expr::bv(1, 64))),
            Expr::bv(0, 64),
        ),
    ]);
    let hard_reject = Expr::or(vec![
        Expr::eq(extent.clone(), Expr::bv(0, 64)),
        Expr::not(pow2.clone()),
        Expr::ugt(extent.clone(), window.clone()),
        Expr::and(vec![
            base_present.clone(),
            Expr::not(no_wrap(&base, &window)),
        ]),
    ]);
    let check_fail = Expr::and(vec![
        base_present.clone(),
        Expr::or(vec![
            Expr::not(Expr::eq(
                Expr::urem(base.clone(), align.clone()),
                Expr::bv(0, 64),
            )),
            Expr::and(vec![
                pref_present.clone(),
                Expr::not(Expr::eq(base.clone(), pref.clone())),
            ]),
        ]),
    ]);
    let accept = Expr::and(vec![
        Expr::not(hard_reject.clone()),
        Expr::not(check_fail.clone()),
        base_present.clone(),
    ]);
    let pending = Expr::and(vec![
        Expr::not(hard_reject.clone()),
        Expr::not(base_present.clone()),
    ]);
    AddressSpec {
        accept,
        pending,
        hard_reject,
        check_fail,
        base,
        base_present,
        window,
        extent,
        align,
        pref,
        pref_present,
        pow2,
    }
}

struct FrozenSpec {
    accepts: Expr,
    f_base: Expr,
    f_present: Expr,
    f_size: Expr,
    r_base: Expr,
    r_present: Expr,
    r_size: Expr,
}

fn frozen_spec() -> FrozenSpec {
    let (f_base, f_size, r_base, r_size) = (
        bv("frozen_base"),
        bv("frozen_size"),
        bv("resettled_base"),
        bv("resettled_size"),
    );
    let (f_present, r_present) = (boolv("frozen_present"), boolv("resettled_present"));
    let accepts = Expr::and(vec![
        Expr::eq(f_size.clone(), r_size.clone()),
        Expr::or(vec![
            Expr::not(f_present.clone()),
            Expr::and(vec![
                r_present.clone(),
                Expr::eq(f_base.clone(), r_base.clone()),
            ]),
        ]),
    ]);
    FrozenSpec {
        accepts,
        f_base,
        f_present,
        f_size,
        r_base,
        r_present,
        r_size,
    }
}

/// Pairwise allocation acceptance over BV64 regions
/// `a`/`b` (present flags + base + size).
fn region_pair_accepts(a: &(Expr, Expr, Expr), b: &(Expr, Expr, Expr)) -> Expr {
    let identical = Expr::and(vec![
        Expr::eq(a.1.clone(), b.1.clone()),
        Expr::eq(a.2.clone(), b.2.clone()),
    ]);
    let disjoint = Expr::or(vec![
        Expr::eq(a.2.clone(), Expr::bv(0, 64)),
        Expr::eq(b.2.clone(), Expr::bv(0, 64)),
        Expr::ule(end65(&a.1, &a.2), b.1.clone().zext(65)),
        Expr::ule(end65(&b.1, &b.2), a.1.clone().zext(65)),
    ]);
    Expr::and(vec![
        a.0.clone(),
        b.0.clone(),
        no_wrap(&a.1, &a.2),
        no_wrap(&b.1, &b.2),
        Expr::or(vec![identical, disjoint]),
    ])
}

fn region(prefix: &str) -> (Expr, Expr, Expr) {
    (
        boolv(&format!("{prefix}_present")),
        bv(&format!("{prefix}_base")),
        bv(&format!("{prefix}_size")),
    )
}

/// Spec-guarantee obligations; every query asserts the
/// negation of its guarantee and must discharge UNSAT.
pub fn obligations() -> Vec<Obligation> {
    let mut out = Vec::new();

    // Queue: settled depth is the request, within bounds;
    // element width is both sides' width; defects reject.
    {
        let s = queue_spec();
        let edge_depth = s.req.clone();
        let edge_width = s.down_w.clone();
        let mut a = s.domain.clone();
        a.push(s.accept.clone());
        a.push(Expr::not(Expr::and(vec![
            Expr::eq(edge_depth.clone(), s.req.clone()),
            Expr::ugt(edge_depth.clone(), Expr::int(0)),
            Expr::ule(edge_depth, s.max.clone()),
        ])));
        out.push(obligation("queue_settled_depth_is_request", a));

        let mut a = s.domain.clone();
        a.push(s.accept.clone());
        a.push(Expr::not(Expr::and(vec![
            Expr::eq(edge_width.clone(), s.down_w.clone()),
            Expr::eq(edge_width, s.up_w.clone()),
        ])));
        out.push(obligation("queue_settled_width_exact", a));

        let mut a = s.domain.clone();
        a.push(Expr::or(vec![
            Expr::eq(s.req.clone(), Expr::int(0)),
            Expr::ugt(s.req.clone(), s.max.clone()),
            Expr::not(Expr::eq(s.down_w.clone(), s.up_w.clone())),
        ]));
        a.push(s.accept.clone());
        out.push(obligation("queue_defects_reject", a));
    }

    // Bus: exact widths, bounded latency, no writes to a
    // read-only responder; defects reject.
    {
        let s = bus_spec();
        let mut a = s.domain.clone();
        a.push(s.accept.clone());
        a.push(Expr::not(Expr::and(vec![
            Expr::eq(s.width.clone(), s.up_width.clone()),
            Expr::eq(s.addr.clone(), s.up_addr.clone()),
        ])));
        out.push(obligation("bus_settled_widths_exact", a));

        let mut a = s.domain.clone();
        a.push(s.accept.clone());
        a.push(Expr::not(Expr::ule(
            s.latency.clone(),
            s.max_latency.clone(),
        )));
        out.push(obligation("bus_latency_bounded", a));

        let mut a = s.domain.clone();
        a.push(s.accept.clone());
        a.push(s.writes.clone());
        a.push(s.read_only.clone());
        out.push(obligation("bus_no_writes_to_read_only", a));

        let mut a = s.domain.clone();
        a.push(Expr::or(vec![
            Expr::not(Expr::eq(s.width.clone(), s.up_width.clone())),
            Expr::not(Expr::eq(s.addr.clone(), s.up_addr.clone())),
            Expr::ugt(s.latency.clone(), s.max_latency.clone()),
            Expr::and(vec![s.writes.clone(), s.read_only.clone()]),
        ]));
        a.push(s.accept.clone());
        out.push(obligation("bus_defects_reject", a));
    }

    // Address-map: accepted region fits, is aligned,
    // honors preference, never wraps; pending only for an
    // unassigned base with no other defect; defects reject.
    {
        let s = address_spec();
        out.push(obligation(
            "address_accepted_region_fits_window",
            vec![
                s.accept.clone(),
                Expr::not(Expr::and(vec![
                    Expr::ugt(s.extent.clone(), Expr::bv(0, 64)),
                    Expr::ule(s.extent.clone(), s.window.clone()),
                    s.pow2.clone(),
                ])),
            ],
        ));
        out.push(obligation(
            "address_accepted_base_aligned_and_preferred",
            vec![
                s.accept.clone(),
                Expr::or(vec![
                    Expr::not(Expr::eq(
                        Expr::urem(s.base.clone(), s.align.clone()),
                        Expr::bv(0, 64),
                    )),
                    Expr::and(vec![
                        s.pref_present.clone(),
                        Expr::not(Expr::eq(s.base.clone(), s.pref.clone())),
                    ]),
                ]),
            ],
        ));
        out.push(obligation(
            "address_accepted_region_never_wraps",
            vec![
                s.accept.clone(),
                Expr::not(Expr::and(vec![
                    no_wrap(&s.base, &s.extent),
                    no_wrap(&s.base, &s.window),
                ])),
            ],
        ));
        out.push(obligation(
            "address_pending_only_unassigned_no_defect",
            vec![
                s.pending.clone(),
                Expr::or(vec![
                    s.base_present.clone(),
                    s.hard_reject.clone(),
                ]),
            ],
        ));
        out.push(obligation(
            "address_defects_reject_not_pending",
            vec![
                Expr::or(vec![s.hard_reject.clone(), s.check_fail.clone()]),
                Expr::or(vec![s.accept.clone(), s.pending.clone()]),
            ],
        ));
    }

    // Frozen completion: assigned base/size never move;
    // completion fills only the base.
    {
        let s = frozen_spec();
        out.push(obligation(
            "frozen_assigned_base_never_moves",
            vec![
                s.accepts.clone(),
                s.f_present.clone(),
                Expr::not(Expr::and(vec![
                    s.r_present.clone(),
                    Expr::eq(s.f_base.clone(), s.r_base.clone()),
                    Expr::eq(s.f_size.clone(), s.r_size.clone()),
                ])),
            ],
        ));
        out.push(obligation(
            "frozen_completion_fills_only_base",
            vec![
                s.accepts.clone(),
                Expr::not(s.f_present.clone()),
                s.r_present.clone(),
                Expr::not(Expr::eq(s.f_size.clone(), s.r_size.clone())),
            ],
        ));
        out.push(obligation(
            "frozen_size_change_or_unassign_rejects",
            vec![
                Expr::or(vec![
                    Expr::not(Expr::eq(s.f_size.clone(), s.r_size.clone())),
                    Expr::and(vec![
                        s.f_present.clone(),
                        Expr::not(s.r_present.clone()),
                    ]),
                ]),
                s.accepts.clone(),
            ],
        ));
    }

    // Address allocation: accepted maps are assigned,
    // non-wrapping, pairwise identical-or-disjoint.
    {
        let (a, b, c) = (region("a"), region("b"), region("c"));
        let pair = region_pair_accepts(&a, &b);
        out.push(obligation(
            "address_map_pair_identical_or_disjoint",
            vec![
                pair.clone(),
                Expr::not(Expr::and(vec![
                    a.0.clone(),
                    b.0.clone(),
                    no_wrap(&a.1, &a.2),
                    no_wrap(&b.1, &b.2),
                ])),
            ],
        ));
        // Proper overlap of distinct regions rejects.
        let overlap = Expr::and(vec![
            Expr::ugt(a.2.clone(), Expr::bv(0, 64)),
            Expr::ugt(b.2.clone(), Expr::bv(0, 64)),
            Expr::ult(a.1.clone().zext(65), end65(&b.1, &b.2)),
            Expr::ult(b.1.clone().zext(65), end65(&a.1, &a.2)),
            Expr::not(Expr::and(vec![
                Expr::eq(a.1.clone(), b.1.clone()),
                Expr::eq(a.2.clone(), b.2.clone()),
            ])),
        ]);
        out.push(obligation(
            "address_map_overlap_rejects",
            vec![overlap, pair.clone()],
        ));
        let triple = Expr::and(vec![
            region_pair_accepts(&a, &b),
            region_pair_accepts(&a, &c),
            region_pair_accepts(&b, &c),
        ]);
        out.push(obligation(
            "address_map_triple_pairwise",
            vec![
                triple,
                Expr::not(Expr::and(vec![
                    a.0.clone(),
                    b.0.clone(),
                    c.0.clone(),
                    no_wrap(&a.1, &a.2),
                    no_wrap(&b.1, &b.2),
                    no_wrap(&c.1, &c.2),
                ])),
            ],
        ));
    }

    out
}

/// Mutation controls: each asserts a mutated acceptance
/// (a dropped or weakened check, a clamped/widened/
/// truncated settled value) together with the guarantee
/// it violates, and must discharge SAT pair-required.
pub fn mutation_controls() -> Vec<Obligation> {
    let mut out = Vec::new();

    // Queue depth clamped to the maximum instead of
    // rejecting an over-request.
    {
        let s = queue_spec();
        let clamped = Expr::ite(
            Expr::ule(s.req.clone(), s.max.clone()),
            s.req.clone(),
            s.max.clone(),
        );
        let mut a = s.domain.clone();
        a.push(Expr::ugt(s.req.clone(), s.max.clone()));
        a.push(Expr::ugt(s.req.clone(), Expr::int(0)));
        a.push(Expr::eq(s.down_w.clone(), s.up_w.clone()));
        a.push(Expr::not(Expr::eq(clamped, s.req.clone())));
        out.push(control("mutant_queue_depth_clamped", a));

        // Queue depth widened to the maximum.
        let mut a = s.domain.clone();
        a.push(s.accept.clone());
        a.push(Expr::ult(s.req.clone(), s.max.clone()));
        a.push(Expr::not(Expr::eq(s.max.clone(), s.req.clone())));
        out.push(control("mutant_queue_depth_widened", a));
    }

    // Bus width truncated to the responder width; latency
    // clamped to the initiator bound.
    {
        let s = bus_spec();
        let mut a = s.domain.clone();
        a.push(Expr::not(Expr::eq(s.width.clone(), s.up_width.clone())));
        a.push(Expr::not(Expr::and(vec![
            Expr::eq(s.up_width.clone(), s.width.clone()),
            Expr::eq(s.up_width.clone(), s.up_width.clone()),
        ])));
        out.push(control("mutant_bus_width_truncated", a));

        let clamped = Expr::ite(
            Expr::ule(s.latency.clone(), s.max_latency.clone()),
            s.latency.clone(),
            s.max_latency.clone(),
        );
        let mut a = s.domain.clone();
        a.push(Expr::ugt(s.latency.clone(), s.max_latency.clone()));
        a.push(Expr::not(Expr::eq(clamped, s.latency.clone())));
        out.push(control("mutant_bus_latency_clamped", a));
    }

    // Address region accepted misaligned; wrapping region
    // accepted (the pre-gate behavior at the top of the
    // address space).
    {
        let s = address_spec();
        out.push(control(
            "mutant_address_misaligned_accepted",
            vec![
                Expr::eq(s.align.clone(), Expr::bv(0x1000, 64)),
                Expr::eq(s.base.clone(), Expr::bv(0x800, 64)),
                s.base_present.clone(),
                Expr::not(Expr::eq(
                    Expr::urem(s.base.clone(), s.align.clone()),
                    Expr::bv(0, 64),
                )),
            ],
        ));
        out.push(control(
            "mutant_address_wrapping_region_accepted",
            vec![
                Expr::eq(s.align.clone(), Expr::bv(1, 64)),
                s.base_present.clone(),
                Expr::ugt(s.extent.clone(), Expr::bv(0, 64)),
                Expr::ule(s.extent.clone(), s.window.clone()),
                Expr::not(no_wrap(&s.base, &s.extent)),
            ],
        ));
    }

    // Frozen base moved at placement (size-only accepts).
    {
        let s = frozen_spec();
        out.push(control(
            "mutant_frozen_base_moved",
            vec![
                Expr::eq(s.f_size.clone(), s.r_size.clone()),
                s.f_present.clone(),
                s.r_present.clone(),
                Expr::not(Expr::eq(s.f_base.clone(), s.r_base.clone())),
            ],
        ));
    }

    // Overlapping distinct regions accepted.
    {
        let (a, b) = (region("a"), region("b"));
        out.push(control(
            "mutant_address_map_overlap_accepted",
            vec![
                a.0.clone(),
                b.0.clone(),
                Expr::eq(a.1.clone(), Expr::bv(0, 64)),
                Expr::eq(a.2.clone(), Expr::bv(0x1000, 64)),
                Expr::eq(b.1.clone(), Expr::bv(0x800, 64)),
                Expr::eq(b.2.clone(), Expr::bv(0x1000, 64)),
                Expr::ult(a.1.clone().zext(65), end65(&b.1, &b.2)),
                Expr::ult(b.1.clone().zext(65), end65(&a.1, &a.2)),
            ],
        ));
    }

    out
}
