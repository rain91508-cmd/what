//! Stdlib protocols (P3): queue, bus, and address-map allocation
//! over the `#[cl_interface]` contracts declared in `ratchet-stdlib`
//! (`QueueIfc`, `BusIfc`, `AddressMapIfc`). The contract is the
//! single boundary definition (Q2); each protocol adds parameter
//! negotiation over the same boundary. Protocols live here, not in
//! `ratchet-stdlib`: stdlib components must not depend on the
//! composition layer, and the contract name is the only link
//! negotiation needs — `bind_contract` wiring in the elaborate /
//! bind closures checks the real contract at elaboration.
//!
//! Direction convention (all three): the outward node is the
//! initiator/grantor side supplying `Down`; the inward node is the
//! responder/requester side supplying `Up`.

use crate::{Check, ComposeResult, Protocol};

/// Queue protocol over `QueueIfc`: producer (outward) requests a
/// depth and element width; queue (inward) states its maximum depth
/// and element width. Settled depth is the request — never widened
/// to the maximum, never silently clamped.
pub struct QueueProtocol;

#[derive(Clone, Debug, PartialEq)]
pub struct QueueDown {
    pub depth_req: usize,
    pub elem_width: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueueUp {
    pub max_depth: usize,
    pub elem_width: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueueEdge {
    pub depth: usize,
    pub elem_width: usize,
}

impl Protocol for QueueProtocol {
    const CONTRACT: &'static str = "QueueIfc";
    type Down = QueueDown;
    type Up = QueueUp;
    type Edge = QueueEdge;
    fn negotiate(down: &QueueDown, up: &QueueUp, check: &mut Check) -> ComposeResult<QueueEdge> {
        check.check(
            down.elem_width == up.elem_width,
            format!(
                "queue element width mismatch: producer {} vs queue {}",
                down.elem_width, up.elem_width
            ),
        );
        if down.depth_req == 0 {
            return Err("queue depth_req must be positive".to_string());
        }
        if down.depth_req > up.max_depth {
            return Err(format!(
                "queue depth_req {} exceeds max_depth {}",
                down.depth_req, up.max_depth
            ));
        }
        Ok(QueueEdge { depth: down.depth_req, elem_width: down.elem_width })
    }
}

/// Bus protocol over `BusIfc`: initiator (outward) states data /
/// address widths and the maximum responder latency it tolerates;
/// responder (inward) states its widths, actual latency, and
/// read-only-ness. Widths must match exactly — no silent truncation
/// or zero-extension is negotiated here; a width-converting bridge
/// is a generator with two bus nodes, not a protocol fudge.
pub struct BusProtocol;

#[derive(Clone, Debug, PartialEq)]
pub struct BusDown {
    pub width: usize,
    pub addr_width: usize,
    pub max_latency: usize,
    /// Initiator issues writes on this port.
    pub writes: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BusUp {
    pub width: usize,
    pub addr_width: usize,
    pub latency: usize,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BusEdge {
    pub width: usize,
    pub addr_width: usize,
    pub latency: usize,
    pub read_only: bool,
}

impl Protocol for BusProtocol {
    const CONTRACT: &'static str = "BusIfc";
    type Down = BusDown;
    type Up = BusUp;
    type Edge = BusEdge;
    fn negotiate(down: &BusDown, up: &BusUp, check: &mut Check) -> ComposeResult<BusEdge> {
        check.check(
            down.width == up.width,
            format!("bus width mismatch: initiator {} vs responder {}", down.width, up.width),
        );
        check.check(
            down.addr_width == up.addr_width,
            format!(
                "bus addr_width mismatch: initiator {} vs responder {}",
                down.addr_width, up.addr_width
            ),
        );
        if up.latency > down.max_latency {
            return Err(format!(
                "bus latency {} exceeds initiator max_latency {}",
                up.latency, down.max_latency
            ));
        }
        if down.writes && up.read_only {
            return Err("bus initiator writes but responder is read-only".to_string());
        }
        Ok(BusEdge {
            width: down.width,
            addr_width: down.addr_width,
            latency: up.latency,
            read_only: up.read_only,
        })
    }
}

/// Address-map allocation protocol over `AddressMapIfc`: allocator
/// (outward) grants a window — `base` may be unassigned (`None`)
/// only at a boundary, where it records a pending check; device
/// (inward) requests an extent with alignment and an optional
/// preferred base. Settled edge is the assigned region.
///
/// Base assignment is the pending-boundary resolution case: a
/// device frozen with `base: None` pending (its interior consumes
/// only the extent — decode lives in the interconnect, as with
/// real peripherals that do not know their own base) completes at
/// placement when the parent allocator assigns a base, via
/// [`Protocol::frozen_edge_accepts`]. Cross-device overlap cannot
/// be seen by one bind; the allocator generator checks it over all
/// settled edges with [`check_address_map`] in parameter assembly.
pub struct AddressMapProtocol;

#[derive(Clone, Debug, PartialEq)]
pub struct AddressDown {
    /// Granted base; `None` = not yet assigned (boundary pending).
    pub base: Option<u64>,
    /// Granted window size in bytes.
    pub window: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AddressUp {
    /// Requested extent in bytes.
    pub extent: u64,
    /// Required base alignment in bytes (power of two).
    pub align: u64,
    /// Device-fixed base (e.g. a boot ROM), if any.
    pub preferred_base: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AddressEdge {
    pub base: Option<u64>,
    pub size: u64,
}

impl Protocol for AddressMapProtocol {
    const CONTRACT: &'static str = "AddressMapIfc";
    type Down = AddressDown;
    type Up = AddressUp;
    type Edge = AddressEdge;
    fn negotiate(
        down: &AddressDown,
        up: &AddressUp,
        check: &mut Check,
    ) -> ComposeResult<AddressEdge> {
        if up.extent == 0 {
            return Err("address extent must be positive".to_string());
        }
        if up.align == 0 || !up.align.is_power_of_two() {
            return Err(format!("address align {} is not a power of two", up.align));
        }
        if up.extent > down.window {
            return Err(format!(
                "address extent {:#x} exceeds granted window {:#x}",
                up.extent, down.window
            ));
        }
        if let Some(base) = down.base {
            // A granted window wrapping the address space is
            // not a window: the settled region would alias
            // low addresses (found by the composition formal
            // gate; region end == 2^64 stays legal).
            if base as u128 + down.window as u128 > (1u128 << 64) {
                return Err(format!(
                    "address base {base:#x} + window {:#x} wraps the address space",
                    down.window
                ));
            }
        }
        match down.base {
            None => check.pending("address base not yet assigned"),
            Some(base) => {
                check.check(
                    base % up.align == 0,
                    format!("address base {base:#x} not aligned to {:#x}", up.align),
                );
                if let Some(pref) = up.preferred_base {
                    check.check(
                        base == pref,
                        format!(
                            "address base {base:#x} != device preferred base {pref:#x}"
                        ),
                    );
                }
            }
        }
        Ok(AddressEdge { base: down.base, size: up.extent })
    }
    /// A frozen edge whose base was pending completes when the
    /// parent assigns one; size must not change, and an assigned
    /// frozen base must not move.
    fn frozen_edge_accepts(frozen: &AddressEdge, resettled: &AddressEdge) -> bool {
        frozen.size == resettled.size
            && match (frozen.base, resettled.base) {
                (None, Some(_)) => true,
                (a, b) => a == b,
            }
    }
}

/// Cross-device allocation check for the allocator generator's
/// parameter assembly: every region assigned, no two regions
/// overlap. Errors name both devices and both regions. Regions
/// with identical (base, size) — an allocation broadcast to a
/// second consumer such as the interconnect decoder — are the
/// same allocation, not a conflict; pass each allocation once if
/// that distinction matters.
pub fn check_address_map(regions: &[(&str, &AddressEdge)]) -> ComposeResult<()> {
    // Ends in u128: a region ending exactly at 2^64 is
    // legal, a region wrapping past it is a named error,
    // and overlap arithmetic never wraps (composition
    // formal gate).
    let end = |e: &AddressEdge| e.base.map(|b| b as u128 + e.size as u128);
    for (name, e) in regions {
        match end(e) {
            None => {
                return Err(format!(
                    "address map: device '{name}' has no assigned base"
                ));
            }
            Some(end) if end > (1u128 << 64) => {
                return Err(format!(
                    "address map: device '{name}' region [{:#x}, {end:#x}) wraps the address space",
                    e.base.unwrap()
                ));
            }
            _ => {}
        }
    }
    for i in 0..regions.len() {
        for j in i + 1..regions.len() {
            let (an, a) = regions[i];
            let (bn, b) = regions[j];
            if a == b || a.size == 0 || b.size == 0 {
                continue;
            }
            let (ab, bb) = (a.base.unwrap() as u128, b.base.unwrap() as u128);
            if ab < end(b).unwrap() && bb < end(a).unwrap() {
                return Err(format!(
                    "address map conflict: '{an}' [{ab:#x}, {:#x}) overlaps '{bn}' [{bb:#x}, {:#x})",
                    end(a).unwrap(),
                    end(b).unwrap()
                ));
            }
        }
    }
    Ok(())
}
