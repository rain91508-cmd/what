//! API/impl split (§3): named interface contracts.
//!
//! `#[cl_interface]` on a trait declares the contract: method
//! signatures plus a per-method summary bound (ruled Q2 — bounds are
//! per method, over the derived summary parts, not a footprint
//! class). A component declares `#[cl_component(implements = Ifc<T>)]`;
//! the macro generates the trait-impl shim (signatures rustc-checked)
//! and registration records the contract list, so elaboration checks
//! every interface method's derived summary against its bound —
//! whether or not any caller is bound through the contract.
//! `ContractCaller<IfcMethod<T>>` is the contract-typed caller field
//! (ruled Q3, additive: signature `Caller<A, R>` is unchanged);
//! `bind_contract` checks the bound at bind time and elaboration
//! re-checks against the registered method summary.
//!
//! Selection is elaboration-time only (ruled Q1): cfg in `construct`
//! picks the impl component; the elaborated design contains exactly
//! the chosen impl. Post-elaboration (InstanceChoice-style) selection
//! is rejected — it would break topology-is-config.

use crate::summary::{Summary, Vis};
use crate::{Caller, ClOpt, CompHandle, MethodRef};
use std::marker::PhantomData;

/// Per-method summary bound: maximum count of each derived-summary
/// part the impl method may have, plus the strongest visibility
/// class it may declare. `None` = unbounded for that part. Counts
/// are over syntactic summary entries (may-set: a method that sets
/// slot A or slot B counts 2 set-writes), matching §4 derivation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MethodBound {
    /// Strongest vis allowed: `Some(Pipe)` rejects a bypass impl
    /// (bypass is the stronger same-cycle visibility); `Some(Bypass)`
    /// and `None` allow either.
    pub vis: Option<Vis>,
    pub max_sets: Option<usize>,
    pub max_consumes: Option<usize>,
    pub max_payload_writes: Option<usize>,
    pub max_valid_tests: Option<usize>,
    pub max_peeks: Option<usize>,
    pub max_consumed_tests: Option<usize>,
    pub max_control_tests: Option<usize>,
    pub max_batch_pushes: Option<usize>,
    pub max_gets: Option<usize>,
    pub max_takes: Option<usize>,
    pub max_field_reads: Option<usize>,
    pub max_field_writes: Option<usize>,
    pub max_calls: Option<usize>,
    /// Total read parts (valid+peek+consumed+control+gets+field reads).
    pub max_reads: Option<usize>,
    /// Total write parts (sets+consumes+payload+field writes).
    pub max_writes: Option<usize>,
}

/// One interface method's contract, as data: recorded at
/// registration (impl side) and at bind (caller side).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractInfo {
    pub interface: String,
    pub method: String,
    pub bound: MethodBound,
}

impl ContractInfo {
    pub fn new(interface: &str, method: &str, bound: MethodBound) -> Self {
        ContractInfo {
            interface: interface.to_string(),
            method: method.to_string(),
            bound,
        }
    }
}

/// Marker trait for one interface method, implemented by the
/// macro-generated marker type (`QueueIfcEnq<T>`, aliased
/// `queue_ifc::Enq<T>`). Carries the signature types and the bound.
pub trait MethodContract {
    type Arg;
    type Ret;
    const INTERFACE: &'static str;
    const METHOD: &'static str;
    fn bound() -> MethodBound;
    fn info() -> ContractInfo {
        ContractInfo::new(Self::INTERFACE, Self::METHOD, Self::bound())
    }
}

/// Check an impl method's derived summary (+ declared vis) against
/// its contract bound. `display` names the impl method
/// (`SyncQueueCL.enq`). Error names the interface, the part, and
/// both numbers — the refinement failure is never silent.
pub fn check_contract(
    info: &ContractInfo,
    display: &str,
    summary: &Summary,
    vis: Option<Vis>,
) -> Result<(), String> {
    let b = &info.bound;
    if b.vis == Some(Vis::Pipe) && vis == Some(Vis::Bypass) {
        return Err(format!(
            "bind: {display} summary exceeds {} contract (vis=bypass, contract allows pipe) (§3 API/impl)",
            info.interface
        ));
    }
    let reads = summary.valid_tests.len()
        + summary.peeks.len()
        + summary.consumed_tests.len()
        + summary.control_tests.len()
        + summary.gets.len()
        + summary.field_reads.len();
    let writes = summary.set_writes.len()
        + summary.consume_writes.len()
        + summary.payload_writes.len()
        + summary.field_writes.len();
    let parts: [(&str, usize, Option<usize>); 14] = [
        ("set-writes", summary.set_writes.len(), b.max_sets),
        ("consume-writes", summary.consume_writes.len(), b.max_consumes),
        ("payload-writes", summary.payload_writes.len(), b.max_payload_writes),
        ("valid-tests", summary.valid_tests.len(), b.max_valid_tests),
        ("peeks", summary.peeks.len(), b.max_peeks),
        ("consumed-tests", summary.consumed_tests.len(), b.max_consumed_tests),
        ("control-tests", summary.control_tests.len(), b.max_control_tests),
        ("batch-pushes", summary.batch_pushes.len(), b.max_batch_pushes),
        ("gets", summary.gets.len(), b.max_gets),
        ("takes", summary.takes.len(), b.max_takes),
        ("field-reads", summary.field_reads.len(), b.max_field_reads),
        ("field-writes", summary.field_writes.len(), b.max_field_writes),
        ("calls", summary.calls.len(), b.max_calls),
        ("reads", reads, b.max_reads),
    ];
    for (what, got, max) in parts {
        if let Some(max) = max {
            if got > max {
                return Err(format!(
                    "bind: {display} summary exceeds {}.{} contract ({what}={got}, contract allows {max}) (§3 API/impl)",
                    info.interface, info.method
                ));
            }
        }
    }
    if let Some(max) = b.max_writes {
        if writes > max {
            return Err(format!(
                "bind: {display} summary exceeds {}.{} contract (writes={writes}, contract allows {max}) (§3 API/impl)",
                info.interface, info.method
            ));
        }
    }
    Ok(())
}

/// Contract-typed caller field (ruled Q3): `#[caller] enq:
/// ContractCaller<QueueIfcEnq<T>>`. Additive beside signature
/// `Caller<A, R>`; the marker fixes Arg/Ret and the summary bound,
/// so binding an impl whose method exceeds the bound is an error
/// naming the contract, not a silent schedule change.
/// Layout is the frontend canonical ABI layout: exactly the
/// inner `Caller` (16 bytes); the marker is zero-sized.
#[repr(C)]
pub struct ContractCaller<M: MethodContract> {
    #[doc(hidden)]
    pub inner: Caller<M::Arg, M::Ret>,
    marker: PhantomData<fn() -> M>,
}

impl<M: MethodContract> Clone for ContractCaller<M> {
    fn clone(&self) -> Self {
        ContractCaller { inner: self.inner.clone(), marker: PhantomData }
    }
}

impl<M: MethodContract> ContractCaller<M> {
    pub fn unbound() -> Self {
        ContractCaller { inner: Caller::unbound(), marker: PhantomData }
    }
    pub fn is_bound(&self) -> bool {
        self.inner.is_bound()
    }
    pub fn rdy(&self) -> bool {
        self.inner.rdy()
    }
    pub fn call(&self, args: M::Arg) -> M::Ret {
        self.inner.call(args)
    }
    pub fn try_call(&self, args: M::Arg) -> Option<M::Ret> {
        self.inner.try_call(args)
    }
    pub fn try_call_canon(&self, args: M::Arg) -> ClOpt<M::Ret> {
        self.try_call(args).into()
    }
    pub fn contract() -> ContractInfo {
        M::info()
    }
}

/// Bind a contract-typed caller to an impl method. The method name
/// must be the contract method and its derived summary must refine
/// the per-method bound; both are checked here (named panic, like
/// other bind-time hard errors) and re-checked at elaboration
/// against the registered summary.
pub fn bind_contract<T: 'static, M: MethodContract>(
    caller: &mut ContractCaller<M>,
    comp: &CompHandle<T>,
    m: MethodRef<T, M::Arg, M::Ret>,
) where
    M::Arg: 'static,
    M::Ret: 'static,
{
    if m.name != M::METHOD {
        panic!(
            "bind: contract caller for {}.{} bound to method `{}` (contract method name must match) (§3 API/impl)",
            M::INTERFACE,
            M::METHOD,
            m.name
        );
    }
    if let Err(e) = check_contract(&M::info(), &m.name, &m.summary, m.vis) {
        panic!("{e}");
    }
    crate::sim::bind_contract_inner(&mut caller.inner, comp, m, M::info());
}
