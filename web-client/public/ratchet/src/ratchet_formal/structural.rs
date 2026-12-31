//! Structural (`∀N`) safety proofs: family length as a
//! theorem variable (2026-12-30), extended with
//! neighbour reads, aggregate reductions, and a second
//! structural dimension.
//!
//! [`crate::parametric`] proves a template for every
//! *value* of a scalar parameter (capacity, threshold).
//! It named the boundary this module crosses: a
//! parameter that changes the *shape* of the system --
//! a family length that unrolls slots / lanes / entries
//! into the state census -- was encoder specialization,
//! proved one instantiation at a time (4 lanes, then 8,
//! then 16, no theorem about the family).
//!
//! A [`StructuralSystem`] is a replicated-cell family:
//! a structural size parameter `N` (an `Int` length,
//! `N >= 0` by definition, further restricted by a
//! domain predicate), an optional second structural
//! size `M` (a grid of `N` rows by `M` columns, second
//! index `j`), optional scalar value parameters,
//! shared scalar state and inputs (control), per-cell
//! family inputs, and per-cell state fields. Cell
//! templates (`init`, `next`, legality constraints,
//! invariant, bad) are ordinary expressions over the
//! cell indices `i` (and `j` in two dimensions), the
//! sizes, the parameters, the shared scalar
//! state/inputs, and the cell's own field and
//! family-input values. A cell may also read its
//! immediate neighbours -- `<field>@prev` /
//! `<field>@next` along `i`, `<field>@left` /
//! `<field>@right` along `j` in two dimensions, for
//! fields and (outside the invariant) family inputs --
//! with clamped boundary semantics: an edge cell reads
//! itself (`@prev` at `i = 0` is the cell's own value,
//! `@next` at `i = N - 1` likewise, `@left` / `@right`
//! similarly). Scalar and cell templates may read
//! aggregate reductions over the whole family:
//! `__agg_sum_<field>` (Int field), `__agg_count_<field>`,
//! `__agg_any_<field>`, and `__agg_all_<field>` (Bool
//! field). One induction then proves safety for
//! *every* family size in the domain at once:
//!
//! - `domain`: the domain (with both sizes `>= 0`) is
//!   satisfiable. An empty domain reports
//!   `VacuousDomain`, never a vacuous proof.
//! - `base`: scalar init and every cell's init imply
//!   the scalar invariant and every cell's invariant.
//! - `safety`: invariant (scalar + every cell) and a
//!   legal tick imply neither scalar bad nor any
//!   cell's bad.
//! - `step`: invariant, a legal tick, and no bad imply
//!   the invariant at the next boundary, for the
//!   scalar state and every cell.
//!
//! Encoding. Index-independent cells (no template
//! reads `i`, `j`, a neighbour, or an aggregate -- the
//! replicated-lane common case) discharge
//! quantifier-free at a distinguished witness cell: a
//! family violation restricts to that cell, and a
//! witness-cell violation extends to a constant family
//! (a cell violation needs both sizes `>= 1`), so the
//! ground encoding is equisatisfiable with the
//! quantified one. Otherwise the family encodes as
//! SMT-LIB arrays indexed by `Int` -- nested
//! `(Array Int (Array Int T))` in two dimensions --
//! with per-cell statements quantified over the index
//! ranges, neighbour reads as selects at the clamped
//! index term, and negations stated at a distinguished
//! witness cell (`__w`, `__w2`) with probe variables
//! for the witness cell, its neighbour values, and the
//! aggregate values, so a SAT leg names the sizes, the
//! parameters, the witness cell, and those values.
//! Ground instances of the per-cell statements at the
//! witness cell and its neighbour positions ride along
//! (logical consequences of the quantifiers; they
//! change no verdict and give incomplete engines the
//! instances the negation talks about).
//!
//! Aggregates. `any` / `all` encode exactly as the
//! quantified exists / forall over the index ranges
//! (empty family: `any` false, `all` true). `sum` /
//! `count` do not encode by recursive definition
//! (measured: both engines time out on `count <= N`
//! through `define-fun-rec`); they are uninterpreted
//! functions of the family array and the size(s),
//! constrained only by generated lemma asserts that
//! are theorems of the intended reduction: count
//! bounds, zero / full, subset monotonicity; sum
//! zero-array, conditional upper / lower bounds
//! (`forall` cell `<= hi` implies `sum <= N * hi`, and
//! dually; instances at the bound terms the templates
//! mention ride along for instantiation), pointwise-
//! equal arrays give equal sums, and delta bounds.
//! The cross-array lemmas (subset / equal / delta)
//! ride as instances between the family arrays at
//! adjacent ticks, not in forall-array form: measured,
//! the forall-array forms make both engines report
//! Unknown on minimal aggregate SAT legs.
//! Every lemma is valid, so a `Proven` verdict is
//! sound; the abstraction is incomplete, so a SAT leg
//! whose witness depends on abstract aggregate values
//! is never reported `NotProven` on the abstract model
//! alone (see the concrete-instance confirmation
//! below) -- it reports `Unknown`, named.
//!
//! Witnesses. A SAT leg's witness is replayed
//! concretely against the templates (neighbour and
//! aggregate probe values included) before
//! `NotProven` is reported; it is an induction
//! witness, not a reachable counterexample (a weak
//! invariant fails on a family state no instantiation
//! reaches). Quantified-array SAT legs are where
//! engines are incomplete (measured: cvc5 reports
//! Unknown on neighbour / index-dependent SAT legs
//! that z3 decides), and abstract aggregate witnesses
//! may not correspond to any concrete family, so a
//! SAT leg that is not pair-confirmed, or whose replay
//! fails, or that reads `sum` / `count` aggregates, is
//! confirmed concretely before any `NotProven`: the
//! leg is re-discharged pair-required on the concrete
//! instantiation at the model's sizes and parameters
//! (aggregates expanded exactly there), and only a
//! pair-confirmed concrete SAT -- which restricts the
//! leg to a real instance in the domain, so the leg
//! genuinely fails -- reports `NotProven`, with the
//! witness rebuilt from the concrete model. Otherwise
//! the verdict is `Unknown`, named. Solver Unknowns
//! report `Unknown`, never a proof. Discharge is
//! pair-required by default through the same solver
//! configuration / capability gate / proof cache as
//! every other formal query; quantified queries are
//! quantified array theory (`ALL`), and an engine
//! without that capability is refused by name at the
//! gate.
//!
//! [`check_structural_bmc`] is the bounded companion:
//! unroll `depth` ticks of the family and ask for a
//! bad tick (scalar, or one cell) at any size in the
//! domain. UNSAT is `NoBadWithinBound` (bounded, not
//! unbounded safety); SAT returns a replayed
//! counterexample naming the sizes and the bad cell,
//! with the same concrete-instance confirmation when
//! the abstract leg is not pair-confirmed or reads
//! `sum` / `count` aggregates.
//!
//! [`StructuralSystem::instantiate`] expands concrete
//! sizes into an ordinary transition system (per-cell
//! state `field[i]` / `field[i,j]`, per-cell inputs
//! likewise, neighbour reads substituted at the
//! clamped concrete neighbour, aggregates expanded to
//! the concrete reduction over the instantiated cells
//! -- empty family: sum / count 0, any false, all
//! true), and
//! [`StructuralSystem::instantiated_property`] expands
//! the invariant/bad pair with it, so a structural
//! theorem differential-checks against its instances
//! and each instance keeps every existing discharge
//! route.
//!
//! Boundaries, named rather than silent: neighbour
//! reads reach offset 1 along an axis only -- a wider
//! offset, a diagonal neighbour, or a neighbour read
//! in `init` / domain / scalar scope refuses by name.
//! Aggregates reduce family *fields* only, in scalar
//! next / constraints / bad / invariant and cell next /
//! constraints / bad / invariant; an aggregate over
//! family inputs, of an unknown field, or at the wrong
//! field sort refuses by name, as do aggregates in
//! `init` / domain. There are at most two structural
//! dimensions; `j` without a second dimension and
//! `@left` / `@right` in one dimension refuse by name.
//! A bit *width* that changes a sort remains encoder
//! specialization, proved per instantiation -- this
//! module makes family *shape* structural, not width.
//! Quantifiers, spec applications, and datatype
//! applications in templates refuse by name. Expansion
//! (`instantiate`) caps the cell count at 1024; the
//! proof itself has no size cap, and the
//! concrete-instance witness confirmation caps the
//! model's own size at 256 cells, then searches small
//! instances (an abstract model may name a huge family
//! for a one-cell failure); unconfirmed, it reports
//! `Unknown`, named, rather than a guessed verdict.

use crate::smt::{smt_name, Expr, SolverResult, Sort};
use crate::solver::{AgreementPolicy, QueryNeeds, SolverConfig};
use crate::ts::{TransitionSystem, Var};
use std::collections::{BTreeMap, BTreeSet};

/// The cell-index variable name in cell templates.
pub const STRUCTURAL_INDEX: &str = "i";

/// The second-dimension cell-index variable name in
/// cell templates (only in scope when the system
/// declares a second structural size).
pub const STRUCTURAL_INDEX2: &str = "j";

/// Neighbour read of `field` (a family field or family
/// input) at the previous cell along `i`, clamped at
/// the edge: at `i = 0` this is the cell's own value.
/// Usable in cell next / constraints / bad, and (for
/// fields) the cell invariant.
pub fn structural_prev(field: &str, sort: Sort) -> Expr {
    Expr::var(format!("{field}@prev"), sort)
}

/// Neighbour read at the next cell along `i`, clamped
/// at `i = N - 1` to the cell's own value. See
/// [`structural_prev`].
pub fn structural_next(field: &str, sort: Sort) -> Expr {
    Expr::var(format!("{field}@next"), sort)
}

/// Neighbour read at the previous cell along `j`
/// (two-dimensional families only), clamped at
/// `j = 0`. See [`structural_prev`].
pub fn structural_left(field: &str, sort: Sort) -> Expr {
    Expr::var(format!("{field}@left"), sort)
}

/// Neighbour read at the next cell along `j`
/// (two-dimensional families only), clamped at
/// `j = M - 1`. See [`structural_prev`].
pub fn structural_right(field: &str, sort: Sort) -> Expr {
    Expr::var(format!("{field}@right"), sort)
}

/// Aggregate sum over the family of an `Int` field.
/// Usable in scalar next / constraints / bad /
/// invariant and cell next / constraints / bad /
/// invariant. Encoded by the valid-lemma abstraction
/// in the module docs: `Proven` is sound, SAT witnesses
/// need concrete-instance confirmation.
pub fn structural_sum(field: &str) -> Expr {
    Expr::var(format!("__agg_sum_{field}"), Sort::Int)
}

/// Aggregate count of the cells where a `Bool` field
/// holds. See [`structural_sum`] for the encoding.
pub fn structural_count(field: &str) -> Expr {
    Expr::var(format!("__agg_count_{field}"), Sort::Int)
}

/// Aggregate any over a `Bool` field: some cell holds
/// it (empty family: false). Encoded exactly as the
/// quantified exists over the index ranges.
pub fn structural_any(field: &str) -> Expr {
    Expr::var(format!("__agg_any_{field}"), Sort::Bool)
}

/// Aggregate all over a `Bool` field: every cell holds
/// it (empty family: true). Encoded exactly as the
/// quantified forall over the index ranges.
pub fn structural_all(field: &str) -> Expr {
    Expr::var(format!("__agg_all_{field}"), Sort::Bool)
}

/// Expansion cap for [`StructuralSystem::instantiate`].
/// The proof route has no length cap; this bounds the
/// concrete per-cell census an instantiation builds.
pub const STRUCTURAL_INSTANTIATE_CAP: u128 = 1024;

/// One per-cell state field: element sort, init
/// template (over `i`, `N`, parameters), and next
/// template (over the cell scope).
#[derive(Clone, Debug)]
pub struct FamilyField {
    pub name: String,
    pub sort: Sort,
    pub init: Expr,
    pub next: Expr,
}

/// A replicated-cell family template. Construct with
/// [`StructuralSystem::new`], which validates the
/// whole census; fields stay public for inspection,
/// and every discharge re-validates, so a
/// hand-assembled value cannot smuggle an unvalidated
/// template past a proof.
#[derive(Clone, Debug)]
pub struct StructuralSystem {
    pub name: String,
    /// Structural size parameter name (an `Int` length;
    /// the row count in two dimensions).
    pub size_param: String,
    /// Optional second structural size parameter name
    /// (an `Int` length, the column count): the family
    /// is a grid of `size_param` rows by this many
    /// columns, second index `j`. `None` is the
    /// one-dimensional family.
    pub second_size_param: Option<String>,
    /// Scalar value parameters (capacity-style values
    /// riding beside the structural length).
    pub params: Vec<Var>,
    /// Bool predicate over the size parameter(s) and
    /// `params`. Both sizes `>= 0` are asserted
    /// separately by definition.
    pub domain: Expr,
    pub scalar_state: Vec<Var>,
    /// Init per scalar state variable, over `N`/params.
    pub scalar_init: Vec<(String, Expr)>,
    /// Next per scalar state variable, over the
    /// sizes/params, scalar state, shared inputs, and
    /// aggregate reductions over the family fields.
    pub scalar_next: Vec<(String, Expr)>,
    pub shared_inputs: Vec<Var>,
    /// Per-cell inputs (one value per cell per tick).
    pub family_inputs: Vec<Var>,
    pub fields: Vec<FamilyField>,
    /// Legality constraints over the scalar tick scope.
    pub scalar_constraints: Vec<Expr>,
    /// Legality constraints over the cell scope,
    /// required of every cell on a legal tick.
    pub cell_constraints: Vec<Expr>,
    pub assumptions: Vec<String>,
}

/// The property pair: scalar + per-cell invariant and
/// bad. The family invariant is the scalar invariant
/// and every cell's invariant; bad is scalar bad or
/// any cell's bad.
#[derive(Clone, Debug)]
pub struct StructuralProperty {
    /// Over the sizes, params, scalar state, and
    /// aggregate reductions.
    pub scalar_invariant: Expr,
    /// Over `i` (and `j`), the sizes, params, scalar
    /// state, cell fields, neighbour fields, and
    /// aggregate reductions.
    pub cell_invariant: Expr,
    /// Over the sizes, params, scalar state, shared
    /// inputs, and aggregate reductions.
    pub scalar_bad: Expr,
    /// Over the cell scope (fields + family inputs).
    pub cell_bad: Expr,
}

impl StructuralProperty {
    /// The common shape: no scalar invariant/bad.
    pub fn cell_only(cell_invariant: Expr, cell_bad: Expr) -> StructuralProperty {
        StructuralProperty {
            scalar_invariant: Expr::Bool(true),
            cell_invariant,
            scalar_bad: Expr::Bool(false),
            cell_bad,
        }
    }
}

/// Discharge options: solver configuration only. The
/// default is the standing z3+cvc5 pair; the
/// convenience entry points read the environment.
#[derive(Clone, Debug)]
pub struct StructuralOptions {
    pub solver: SolverConfig,
}

impl Default for StructuralOptions {
    fn default() -> Self {
        StructuralOptions {
            solver: SolverConfig::default_pair(),
        }
    }
}

/// One discharged leg (`domain` / `base` / `safety` /
/// `step` / `bmc`) with its solver results.
#[derive(Clone, Debug)]
pub struct StructuralObligation {
    pub name: &'static str,
    pub results: Vec<SolverResult>,
}

/// A concretely replayed induction witness: a family
/// length and parameters in the domain, the witness
/// cell index (`None` when the violation is scalar
/// and the family is empty), and the scalar/cell
/// values breaking `leg`. Not a reachable
/// counterexample -- see the module docs.
#[derive(Clone, Debug)]
pub struct StructuralWitness {
    pub leg: &'static str,
    pub size: i128,
    /// Second-dimension size, when the family is a grid.
    pub second_size: Option<i128>,
    pub parameters: BTreeMap<String, u128>,
    pub index: Option<i128>,
    /// Second index of the witness cell (grid families).
    pub index2: Option<i128>,
    pub scalar_state: BTreeMap<String, u128>,
    pub shared_inputs: BTreeMap<String, u128>,
    pub cell_state: BTreeMap<String, u128>,
    pub cell_inputs: BTreeMap<String, u128>,
    pub cell_next: BTreeMap<String, u128>,
    /// Neighbour field values at the witness cell,
    /// keyed `<field>@prev` etc. (the reads the
    /// templates use), at the witness tick.
    pub neighbour_state: BTreeMap<String, u128>,
    /// Neighbour family-input values, keyed likewise.
    pub neighbour_inputs: BTreeMap<String, u128>,
    /// Neighbour field values at the next boundary.
    pub neighbour_next: BTreeMap<String, u128>,
    /// Aggregate values at the witness tick, keyed
    /// `__agg_sum_<field>` etc.
    pub aggregates: BTreeMap<String, u128>,
    /// Aggregate values at the next boundary.
    pub aggregates_next: BTreeMap<String, u128>,
    pub model: BTreeMap<String, u128>,
}

impl StructuralWitness {
    pub fn summary(&self) -> String {
        let params = self
            .parameters
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        let cell = match (self.index, self.index2) {
            (Some(i), Some(j)) => format!("cell ({i}, {j})"),
            (Some(i), None) => format!("cell {i}"),
            _ => "scalar state".to_string(),
        };
        let length = match self.second_size {
            Some(m) => format!("{}x{m}", self.size),
            None => format!("{}", self.size),
        };
        format!(
            "induction witness on leg `{}` at length {length} ({params}), {cell} \
             (not a reachable counterexample)",
            self.leg
        )
    }
}

#[derive(Clone, Debug)]
pub enum StructuralVerdict {
    /// Base / safety / step discharged for every
    /// family length and parameter value in a
    /// satisfiable domain.
    Proven,
    NotProven(StructuralWitness),
    /// The domain has no length: nothing was proved,
    /// and the report says so instead of claiming a
    /// vacuous proof.
    VacuousDomain,
    /// Solver Unknown, or a SAT witness that did not
    /// replay; reason named. Never a proof.
    Unknown(String),
}

/// Structural safety result: verdict, every discharged
/// leg, and the assumptions the verdict is modulo.
#[derive(Clone, Debug)]
pub struct StructuralReport {
    pub verdict: StructuralVerdict,
    pub size_param: String,
    pub second_size_param: Option<String>,
    pub parameters: Vec<Var>,
    pub obligations: Vec<StructuralObligation>,
    pub assumptions: Vec<String>,
    pub solver_description: String,
}

impl StructuralReport {
    pub fn proven(&self) -> bool {
        matches!(self.verdict, StructuralVerdict::Proven)
    }
    pub fn summary(&self) -> String {
        let head = match &self.verdict {
            StructuralVerdict::Proven => match &self.second_size_param {
                Some(m) => format!(
                    "structural safety proven for every family size {}x{m} in domain",
                    self.size_param
                ),
                None => format!(
                    "structural safety proven for every family length {} in domain",
                    self.size_param
                ),
            },
            StructuralVerdict::NotProven(w) => {
                format!("structural safety not proven: {}", w.summary())
            }
            StructuralVerdict::VacuousDomain => format!(
                "structural domain over {} is empty: nothing proven",
                self.size_param
            ),
            StructuralVerdict::Unknown(why) => {
                format!("structural safety unknown: {why}")
            }
        };
        format!("{head}; {}", self.solver_description)
    }
}

/// A concretely replayed bounded counterexample: a
/// family size in the domain, the bad cell (`None`
/// for a scalar bad in an empty family), scalar and
/// distinguished-cell traces, and the first bad tick.
/// The distinguished cell's trace replays exactly
/// against the templates, neighbour and aggregate
/// values included; other cells are not reconstructed
/// (their values ride only through those neighbour /
/// aggregate readings).
#[derive(Clone, Debug)]
pub struct StructuralCounterexample {
    pub size: i128,
    pub second_size: Option<i128>,
    pub parameters: BTreeMap<String, u128>,
    pub index: Option<i128>,
    pub index2: Option<i128>,
    pub scalar_states: Vec<BTreeMap<String, u128>>,
    pub shared_inputs: Vec<BTreeMap<String, u128>>,
    pub cell_states: Vec<BTreeMap<String, u128>>,
    pub cell_inputs: Vec<BTreeMap<String, u128>>,
    /// Per-boundary neighbour field values at the
    /// distinguished cell, keyed `<field>@prev` etc.
    pub neighbour_states: Vec<BTreeMap<String, u128>>,
    /// Per-tick neighbour family-input values.
    pub neighbour_inputs: Vec<BTreeMap<String, u128>>,
    /// Per-boundary aggregate values, keyed
    /// `__agg_sum_<field>` etc.
    pub aggregates: Vec<BTreeMap<String, u128>>,
    pub bad_cycle: usize,
}

impl StructuralCounterexample {
    pub fn summary(&self) -> String {
        let cell = match (self.index, self.index2) {
            (Some(i), Some(j)) => format!("cell ({i}, {j})"),
            (Some(i), None) => format!("cell {i}"),
            _ => "scalar state".to_string(),
        };
        let length = match self.second_size {
            Some(m) => format!("{}x{m}", self.size),
            None => format!("{}", self.size),
        };
        format!(
            "counterexample at length {length}: bad on tick {} ({cell})",
            self.bad_cycle
        )
    }
}

#[derive(Clone, Debug)]
pub enum StructuralBmcVerdict {
    /// No bad tick within the depth, for any family
    /// length in the domain. Bounded, not unbounded
    /// safety.
    NoBadWithinBound,
    Counterexample(StructuralCounterexample),
    VacuousDomain,
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct StructuralBmcReport {
    pub verdict: StructuralBmcVerdict,
    pub depth: usize,
    pub size_param: String,
    pub second_size_param: Option<String>,
    pub parameters: Vec<Var>,
    pub obligations: Vec<StructuralObligation>,
    pub assumptions: Vec<String>,
    pub solver_description: String,
}

impl StructuralBmcReport {
    pub fn summary(&self) -> String {
        let head = match &self.verdict {
            StructuralBmcVerdict::NoBadWithinBound => format!(
                "structural BMC: no bad tick within {} ticks for any family length in domain",
                self.depth
            ),
            StructuralBmcVerdict::Counterexample(cex) => {
                format!("structural BMC {}", cex.summary())
            }
            StructuralBmcVerdict::VacuousDomain => {
                "structural BMC: domain is empty: nothing checked".to_string()
            }
            StructuralBmcVerdict::Unknown(why) => {
                format!("structural BMC unknown: {why}")
            }
        };
        format!("{head}; {}", self.solver_description)
    }
}

fn refuse(msg: String) -> String {
    format!("structural: {msg} (refused by name)")
}

fn scalar_sort(sort: Sort, what: &str) -> Result<(), String> {
    match sort {
        Sort::Bool | Sort::Int => Ok(()),
        Sort::Bv(w) if (1..=128).contains(&w) => Ok(()),
        Sort::Bv(w) => Err(refuse(format!(
            "{what} has bit width {w} outside 1..=128; a width is encoder \
             specialization, not a structural parameter here"
        ))),
        Sort::Data(name) => Err(refuse(format!(
            "{what} has datatype sort `{name}`; family fields and parameters are scalar"
        ))),
    }
}

fn collect_vars(e: &Expr, out: &mut BTreeMap<String, Sort>) -> Result<(), String> {
    match e {
        Expr::Bool(_) | Expr::Bv(..) => Ok(()),
        Expr::Var(n, s) => match out.get(n) {
            Some(prev) if prev != s => Err(refuse(format!(
                "variable `{n}` used at sorts {prev:?} and {s:?}"
            ))),
            _ => {
                out.insert(n.clone(), *s);
                Ok(())
            }
        },
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => collect_vars(a, out),
        Expr::And(v) | Expr::Or(v) => v.iter().try_for_each(|e| collect_vars(e, out)),
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => {
            collect_vars(a, out)?;
            collect_vars(b, out)
        }
        Expr::Ite(c, a, b) => {
            collect_vars(c, out)?;
            collect_vars(a, out)?;
            collect_vars(b, out)
        }
        Expr::App(name, _, _) => Err(refuse(format!(
            "spec application `{name}` in a structural template; \
             no definition environment rides on these queries"
        ))),
        Expr::DataApp(name, _, _) => Err(refuse(format!(
            "datatype application `{name}` in a structural template"
        ))),
        Expr::Forall(..) | Expr::Exists(..) => Err(refuse(
            "quantifier in a structural template; the family quantifier is \
             supplied by the discharge, templates are per-cell"
                .into(),
        )),
    }
}

/// Neighbour direction: `prev` / `next` along `i`,
/// `left` / `right` along `j`. All clamped at the edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Dir {
    Prev,
    Next,
    Left,
    Right,
}

impl Dir {
    fn name(self) -> &'static str {
        match self {
            Dir::Prev => "prev",
            Dir::Next => "next",
            Dir::Left => "left",
            Dir::Right => "right",
        }
    }
    fn along_second(self) -> bool {
        matches!(self, Dir::Left | Dir::Right)
    }
}

/// Aggregate reduction kind over a family field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AggKind {
    Sum,
    Count,
    Any,
    All,
}

impl AggKind {
    fn name(self) -> &'static str {
        match self {
            AggKind::Sum => "sum",
            AggKind::Count => "count",
            AggKind::Any => "any",
            AggKind::All => "all",
        }
    }
    /// Sort the aggregate expression itself carries.
    fn sort(self) -> Sort {
        match self {
            AggKind::Sum | AggKind::Count => Sort::Int,
            AggKind::Any | AggKind::All => Sort::Bool,
        }
    }
    /// Field sort the reduction is defined over.
    fn field_sort(self) -> Sort {
        match self {
            AggKind::Sum => Sort::Int,
            AggKind::Count | AggKind::Any | AggKind::All => Sort::Bool,
        }
    }
    /// `sum` / `count` ride the lemma abstraction;
    /// `any` / `all` encode exactly.
    fn abstracted(self) -> bool {
        matches!(self, AggKind::Sum | AggKind::Count)
    }
}

/// Parse `<base>@<dir>`; `None` when the name carries
/// no `@` or the suffix is not a neighbour direction
/// (validation refuses those by name separately).
fn parse_neighbour(name: &str) -> Option<(&str, Dir)> {
    let (base, dir) = name.rsplit_once('@')?;
    let dir = match dir {
        "prev" => Dir::Prev,
        "next" => Dir::Next,
        "left" => Dir::Left,
        "right" => Dir::Right,
        _ => return None,
    };
    Some((base, dir))
}

/// Parse `__agg_<kind>_<field>`; `None` when the name
/// is not spelled as an aggregate.
fn parse_aggregate(name: &str) -> Option<(AggKind, &str)> {
    let rest = name.strip_prefix("__agg_")?;
    for kind in [AggKind::Sum, AggKind::Count, AggKind::Any, AggKind::All] {
        if let Some(field) = rest
            .strip_prefix(kind.name())
            .and_then(|r| r.strip_prefix('_'))
        {
            return Some((kind, field));
        }
    }
    None
}

/// Which neighbour reads a template scope admits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NeighbourMode {
    None,
    /// Cell invariant: neighbour fields, not inputs
    /// (the invariant is over boundary state).
    Fields,
    FieldsAndInputs,
}

struct Census {
    params: BTreeMap<String, Sort>,
    scalar_state: BTreeMap<String, Sort>,
    shared_inputs: BTreeMap<String, Sort>,
    family_inputs: BTreeMap<String, Sort>,
    fields: BTreeMap<String, Sort>,
}

impl StructuralSystem {
    /// Validate the family census and build the system.
    pub fn new(sys: StructuralSystem) -> Result<StructuralSystem, String> {
        sys.validate()?;
        Ok(sys)
    }

    fn check_name(&self, name: &str, what: &str) -> Result<(), String> {
        if name.is_empty()
            || name == STRUCTURAL_INDEX
            || name == STRUCTURAL_INDEX2
            || name.starts_with("__")
            || name.contains('@')
            || name.contains('#')
            || name.contains('[')
            || name.contains(']')
            || name.contains('|')
            || name.chars().any(|c| c.is_whitespace())
        {
            return Err(refuse(format!(
                "{what} name `{name}` is empty, reserved (`{STRUCTURAL_INDEX}` / \
                 `{STRUCTURAL_INDEX2}` / `__` prefix), or carries a \
                 cycle/index marker"
            )));
        }
        Ok(())
    }

    fn census(&self) -> Result<Census, String> {
        self.check_name(&self.size_param, "size parameter")?;
        if let Some(second) = &self.second_size_param {
            self.check_name(second, "second size parameter")?;
        }
        if self.fields.is_empty() {
            return Err(refuse(
                "no family fields; a structural family needs at least one \
                 per-cell state field"
                    .into(),
            ));
        }
        let mut seen: BTreeMap<String, &'static str> = BTreeMap::new();
        seen.insert(self.size_param.clone(), "size parameter");
        if let Some(second) = &self.second_size_param {
            if seen
                .insert(second.clone(), "second size parameter")
                .is_some()
            {
                return Err(refuse(format!(
                    "second size parameter `{second}` collides with the size \
                     parameter of the same name"
                )));
            }
        }
        let mut take =
            |vars: &[Var], what: &'static str| -> Result<BTreeMap<String, Sort>, String> {
                let mut out = BTreeMap::new();
                for v in vars {
                    self.check_name(&v.name, what)?;
                    scalar_sort(v.sort, &format!("{what} `{}`", v.name))?;
                    if let Some(prev) = seen.insert(v.name.clone(), what) {
                        return Err(refuse(format!(
                            "{what} `{}` collides with the {prev} of the same name",
                            v.name
                        )));
                    }
                    out.insert(v.name.clone(), v.sort);
                }
                Ok(out)
            };
        let params = take(&self.params, "parameter")?;
        let scalar_state = take(&self.scalar_state, "scalar state variable")?;
        let shared_inputs = take(&self.shared_inputs, "shared input")?;
        let family_inputs = take(&self.family_inputs, "family input")?;
        let mut fields = BTreeMap::new();
        for f in &self.fields {
            self.check_name(&f.name, "family field")?;
            scalar_sort(f.sort, &format!("family field `{}`", f.name))?;
            if let Some(prev) = seen.insert(f.name.clone(), "family field") {
                return Err(refuse(format!(
                    "family field `{}` collides with the {prev} of the same name",
                    f.name
                )));
            }
            fields.insert(f.name.clone(), f.sort);
        }
        Ok(Census {
            params,
            scalar_state,
            shared_inputs,
            family_inputs,
            fields,
        })
    }

    fn size_scope(&self, census: &Census) -> BTreeMap<String, Sort> {
        let mut scope = census.params.clone();
        scope.insert(self.size_param.clone(), Sort::Int);
        if let Some(second) = &self.second_size_param {
            scope.insert(second.clone(), Sort::Int);
        }
        scope
    }

    /// Validate one template expression against a scope:
    /// plain variables must be in `allowed` at the
    /// declared sort; neighbour reads and aggregate
    /// reductions are admitted per `neighbours` /
    /// `aggregates` and checked against the field /
    /// family-input census, with every boundary refused
    /// by name.
    #[allow(clippy::too_many_arguments)]
    fn validate_expr(
        &self,
        census: &Census,
        e: &Expr,
        allowed: &BTreeMap<String, Sort>,
        neighbours: NeighbourMode,
        aggregates: bool,
        what: &str,
        expected: Option<Sort>,
    ) -> Result<(), String> {
        if let Some(sort) = expected {
            if e.sort() != sort {
                return Err(refuse(format!(
                    "{what} has sort {:?}, expected {sort:?}",
                    e.sort()
                )));
            }
        }
        scalar_sort(e.sort(), what)?;
        let mut vars = BTreeMap::new();
        collect_vars(e, &mut vars).map_err(|msg| format!("{what}: {msg}"))?;
        for (name, sort) in &vars {
            if let Some(want) = allowed.get(name) {
                if want != sort {
                    return Err(refuse(format!(
                        "{what} reads `{name}` at sort {sort:?}, declared {want:?}"
                    )));
                }
                continue;
            }
            if name == STRUCTURAL_INDEX2 && self.second_size_param.is_none() {
                return Err(refuse(format!(
                    "{what} reads the second index `{STRUCTURAL_INDEX2}`, but \
                     the family declares no second structural dimension"
                )));
            }
            if name.contains('@') {
                let Some((base, dir)) = parse_neighbour(name) else {
                    return Err(refuse(format!(
                        "{what} reads `{name}`: neighbour reads reach offset 1 \
                         along an axis (`@prev` / `@next` / `@left` / \
                         `@right`); a wider offset or a diagonal neighbour \
                         is outside the structural fragment"
                    )));
                };
                if dir.along_second() && self.second_size_param.is_none() {
                    return Err(refuse(format!(
                        "{what} reads `{name}`: `@{}` is a second-dimension \
                         neighbour, but the family declares no second \
                         structural dimension",
                        dir.name()
                    )));
                }
                let field_sort = census.fields.get(base);
                let input_sort = census.family_inputs.get(base);
                let base_sort = match (field_sort, input_sort) {
                    (Some(s), _) => *s,
                    (None, Some(s)) => *s,
                    (None, None) => {
                        return Err(refuse(format!(
                            "{what} reads neighbour `{name}` of `{base}`, which \
                             is not a family field or family input"
                        )))
                    }
                };
                let admitted = match neighbours {
                    NeighbourMode::None => false,
                    NeighbourMode::Fields => field_sort.is_some(),
                    NeighbourMode::FieldsAndInputs => true,
                };
                if !admitted {
                    return Err(refuse(format!(
                        "{what} reads neighbour `{name}`, which is not in \
                         scope there (neighbour reads belong to cell next / \
                         constraints / bad and, for fields, the cell \
                         invariant)"
                    )));
                }
                if base_sort != *sort {
                    return Err(refuse(format!(
                        "{what} reads neighbour `{name}` at sort {sort:?}, \
                         declared {base_sort:?}"
                    )));
                }
                continue;
            }
            if name.starts_with("__agg_") {
                let Some((kind, field)) = parse_aggregate(name) else {
                    return Err(refuse(format!(
                        "{what} reads `{name}`: aggregate reductions are \
                         `__agg_sum_` / `__agg_count_` / `__agg_any_` / \
                         `__agg_all_` over a family field"
                    )));
                };
                let Some(field_sort) = census.fields.get(field) else {
                    if census.family_inputs.contains_key(field) {
                        return Err(refuse(format!(
                            "{what} reads aggregate `{name}` over family \
                             input `{field}`; aggregates reduce family \
                             fields only"
                        )));
                    }
                    return Err(refuse(format!(
                        "{what} reads aggregate `{name}` over `{field}`, \
                         which is not a family field"
                    )));
                };
                if *field_sort != kind.field_sort() {
                    return Err(refuse(format!(
                        "{what} reads aggregate `{name}`: `__agg_{}_` reduces \
                         a {:?} field, but `{field}` is {field_sort:?}",
                        kind.name(),
                        kind.field_sort()
                    )));
                }
                if !aggregates {
                    return Err(refuse(format!(
                        "{what} reads aggregate `{name}`, which is not in \
                         scope there (aggregates belong to scalar next / \
                         constraints / bad / invariant and cell next / \
                         constraints / bad / invariant)"
                    )));
                }
                if kind.sort() != *sort {
                    return Err(refuse(format!(
                        "{what} reads aggregate `{name}` at sort {sort:?}, \
                         the reduction carries {:?}",
                        kind.sort()
                    )));
                }
                continue;
            }
            return Err(refuse(format!(
                "{what} reads `{name}`, which is not in scope there"
            )));
        }
        Ok(())
    }

    fn scalar_tick_scope(&self, census: &Census) -> BTreeMap<String, Sort> {
        let mut scope = self.size_scope(census);
        scope.extend(census.scalar_state.iter().map(|(n, s)| (n.clone(), *s)));
        scope.extend(census.shared_inputs.iter().map(|(n, s)| (n.clone(), *s)));
        scope
    }

    fn cell_scope(&self, census: &Census) -> BTreeMap<String, Sort> {
        let mut scope = self.scalar_tick_scope(census);
        scope.insert(STRUCTURAL_INDEX.to_string(), Sort::Int);
        if self.second_size_param.is_some() {
            scope.insert(STRUCTURAL_INDEX2.to_string(), Sort::Int);
        }
        scope.extend(census.family_inputs.iter().map(|(n, s)| (n.clone(), *s)));
        scope.extend(census.fields.iter().map(|(n, s)| (n.clone(), *s)));
        scope
    }

    /// Whole-template validation: census, scoping, and
    /// sorts of every expression the discharge touches.
    pub fn validate(&self) -> Result<(), String> {
        let census = self.census()?;
        let size_scope = self.size_scope(&census);
        self.validate_expr(
            &census,
            &self.domain,
            &size_scope,
            NeighbourMode::None,
            false,
            "domain",
            Some(Sort::Bool),
        )?;

        let mut seen = BTreeSet::new();
        for (name, expr) in &self.scalar_init {
            let sort = census.scalar_state.get(name).ok_or_else(|| {
                refuse(format!(
                    "scalar init entry `{name}` is not a scalar state variable"
                ))
            })?;
            if !seen.insert(name.clone()) {
                return Err(refuse(format!("duplicate scalar init entry `{name}`")));
            }
            self.validate_expr(
                &census,
                expr,
                &size_scope,
                NeighbourMode::None,
                false,
                &format!("scalar init of `{name}`"),
                Some(*sort),
            )?;
        }
        if seen.len() != census.scalar_state.len() {
            return Err(refuse(
                "scalar init does not cover the whole scalar state census".into(),
            ));
        }
        let scalar_tick = self.scalar_tick_scope(&census);
        let mut seen = BTreeSet::new();
        for (name, expr) in &self.scalar_next {
            let sort = census.scalar_state.get(name).ok_or_else(|| {
                refuse(format!(
                    "scalar next entry `{name}` is not a scalar state variable"
                ))
            })?;
            if !seen.insert(name.clone()) {
                return Err(refuse(format!("duplicate scalar next entry `{name}`")));
            }
            self.validate_expr(
                &census,
                expr,
                &scalar_tick,
                NeighbourMode::None,
                true,
                &format!("scalar next of `{name}`"),
                Some(*sort),
            )?;
        }
        if seen.len() != census.scalar_state.len() {
            return Err(refuse(
                "scalar next does not cover the whole scalar state census".into(),
            ));
        }
        for (i, c) in self.scalar_constraints.iter().enumerate() {
            self.validate_expr(
                &census,
                c,
                &scalar_tick,
                NeighbourMode::None,
                true,
                &format!("scalar constraint[{i}]"),
                Some(Sort::Bool),
            )?;
        }
        let mut init_scope = size_scope.clone();
        init_scope.insert(STRUCTURAL_INDEX.to_string(), Sort::Int);
        if self.second_size_param.is_some() {
            init_scope.insert(STRUCTURAL_INDEX2.to_string(), Sort::Int);
        }
        let cell = self.cell_scope(&census);
        for f in &self.fields {
            self.validate_expr(
                &census,
                &f.init,
                &init_scope,
                NeighbourMode::None,
                false,
                &format!("init of family field `{}`", f.name),
                Some(f.sort),
            )?;
            self.validate_expr(
                &census,
                &f.next,
                &cell,
                NeighbourMode::FieldsAndInputs,
                true,
                &format!("next of family field `{}`", f.name),
                Some(f.sort),
            )?;
        }
        for (i, c) in self.cell_constraints.iter().enumerate() {
            self.validate_expr(
                &census,
                c,
                &cell,
                NeighbourMode::FieldsAndInputs,
                true,
                &format!("cell constraint[{i}]"),
                Some(Sort::Bool),
            )?;
        }
        Ok(())
    }

    fn validate_property(&self, prop: &StructuralProperty) -> Result<(), String> {
        let census = self.census()?;
        let mut inv_scope = self.size_scope(&census);
        inv_scope.extend(census.scalar_state.iter().map(|(n, s)| (n.clone(), *s)));
        self.validate_expr(
            &census,
            &prop.scalar_invariant,
            &inv_scope,
            NeighbourMode::None,
            true,
            "scalar invariant",
            Some(Sort::Bool),
        )?;
        let mut cell_inv = inv_scope.clone();
        cell_inv.insert(STRUCTURAL_INDEX.to_string(), Sort::Int);
        if self.second_size_param.is_some() {
            cell_inv.insert(STRUCTURAL_INDEX2.to_string(), Sort::Int);
        }
        cell_inv.extend(census.fields.iter().map(|(n, s)| (n.clone(), *s)));
        self.validate_expr(
            &census,
            &prop.cell_invariant,
            &cell_inv,
            NeighbourMode::Fields,
            true,
            "cell invariant",
            Some(Sort::Bool),
        )?;
        self.validate_expr(
            &census,
            &prop.scalar_bad,
            &self.scalar_tick_scope(&census),
            NeighbourMode::None,
            true,
            "scalar bad",
            Some(Sort::Bool),
        )?;
        self.validate_expr(
            &census,
            &prop.cell_bad,
            &self.cell_scope(&census),
            NeighbourMode::FieldsAndInputs,
            true,
            "cell bad",
            Some(Sort::Bool),
        )
    }

    fn has_bv(&self) -> bool {
        let bv = |s: Sort| matches!(s, Sort::Bv(_));
        self.params.iter().any(|v| bv(v.sort))
            || self.scalar_state.iter().any(|v| bv(v.sort))
            || self.shared_inputs.iter().any(|v| bv(v.sort))
            || self.family_inputs.iter().any(|v| bv(v.sort))
            || self.fields.iter().any(|f| bv(f.sort))
    }

    fn needs(&self, ground: bool) -> QueryNeeds {
        QueryNeeds {
            lia: true,
            bv: self.has_bv(),
            quantified: !ground,
            mutual_rec: false,
            datatypes: false,
            fp: false,
            arrays: !ground,
        }
    }

    /// True when no template or property reads an index
    /// (`i` / `j`), a neighbour, or an aggregate.
    /// Index-independent cells (the replicated-lane
    /// common case) discharge quantifier-free at the
    /// distinguished cell: a family violation restricts
    /// to the witness cell, and a witness-cell violation
    /// extends to a constant family (every cell the
    /// witness values; a cell violation needs both sizes
    /// `>= 1`), so the ground encoding is
    /// equisatisfiable with the quantified one. A
    /// neighbour or aggregate read breaks the constant-
    /// family argument (the value depends on cells
    /// beyond the witness), so those templates use the
    /// quantified array encoding, where proof (UNSAT)
    /// legs discharge pair-required and witness (SAT)
    /// legs may need the concrete-instance confirmation
    /// -- named, never a false verdict either way.
    fn ground_for(&self, prop: &StructuralProperty) -> bool {
        let reads_feature = |e: &Expr| {
            let mut vars = BTreeMap::new();
            // Templates are validated before discharge;
            // a collect error here means discharge
            // validation refuses first, so treat it as
            // feature-dependent (the conservative encoding).
            if collect_vars(e, &mut vars).is_err() {
                return true;
            }
            vars.keys().any(|n| {
                n == STRUCTURAL_INDEX
                    || n == STRUCTURAL_INDEX2
                    || n.contains('@')
                    || n.starts_with("__agg_")
            })
        };
        !self
            .fields
            .iter()
            .any(|f| reads_feature(&f.init) || reads_feature(&f.next))
            && !self.cell_constraints.iter().any(&reads_feature)
            && !self.scalar_next.iter().any(|(_, e)| reads_feature(e))
            && !self.scalar_constraints.iter().any(&reads_feature)
            && !reads_feature(&prop.scalar_invariant)
            && !reads_feature(&prop.cell_invariant)
            && !reads_feature(&prop.scalar_bad)
            && !reads_feature(&prop.cell_bad)
    }

    fn assumptions(&self) -> Vec<String> {
        let mut out = vec![format!(
            "structural family length {} >= 0 (a length, by definition)",
            self.size_param
        )];
        if let Some(second) = &self.second_size_param {
            out.push(format!(
                "structural second family length {second} >= 0 (a length, \
                 by definition)"
            ));
        }
        out.extend(self.assumptions.iter().cloned());
        out
    }

    /// Concrete cell coordinates at sizes `size` x
    /// `second` (`second = 1` placeholder in one
    /// dimension, where the coordinate is not shown).
    fn cells(size: u128, second: u128) -> Vec<(u128, u128)> {
        if size == 0 || second == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for i in 0..size {
            for j in 0..second {
                out.push((i, j));
            }
        }
        out
    }

    /// Instantiated name of a field / family input at a
    /// concrete cell: `field[i]`, or `field[i,j]` in two
    /// dimensions.
    fn cell_name(&self, base: &str, i: u128, j: u128) -> String {
        if self.second_size_param.is_some() {
            format!("{base}[{i},{j}]")
        } else {
            format!("{base}[{i}]")
        }
    }

    /// Expand concrete sizes (and parameter values) into
    /// an ordinary transition system: scalar state plus
    /// `field[i]` / `field[i,j]` per cell, shared inputs
    /// plus per-cell inputs likewise, neighbour reads
    /// substituted at the clamped concrete neighbour,
    /// aggregates expanded to the concrete reduction.
    /// Values must cover exactly the size parameter(s)
    /// and parameters, fit their sorts, and lie in the
    /// domain; the cell count is capped at
    /// [`STRUCTURAL_INSTANTIATE_CAP`].
    pub fn instantiate(&self, values: &BTreeMap<String, u128>) -> Result<TransitionSystem, String> {
        let (size, second, map) = self.instantiation_map(values)?;
        let scalar_map = self.aggregate_subst_map(&map, size, second);
        let mut state: Vec<Var> = self.scalar_state.clone();
        let mut inputs: Vec<Var> = self.shared_inputs.clone();
        let mut init: Vec<(String, Expr)> = self
            .scalar_init
            .iter()
            .map(|(n, e)| (n.clone(), e.subst(&map)))
            .collect();
        let mut next_state: Vec<(String, Expr)> = self
            .scalar_next
            .iter()
            .map(|(n, e)| (n.clone(), e.subst(&scalar_map)))
            .collect();
        let mut constraints: Vec<Expr> = self
            .scalar_constraints
            .iter()
            .map(|e| e.subst(&scalar_map))
            .collect();
        for (i, j) in Self::cells(size, second) {
            let cell_map = self.cell_subst_map(&scalar_map, size, second, i, j);
            for f in &self.fields {
                let name = self.cell_name(&f.name, i, j);
                state.push(Var {
                    name: name.clone(),
                    sort: f.sort,
                });
                init.push((name.clone(), f.init.subst(&cell_map)));
                next_state.push((name, f.next.subst(&cell_map)));
            }
            for v in &self.family_inputs {
                inputs.push(Var {
                    name: self.cell_name(&v.name, i, j),
                    sort: v.sort,
                });
            }
            for c in &self.cell_constraints {
                constraints.push(c.subst(&cell_map));
            }
        }
        let shown = self.shown_values(values);
        let mut assumptions = self.assumptions.clone();
        assumptions.push(format!("structural instantiation {shown}"));
        Ok(TransitionSystem {
            name: format!("{}[{shown}]", self.name),
            state,
            inputs,
            init,
            step: Vec::new(),
            constraints,
            next_state,
            post_commit: Vec::new(),
            outputs: Vec::new(),
            leaves: BTreeMap::new(),
            obligations: Vec::new(),
            auto_invariant: None,
            schedule: Vec::new(),
            assumptions,
            shapes: vec!["structural-instance".to_string()],
        })
    }

    /// Expand the property pair at concrete sizes:
    /// invariant = scalar invariant and every cell's;
    /// bad = scalar bad or any cell's. Expressions are
    /// over the instantiated system's state/input names.
    pub fn instantiated_property(
        &self,
        values: &BTreeMap<String, u128>,
        prop: &StructuralProperty,
    ) -> Result<(Expr, Expr), String> {
        self.validate()?;
        self.validate_property(prop)?;
        let (size, second, map) = self.instantiation_map(values)?;
        let scalar_map = self.aggregate_subst_map(&map, size, second);
        let mut inv = vec![prop.scalar_invariant.subst(&scalar_map)];
        let mut bad = vec![prop.scalar_bad.subst(&scalar_map)];
        for (i, j) in Self::cells(size, second) {
            let cell_map = self.cell_subst_map(&scalar_map, size, second, i, j);
            inv.push(prop.cell_invariant.subst(&cell_map));
            bad.push(prop.cell_bad.subst(&cell_map));
        }
        Ok((Expr::and(inv), Expr::or(bad)))
    }

    fn shown_values(&self, values: &BTreeMap<String, u128>) -> String {
        let mut parts = vec![format!("{}={}", self.size_param, values[&self.size_param])];
        if let Some(second) = &self.second_size_param {
            parts.push(format!("{second}={}", values[second]));
        }
        for p in &self.params {
            let v = values[&p.name];
            if p.sort == Sort::Int {
                parts.push(format!("{}={}", p.name, v as i128));
            } else {
                parts.push(format!("{}={v}", p.name));
            }
        }
        parts.join(", ")
    }

    /// Validate instantiation values; returns the sizes
    /// (`second = 1` placeholder in one dimension) and
    /// the substitution map for sizes/params.
    fn instantiation_map(
        &self,
        values: &BTreeMap<String, u128>,
    ) -> Result<(u128, u128, BTreeMap<String, Expr>), String> {
        self.validate()?;
        for name in values.keys() {
            if name != &self.size_param
                && Some(name) != self.second_size_param.as_ref()
                && !self.params.iter().any(|p| &p.name == name)
            {
                return Err(refuse(format!(
                    "instantiation value for `{name}`, which is not the size \
                     parameter, the second size parameter, or a parameter"
                )));
            }
        }
        let size = values.get(&self.size_param).copied().ok_or_else(|| {
            refuse(format!(
                "instantiation is missing size parameter `{}`",
                self.size_param
            ))
        })?;
        let second = match &self.second_size_param {
            Some(name) => values.get(name).copied().ok_or_else(|| {
                refuse(format!(
                    "instantiation is missing second size parameter `{name}`"
                ))
            })?,
            None => 1,
        };
        let cells = size.checked_mul(second).unwrap_or(u128::MAX);
        if cells > STRUCTURAL_INSTANTIATE_CAP {
            return Err(refuse(if self.second_size_param.is_some() {
                format!(
                    "instantiation size {size}x{second} = {cells} cells \
                     exceeds the expansion cap {STRUCTURAL_INSTANTIATE_CAP} \
                     (the proof route has no size cap)"
                )
            } else {
                format!(
                    "instantiation length {size} exceeds the expansion cap \
                     {STRUCTURAL_INSTANTIATE_CAP} (the proof route has no \
                     length cap)"
                )
            }));
        }
        let mut map: BTreeMap<String, Expr> = BTreeMap::new();
        map.insert(self.size_param.clone(), Expr::int(size as i128));
        if let Some(name) = &self.second_size_param {
            map.insert(name.clone(), Expr::int(second as i128));
        }
        for p in &self.params {
            let value = values.get(&p.name).copied().ok_or_else(|| {
                refuse(format!("instantiation is missing parameter `{}`", p.name))
            })?;
            let literal = match p.sort {
                Sort::Bool => {
                    if value > 1 {
                        return Err(refuse(format!(
                            "parameter `{}` is Bool, value {value} does not fit",
                            p.name
                        )));
                    }
                    Expr::Bool(value != 0)
                }
                Sort::Int => Expr::int(value as i128),
                Sort::Bv(w) => {
                    if w < 128 && value >= (1u128 << w) {
                        return Err(refuse(format!(
                            "parameter `{}` is {w}-bit, value {value} does not fit",
                            p.name
                        )));
                    }
                    Expr::bv(value, w)
                }
                Sort::Data(name) => {
                    return Err(refuse(format!(
                        "parameter `{}` has datatype sort `{name}`",
                        p.name
                    )))
                }
            };
            map.insert(p.name.clone(), literal);
        }
        if self.domain.eval(values) == 0 {
            return Err(refuse(format!(
                "instantiation {} lies outside the domain",
                self.shown_values(values)
            )));
        }
        Ok((size, second, map))
    }

    /// Concrete expansion of one aggregate over the
    /// instantiated cells (empty family: sum / count 0,
    /// any false, all true).
    fn aggregate_expansion(
        &self,
        kind: AggKind,
        field: &FamilyField,
        size: u128,
        second: u128,
    ) -> Expr {
        let cells = Self::cells(size, second);
        match kind {
            AggKind::Sum => cells
                .iter()
                .map(|&(i, j)| Expr::var(self.cell_name(&field.name, i, j), field.sort))
                .fold(Expr::int(0), Expr::add),
            AggKind::Count => cells
                .iter()
                .map(|&(i, j)| {
                    Expr::ite(
                        Expr::var(self.cell_name(&field.name, i, j), field.sort),
                        Expr::int(1),
                        Expr::int(0),
                    )
                })
                .fold(Expr::int(0), Expr::add),
            AggKind::Any => Expr::or(
                cells
                    .iter()
                    .map(|&(i, j)| Expr::var(self.cell_name(&field.name, i, j), field.sort))
                    .collect(),
            ),
            AggKind::All => Expr::and(
                cells
                    .iter()
                    .map(|&(i, j)| Expr::var(self.cell_name(&field.name, i, j), field.sort))
                    .collect(),
            ),
        }
    }

    /// Substitution map extended with every aggregate
    /// reduction expanded over the instantiated cells.
    /// Only aggregates the templates actually read are
    /// substituted by `Expr::subst`; expanding the whole
    /// census keeps the map scope-independent.
    fn aggregate_subst_map(
        &self,
        base: &BTreeMap<String, Expr>,
        size: u128,
        second: u128,
    ) -> BTreeMap<String, Expr> {
        let mut map = base.clone();
        for f in &self.fields {
            for kind in [AggKind::Sum, AggKind::Count, AggKind::Any, AggKind::All] {
                if f.sort == kind.field_sort() {
                    map.insert(
                        format!("__agg_{}_{}", kind.name(), f.name),
                        self.aggregate_expansion(kind, f, size, second),
                    );
                }
            }
        }
        map
    }

    fn cell_subst_map(
        &self,
        base: &BTreeMap<String, Expr>,
        size: u128,
        second: u128,
        i: u128,
        j: u128,
    ) -> BTreeMap<String, Expr> {
        let mut map = base.clone();
        map.insert(STRUCTURAL_INDEX.to_string(), Expr::int(i as i128));
        if self.second_size_param.is_some() {
            map.insert(STRUCTURAL_INDEX2.to_string(), Expr::int(j as i128));
        }
        // Clamped neighbour coordinates.
        let prev = i.saturating_sub(1);
        let next = if i + 1 < size { i + 1 } else { i };
        let left = j.saturating_sub(1);
        let right = if j + 1 < second { j + 1 } else { j };
        for f in &self.fields {
            map.insert(
                f.name.clone(),
                Expr::var(self.cell_name(&f.name, i, j), f.sort),
            );
            for (dir, ni, nj) in [
                (Dir::Prev, prev, j),
                (Dir::Next, next, j),
                (Dir::Left, i, left),
                (Dir::Right, i, right),
            ] {
                map.insert(
                    format!("{}@{}", f.name, dir.name()),
                    Expr::var(self.cell_name(&f.name, ni, nj), f.sort),
                );
            }
        }
        for v in &self.family_inputs {
            map.insert(
                v.name.clone(),
                Expr::var(self.cell_name(&v.name, i, j), v.sort),
            );
            for (dir, ni, nj) in [
                (Dir::Prev, prev, j),
                (Dir::Next, next, j),
                (Dir::Left, i, left),
                (Dir::Right, i, right),
            ] {
                map.insert(
                    format!("{}@{}", v.name, dir.name()),
                    Expr::var(self.cell_name(&v.name, ni, nj), v.sort),
                );
            }
        }
        map
    }
}

// ---- SMT-LIB emission ----

/// Emit a template expression with variable terms
/// supplied by `term` (name -> SMT-LIB term). Every
/// variable must be supplied; templates are validated
/// before emission, so a missing term is a named
/// refusal, never a silent free variable.
fn emit(e: &Expr, term: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    match e {
        Expr::Bool(b) => Ok(if *b { "true" } else { "false" }.to_string()),
        Expr::Bv(v, 0) => {
            let v = *v as i128;
            Ok(if v < 0 {
                format!("(- {})", -v)
            } else {
                format!("{v}")
            })
        }
        Expr::Bv(v, w) => {
            let masked = if *w >= 128 {
                *v
            } else {
                v & ((1u128 << w) - 1)
            };
            Ok(format!("(_ bv{masked} {w})"))
        }
        Expr::Var(n, _) => term(n).ok_or_else(|| {
            refuse(format!(
                "template variable `{n}` has no term in this context"
            ))
        }),
        Expr::Not(a) => Ok(format!("(not {})", emit(a, term)?)),
        Expr::And(v) => {
            let parts: Result<Vec<String>, String> = v.iter().map(|e| emit(e, term)).collect();
            Ok(format!("(and {})", parts?.join(" ")))
        }
        Expr::Or(v) => {
            let parts: Result<Vec<String>, String> = v.iter().map(|e| emit(e, term)).collect();
            Ok(format!("(or {})", parts?.join(" ")))
        }
        Expr::Implies(a, b) => Ok(format!("(=> {} {})", emit(a, term)?, emit(b, term)?)),
        Expr::Eq(a, b) => Ok(format!("(= {} {})", emit(a, term)?, emit(b, term)?)),
        Expr::Ite(c, a, b) => Ok(format!(
            "(ite {} {} {})",
            emit(c, term)?,
            emit(a, term)?,
            emit(b, term)?
        )),
        Expr::BvBin(op, a, b) | Expr::BvCmp(op, a, b) => {
            Ok(format!("({op} {} {})", emit(a, term)?, emit(b, term)?))
        }
        Expr::BvNot(a) => Ok(format!("(bvnot {})", emit(a, term)?)),
        Expr::BvNeg(a) => Ok(format!("(bvneg {})", emit(a, term)?)),
        Expr::ZExt(a, w) => {
            let from = match a.sort() {
                Sort::Bv(x) => x,
                _ => return Err(refuse("zero-extend of a non-bitvector".into())),
            };
            Ok(format!("((_ zero_extend {}) {})", w - from, emit(a, term)?))
        }
        Expr::SExt(a, w) => {
            let from = match a.sort() {
                Sort::Bv(x) => x,
                _ => return Err(refuse("sign-extend of a non-bitvector".into())),
            };
            Ok(format!("((_ sign_extend {}) {})", w - from, emit(a, term)?))
        }
        Expr::Extract(a, hi, lo) => Ok(format!("((_ extract {hi} {lo}) {})", emit(a, term)?)),
        Expr::Concat(a, b) => Ok(format!("(concat {} {})", emit(a, term)?, emit(b, term)?)),
        Expr::App(name, _, _) => Err(refuse(format!(
            "spec application `{name}` in a structural template"
        ))),
        Expr::DataApp(name, _, _) => Err(refuse(format!(
            "datatype application `{name}` in a structural template"
        ))),
        Expr::Forall(..) | Expr::Exists(..) => {
            Err(refuse("quantifier in a structural template".into()))
        }
    }
}

/// The neighbour / aggregate features a system +
/// property pair actually reads, plus the scalar bound
/// terms the templates mention (generated instances of
/// the sum bound lemmas ride at those terms, so an
/// engine that will not instantiate the quantified
/// lemma at `hi = LIMIT` still gets the instance the
/// invariant talks about; every instance is a theorem
/// of the intended reduction, so this changes no
/// verdict, only instantiation luck).
#[derive(Clone, Default)]
struct Features {
    neighbours: BTreeSet<(String, Dir)>,
    aggregates: BTreeSet<(AggKind, String)>,
    bound_candidates: Vec<Expr>,
}

impl Features {
    fn has_abstracted_aggregate(&self) -> bool {
        self.aggregates.iter().any(|(kind, _)| kind.abstracted())
    }
    fn dirs(&self) -> BTreeSet<Dir> {
        self.neighbours.iter().map(|(_, d)| *d).collect()
    }
}

impl StructuralSystem {
    /// Collect the features the discharge must declare
    /// probes / functions for. Templates are validated
    /// before this runs, so every neighbour / aggregate
    /// name parses against the census.
    fn features(&self, prop: &StructuralProperty) -> Features {
        let mut features = Features::default();
        let mut exprs: Vec<&Expr> = Vec::new();
        exprs.push(&self.domain);
        exprs.extend(self.scalar_init.iter().map(|(_, e)| e));
        exprs.extend(self.scalar_next.iter().map(|(_, e)| e));
        exprs.extend(self.scalar_constraints.iter());
        exprs.extend(self.cell_constraints.iter());
        for f in &self.fields {
            exprs.push(&f.init);
            exprs.push(&f.next);
        }
        exprs.push(&prop.scalar_invariant);
        exprs.push(&prop.cell_invariant);
        exprs.push(&prop.scalar_bad);
        exprs.push(&prop.cell_bad);
        for e in &exprs {
            let mut vars = BTreeMap::new();
            if collect_vars(e, &mut vars).is_ok() {
                for name in vars.keys() {
                    if let Some((base, dir)) = parse_neighbour(name) {
                        features.neighbours.insert((base.to_string(), dir));
                    } else if let Some((kind, field)) = parse_aggregate(name) {
                        features.aggregates.insert((kind, field.to_string()));
                    }
                }
            }
        }
        // Bound candidates: Int subterms over parameters
        // and scalar state only (constants included), in
        // property-first order, deduplicated, capped.
        let scalar_names: BTreeSet<&str> = self
            .params
            .iter()
            .chain(self.scalar_state.iter())
            .map(|v| v.name.as_str())
            .collect();
        let ordered: Vec<&Expr> = [
            &prop.scalar_invariant,
            &prop.cell_invariant,
            &prop.scalar_bad,
            &prop.cell_bad,
        ]
        .into_iter()
        .chain(self.scalar_next.iter().map(|(_, e)| e))
        .chain(self.scalar_constraints.iter())
        .chain(self.cell_constraints.iter())
        .chain(self.fields.iter().map(|f| &f.next))
        .collect();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for e in ordered {
            collect_bound_candidates(e, &scalar_names, &mut seen, &mut features.bound_candidates);
            if features.bound_candidates.len() >= 12 {
                break;
            }
        }
        features.bound_candidates.truncate(12);
        features
    }

    fn size_term(&self) -> String {
        smt_name(&self.size_param)
    }

    fn second_size_term(&self) -> Option<String> {
        self.second_size_param.as_deref().map(smt_name)
    }

    /// Total cell count term: `N`, or `(* N M)`.
    fn total_term(&self) -> String {
        match self.second_size_term() {
            Some(m) => format!("(* {} {m})", self.size_term()),
            None => self.size_term(),
        }
    }

    fn field_sort(&self, name: &str) -> Option<Sort> {
        self.fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.sort)
            .or_else(|| {
                self.family_inputs
                    .iter()
                    .find(|v| v.name == name)
                    .map(|v| v.sort)
            })
    }

    /// Probe variable carrying an aggregate value at a
    /// tick into the model.
    fn aggregate_probe(kind: AggKind, field: &str, t: usize) -> String {
        smt_name(&format!("__aggprobe_{}_{field}@{t}", kind.name()))
    }

    /// Probe variable carrying a neighbour value at the
    /// witness cell into the model.
    fn neighbour_probe(base: &str, dir: Dir, t: usize) -> String {
        smt_name(&format!("__nbr_{}_{base}@{t}", dir.name()))
    }

    /// Term for a variable in the scalar context at
    /// tick `t` (sizes/params unrenamed, scalar state
    /// and shared inputs at `@t`, aggregates at their
    /// probe).
    fn scalar_term(&self, name: &str, t: usize) -> Option<String> {
        if name == self.size_param
            || Some(name) == self.second_size_param.as_deref()
            || self.params.iter().any(|p| p.name == name)
        {
            Some(smt_name(name))
        } else if self.scalar_state.iter().any(|v| v.name == name)
            || self.shared_inputs.iter().any(|v| v.name == name)
        {
            Some(smt_name(&format!("{name}@{t}")))
        } else if let Some((kind, field)) = parse_aggregate(name) {
            Some(Self::aggregate_probe(kind, field, t))
        } else {
            None
        }
    }

    /// Select of a family array (or the ground scalar)
    /// at index terms `idx` / `idx2`.
    fn select_term(
        &self,
        base: &str,
        t: usize,
        idx: &str,
        idx2: Option<&str>,
        ground: bool,
    ) -> String {
        let arr = smt_name(&format!("{base}@{t}"));
        if ground {
            arr
        } else if self.second_size_param.is_some() {
            format!("(select (select {arr} {idx}) {})", idx2.unwrap_or("__w2"))
        } else {
            format!("(select {arr} {idx})")
        }
    }

    /// Clamped neighbour index term along one axis.
    fn clamped(idx: &str, dir: Dir, size_term: &str) -> String {
        match dir {
            Dir::Prev | Dir::Left => format!("(ite (= {idx} 0) {idx} (- {idx} 1))"),
            Dir::Next | Dir::Right => {
                format!("(ite (= {idx} (- {size_term} 1)) {idx} (+ {idx} 1))")
            }
        }
    }

    /// Term for a variable in the cell context at tick
    /// `t` and index terms `idx` / `idx2` (`i` / `j`
    /// under the family quantifier, `__w` / `__w2` at
    /// the witness cell, clamped terms at neighbour
    /// positions).
    fn cell_term(
        &self,
        name: &str,
        t: usize,
        idx: &str,
        idx2: Option<&str>,
        ground: bool,
    ) -> Option<String> {
        if name == STRUCTURAL_INDEX {
            Some(idx.to_string())
        } else if name == STRUCTURAL_INDEX2 {
            idx2.map(|j| j.to_string())
        } else if let Some((base, dir)) = parse_neighbour(name) {
            if ground {
                // Neighbour reads force the quantified
                // encoding; a ground term would be the
                // constant-family fallacy.
                return None;
            }
            let (nidx, nidx2) = match dir {
                Dir::Prev | Dir::Next => (
                    Self::clamped(idx, dir, &self.size_term()),
                    idx2.map(|j| j.to_string()),
                ),
                Dir::Left | Dir::Right => {
                    let j = idx2?;
                    let m = self.second_size_term()?;
                    (idx.to_string(), Some(Self::clamped(j, dir, &m)))
                }
            };
            Some(self.select_term(base, t, &nidx, nidx2.as_deref(), ground))
        } else if self.field_sort(name).is_some() {
            Some(self.select_term(name, t, idx, idx2, ground))
        } else {
            self.scalar_term(name, t)
        }
    }

    fn emit_scalar(&self, e: &Expr, t: usize) -> Result<String, String> {
        emit(e, &|n| self.scalar_term(n, t))
    }

    fn emit_cell(
        &self,
        e: &Expr,
        t: usize,
        idx: &str,
        idx2: Option<&str>,
        ground: bool,
    ) -> Result<String, String> {
        emit(e, &|n| self.cell_term(n, t, idx, idx2, ground))
    }

    fn range_i(&self, idx: &str) -> String {
        format!("(and (<= 0 {idx}) (< {idx} {}))", self.size_term())
    }

    fn range_j(&self, idx: &str) -> String {
        format!(
            "(and (<= 0 {idx}) (< {idx} {}))",
            self.second_size_term().unwrap_or_default()
        )
    }

    /// Both index ranges for a cell position.
    fn cell_range(&self, idx: &str, idx2: Option<&str>) -> String {
        if self.second_size_param.is_some() {
            format!(
                "(and {} {})",
                self.range_i(idx),
                self.range_j(idx2.unwrap_or("__w2"))
            )
        } else {
            self.range_i(idx)
        }
    }

    fn witness_range(&self) -> String {
        self.cell_range("__w", Some("__w2"))
    }

    /// `forall i in [0,N) [, j in [0,M)]. body(i[,j])`
    /// over a cell template; in ground mode the
    /// distinguished-cell instance, equisatisfiable by
    /// the constant-family argument on `ground_for`.
    fn forall_cell(
        &self,
        e: &Expr,
        t: usize,
        ground: bool,
        features: &Features,
    ) -> Result<String, String> {
        if ground {
            return Ok(self.cell_instances(e, t, ground, features)?.remove(0));
        }
        let body = self.emit_cell(e, t, "i", Some("j"), ground)?;
        Ok(if self.second_size_param.is_some() {
            format!(
                "(forall ((i Int) (j Int)) (=> {} {body}))",
                self.cell_range("i", Some("j"))
            )
        } else {
            format!("(forall ((i Int)) (=> {} {body}))", self.range_i("i"))
        })
    }

    /// Distinguished instances of a cell template: at
    /// the witness cell and at each neighbour position
    /// of the witness the templates read towards.
    /// Logical consequences of the family quantifier
    /// plus the witness range, asserted explicitly so
    /// quantified-array discharge has the ground
    /// instances the negation talks about (cvc5 is
    /// incomplete on the quantified SAT legs without
    /// them; the instances change no verdict).
    /// Distinguished cell positions: the witness cell
    /// and each neighbour position of it the templates
    /// read towards.
    fn positions(&self, features: &Features) -> Vec<(String, Option<String>)> {
        let mut positions: Vec<(String, Option<String>)> =
            vec![("__w".to_string(), Some("__w2".to_string()))];
        for dir in features.dirs() {
            let pos = match dir {
                Dir::Prev | Dir::Next => (
                    Self::clamped("__w", dir, &self.size_term()),
                    Some("__w2".to_string()),
                ),
                Dir::Left | Dir::Right => match self.second_size_term() {
                    Some(m) => ("__w".to_string(), Some(Self::clamped("__w2", dir, &m))),
                    None => continue,
                },
            };
            if !positions.contains(&pos) {
                positions.push(pos);
            }
        }
        positions
    }

    fn cell_instances(
        &self,
        e: &Expr,
        t: usize,
        ground: bool,
        features: &Features,
    ) -> Result<Vec<String>, String> {
        let positions = if ground {
            vec![("__w".to_string(), Some("__w2".to_string()))]
        } else {
            self.positions(features)
        };
        let mut out = Vec::new();
        for (idx, idx2) in &positions {
            out.push(format!(
                "(=> {} {})",
                self.cell_range(idx, idx2.as_deref()),
                self.emit_cell(e, t, idx, idx2.as_deref(), ground)?
            ));
        }
        Ok(out)
    }

    /// Array sort of a family field / input.
    fn array_sort(&self, sort: Sort) -> String {
        if self.second_size_param.is_some() {
            format!("(Array Int (Array Int {}))", sort.smt())
        } else {
            format!("(Array Int {})", sort.smt())
        }
    }

    /// Declarations for ticks `0..=last`: sizes, params,
    /// witness indices, aggregate functions, scalar
    /// state/inputs per tick, family arrays per tick,
    /// and probe scalars equated (in the asserts) to
    /// the selects / aggregate definitions at the
    /// witness cell so models carry those values.
    fn declarations(&self, last: usize, ground: bool, features: &Features) -> String {
        let mut out = format!("(set-logic {})\n", self.needs(ground).logic_name());
        out.push_str(&format!(
            "(declare-const {} Int)\n",
            smt_name(&self.size_param)
        ));
        if let Some(second) = &self.second_size_param {
            out.push_str(&format!("(declare-const {} Int)\n", smt_name(second)));
        }
        for p in &self.params {
            out.push_str(&format!(
                "(declare-const {} {})\n",
                smt_name(&p.name),
                p.sort.smt()
            ));
        }
        out.push_str("(declare-const __w Int)\n");
        if self.second_size_param.is_some() {
            out.push_str("(declare-const __w2 Int)\n");
        }
        for (kind, field) in &features.aggregates {
            if kind.abstracted() {
                let field_sort = self.field_sort(field).unwrap_or(Sort::Int);
                let sizes = if self.second_size_param.is_some() {
                    "Int Int"
                } else {
                    "Int"
                };
                out.push_str(&format!(
                    "(declare-fun __aggfun_{}_{field} ({} {sizes}) Int)\n",
                    kind.name(),
                    self.array_sort(field_sort)
                ));
            }
        }
        for t in 0..=last {
            for v in self.scalar_state.iter().chain(self.shared_inputs.iter()) {
                out.push_str(&format!(
                    "(declare-const {} {})\n",
                    smt_name(&format!("{}@{t}", v.name)),
                    v.sort.smt()
                ));
            }
            for f in &self.fields {
                if ground {
                    out.push_str(&format!(
                        "(declare-const {} {})\n",
                        smt_name(&format!("{}@{t}", f.name)),
                        f.sort.smt()
                    ));
                } else {
                    out.push_str(&format!(
                        "(declare-const {} {})\n",
                        smt_name(&format!("{}@{t}", f.name)),
                        self.array_sort(f.sort)
                    ));
                }
                out.push_str(&format!(
                    "(declare-const {} {})\n",
                    smt_name(&format!("__cell_{}@{t}", f.name)),
                    f.sort.smt()
                ));
            }
            for v in &self.family_inputs {
                if ground {
                    out.push_str(&format!(
                        "(declare-const {} {})\n",
                        smt_name(&format!("{}@{t}", v.name)),
                        v.sort.smt()
                    ));
                } else {
                    out.push_str(&format!(
                        "(declare-const {} {})\n",
                        smt_name(&format!("{}@{t}", v.name)),
                        self.array_sort(v.sort)
                    ));
                }
                out.push_str(&format!(
                    "(declare-const {} {})\n",
                    smt_name(&format!("__cellin_{}@{t}", v.name)),
                    v.sort.smt()
                ));
            }
            for (base, dir) in &features.neighbours {
                let sort = self.field_sort(base).unwrap_or(Sort::Int);
                out.push_str(&format!(
                    "(declare-const {} {})\n",
                    Self::neighbour_probe(base, *dir, t),
                    sort.smt()
                ));
            }
            for (kind, field) in &features.aggregates {
                out.push_str(&format!(
                    "(declare-const {} {})\n",
                    Self::aggregate_probe(*kind, field, t),
                    kind.sort().smt()
                ));
            }
        }
        out
    }

    fn probe_asserts(&self, last: usize, ground: bool, features: &Features) -> Vec<String> {
        let mut out = Vec::new();
        for t in 0..=last {
            for f in &self.fields {
                out.push(format!(
                    "(= {} {})",
                    smt_name(&format!("__cell_{}@{t}", f.name)),
                    self.select_term(&f.name, t, "__w", Some("__w2"), ground)
                ));
            }
            for v in &self.family_inputs {
                out.push(format!(
                    "(= {} {})",
                    smt_name(&format!("__cellin_{}@{t}", v.name)),
                    self.select_term(&v.name, t, "__w", Some("__w2"), ground)
                ));
            }
            for (base, dir) in &features.neighbours {
                // The neighbour value at the witness cell:
                // select at the clamped neighbour index.
                let term = self
                    .cell_term(
                        &format!("{base}@{}", dir.name()),
                        t,
                        "__w",
                        Some("__w2"),
                        ground,
                    )
                    .unwrap_or_default();
                out.push(format!(
                    "(= {} {term})",
                    Self::neighbour_probe(base, *dir, t)
                ));
            }
        }
        out
    }

    /// Select of an arbitrary array term at the bound
    /// indices `i` / `j` (lemma bodies).
    fn lemma_select(&self, arr: &str) -> String {
        if self.second_size_param.is_some() {
            format!("(select (select {arr} i) j)")
        } else {
            format!("(select {arr} i)")
        }
    }

    /// `forall` over the cell indices with the range
    /// guard, around a lemma body over `i` / `j`.
    fn forall_indices(&self, body: &str) -> String {
        if self.second_size_param.is_some() {
            format!(
                "(forall ((i Int) (j Int)) (=> {} {body}))",
                self.cell_range("i", Some("j"))
            )
        } else {
            format!("(forall ((i Int)) (=> {} {body}))", self.range_i("i"))
        }
    }

    fn exists_indices(&self, body: &str) -> String {
        if self.second_size_param.is_some() {
            format!(
                "(exists ((i Int) (j Int)) (and {} {body}))",
                self.cell_range("i", Some("j"))
            )
        } else {
            format!("(exists ((i Int)) (and {} {body}))", self.range_i("i"))
        }
    }

    /// Aggregate definition + lemma asserts at tick
    /// `t`, one group per aggregate the templates read.
    /// `any` / `all` are exact; `sum` / `count` are the
    /// valid-lemma abstraction of the module docs.
    fn aggregate_asserts(&self, t: usize, features: &Features) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        let total = self.total_term();
        for (kind, field) in &features.aggregates {
            let probe = Self::aggregate_probe(*kind, field, t);
            let arr = smt_name(&format!("{field}@{t}"));
            let sel = self.lemma_select(&arr);
            match kind {
                AggKind::Any => {
                    out.push(format!("(= {probe} {})", self.exists_indices(&sel)));
                    // Distinguished instances: a held cell
                    // at a witness / neighbour position
                    // makes the exists true, ground.
                    for (idx, idx2) in self.positions(features) {
                        out.push(format!(
                            "(=> (and {} {}) {probe})",
                            self.cell_range(&idx, idx2.as_deref()),
                            self.select_term(field, t, &idx, idx2.as_deref(), false)
                        ));
                    }
                }
                AggKind::All => {
                    out.push(format!("(= {probe} {})", self.forall_indices(&sel)));
                    // Distinguished instances: the forall
                    // holds at witness / neighbour positions.
                    for (idx, idx2) in self.positions(features) {
                        out.push(format!(
                            "(=> (and {} {probe}) {})",
                            self.cell_range(&idx, idx2.as_deref()),
                            self.select_term(field, t, &idx, idx2.as_deref(), false)
                        ));
                    }
                }
                AggKind::Count | AggKind::Sum => {
                    let fun = format!("__aggfun_{}_{field}", kind.name());
                    let app = |a: &str| -> String {
                        if self.second_size_param.is_some() {
                            format!(
                                "({fun} {a} {} {})",
                                self.size_term(),
                                self.second_size_term().unwrap_or_default()
                            )
                        } else {
                            format!("({fun} {a} {})", self.size_term())
                        }
                    };
                    let value = app(&arr);
                    out.push(format!("(= {probe} {value})"));
                    let field_sort = self.field_sort(field).unwrap_or(Sort::Int);
                    let bsel = self.lemma_select("b");
                    if *kind == AggKind::Count {
                        out.push(format!("(and (<= 0 {value}) (<= {value} {total}))"));
                        // Distinguished instances: a held
                        // witness / neighbour cell counts at
                        // least one; a clear one caps the
                        // count one below the total.
                        for (idx, idx2) in self.positions(features) {
                            let cell = self.select_term(field, t, &idx, idx2.as_deref(), false);
                            let range = self.cell_range(&idx, idx2.as_deref());
                            out.push(format!("(=> (and {range} {cell}) (>= {value} 1))"));
                            out.push(format!(
                                "(=> (and {range} (not {cell})) \
                                 (<= {value} (- {total} 1)))"
                            ));
                        }
                        out.push(format!(
                            "(=> {} (= {value} 0))",
                            self.forall_indices(&format!("(not {sel})"))
                        ));
                        out.push(format!(
                            "(=> {} (= {value} {total}))",
                            self.forall_indices(&sel)
                        ));
                        // Subset monotonicity rides as
                        // adjacent-tick instances in
                        // `aggregate_pair_asserts` (the
                        // forall-array form is measured to
                        // poison SAT legs: both engines
                        // Unknown on a minimal count
                        // mutation).
                    } else {
                        out.push(format!(
                            "(=> {} (= {value} 0))",
                            self.forall_indices(&format!("(= {sel} 0)"))
                        ));
                        out.push(format!(
                            "(forall ((hi Int)) (=> {} (<= {value} (* {total} hi))))",
                            self.forall_indices(&format!("(<= {sel} hi)"))
                        ));
                        out.push(format!(
                            "(forall ((lo Int)) (=> {} (>= {value} (* {total} lo))))",
                            self.forall_indices(&format!("(>= {sel} lo)"))
                        ));
                        // Generated instances at the bound
                        // terms the templates mention.
                        for cand in &features.bound_candidates {
                            let term = self.emit_scalar(cand, t)?;
                            out.push(format!(
                                "(=> {} (<= {value} (* {total} {term})))",
                                self.forall_indices(&format!("(<= {sel} {term})"))
                            ));
                            out.push(format!(
                                "(=> {} (>= {value} (* {total} {term})))",
                                self.forall_indices(&format!("(>= {sel} {term})"))
                            ));
                        }
                        // Pointwise-equal / delta lemmas ride
                        // as adjacent-tick instances in
                        // `aggregate_pair_asserts`, for the
                        // same measured reason as count
                        // subset monotonicity.
                    }
                }
            }
        }
        Ok(out)
    }

    /// Adjacent-tick instances of the cross-array
    /// aggregate lemmas: count subset monotonicity,
    /// sum pointwise-equal and delta bounds, between
    /// the family arrays at ticks `t` and `t + 1` (both
    /// directions). Every instance is a theorem of the
    /// intended reduction. The forall-array forms are
    /// deliberately not asserted: measured, they make
    /// both engines report Unknown on minimal aggregate
    /// SAT legs that the instances decide.
    fn aggregate_pair_asserts(&self, last: usize, features: &Features) -> Vec<String> {
        let mut out = Vec::new();
        let total = self.total_term();
        for (kind, field) in &features.aggregates {
            if !kind.abstracted() {
                continue;
            }
            let fun = format!("__aggfun_{}_{field}", kind.name());
            let app = |t: usize| -> String {
                let arr = smt_name(&format!("{field}@{t}"));
                if self.second_size_param.is_some() {
                    format!(
                        "({fun} {arr} {} {})",
                        self.size_term(),
                        self.second_size_term().unwrap_or_default()
                    )
                } else {
                    format!("({fun} {arr} {})", self.size_term())
                }
            };
            for t in 0..last {
                for (a, b) in [(t, t + 1), (t + 1, t)] {
                    let sel_a = self.lemma_select(&smt_name(&format!("{field}@{a}")));
                    let sel_b = self.lemma_select(&smt_name(&format!("{field}@{b}")));
                    match kind {
                        AggKind::Count => {
                            out.push(format!(
                                "(=> {} (<= {} {}))",
                                self.forall_indices(&format!("(=> {sel_a} {sel_b})")),
                                app(a),
                                app(b)
                            ));
                        }
                        AggKind::Sum => {
                            out.push(format!(
                                "(=> {} (= {} {}))",
                                self.forall_indices(&format!("(= {sel_a} {sel_b})")),
                                app(a),
                                app(b)
                            ));
                            out.push(format!(
                                "(forall ((d Int)) (=> {} \
                                 (<= (- {} {}) (* {total} d))))",
                                self.forall_indices(&format!("(<= (- {sel_b} {sel_a}) d)")),
                                app(b),
                                app(a)
                            ));
                            out.push(format!(
                                "(forall ((d Int)) (=> {} \
                                 (>= (- {} {}) (* {total} d))))",
                                self.forall_indices(&format!("(>= (- {sel_b} {sel_a}) d)")),
                                app(b),
                                app(a)
                            ));
                        }
                        AggKind::Any | AggKind::All => unreachable!(),
                    }
                }
            }
        }
        out
    }

    fn query_text(
        &self,
        last: usize,
        asserts: &[String],
        ground: bool,
        features: &Features,
    ) -> String {
        let mut out = self.declarations(last, ground, features);
        for a in asserts {
            out.push_str(&format!("(assert {a})\n"));
        }
        out.push_str("(check-sat)\n(get-model)\n");
        out
    }

    /// Domain + lengths + witness-index range asserts
    /// shared by every leg, with probe equations and
    /// aggregate definitions / lemmas per tick.
    fn frame_asserts(
        &self,
        last: usize,
        ground: bool,
        features: &Features,
    ) -> Result<Vec<String>, String> {
        let mut out = vec![format!("(>= {} 0)", self.size_term())];
        if let Some(m) = self.second_size_term() {
            out.push(format!("(>= {m} 0)"));
        }
        out.push(self.emit_scalar(&self.domain, 0)?);
        let nonempty = match self.second_size_term() {
            Some(m) => format!("(and (>= {} 1) (>= {m} 1))", self.size_term()),
            None => format!("(>= {} 1)", self.size_term()),
        };
        out.push(format!("(=> {nonempty} {})", self.witness_range()));
        out.extend(self.probe_asserts(last, ground, features));
        if !ground {
            for t in 0..=last {
                out.extend(self.aggregate_asserts(t, features)?);
            }
            out.extend(self.aggregate_pair_asserts(last, features));
        }
        Ok(out)
    }

    fn init_asserts(&self, ground: bool, features: &Features) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for (name, expr) in &self.scalar_init {
            out.push(format!(
                "(= {} {})",
                smt_name(&format!("{name}@0")),
                self.emit_scalar(expr, 0)?
            ));
        }
        for f in &self.fields {
            let eq = Expr::eq(Expr::var(&f.name, f.sort), f.init.clone());
            out.push(self.forall_cell(&eq, 0, ground, features)?);
            if !ground {
                out.extend(self.cell_instances(&eq, 0, ground, features)?);
            }
        }
        Ok(out)
    }

    /// Legal tick `t` -> `t+1`: scalar/cell constraints,
    /// scalar next, per-cell next for every cell.
    fn tick_asserts(
        &self,
        t: usize,
        ground: bool,
        features: &Features,
    ) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for c in &self.scalar_constraints {
            out.push(self.emit_scalar(c, t)?);
        }
        for c in &self.cell_constraints {
            out.push(self.forall_cell(c, t, ground, features)?);
            if !ground {
                out.extend(self.cell_instances(c, t, ground, features)?);
            }
        }
        for (name, expr) in &self.scalar_next {
            out.push(format!(
                "(= {} {})",
                smt_name(&format!("{name}@{}", t + 1)),
                self.emit_scalar(expr, t)?
            ));
        }
        for f in &self.fields {
            // Next value of the field at cell i[,j]: the
            // template reads current fields at @t; the
            // left-hand select is at @t+1, spelled
            // directly rather than through the template.
            if ground {
                out.push(format!(
                    "(=> {} (= {} {}))",
                    self.witness_range(),
                    smt_name(&format!("{}@{}", f.name, t + 1)),
                    self.emit_cell(&f.next, t, "__w", Some("__w2"), ground)?
                ));
            } else {
                let lhs = self.select_term(&f.name, t + 1, "i", Some("j"), ground);
                let body = format!(
                    "(= {lhs} {})",
                    self.emit_cell(&f.next, t, "i", Some("j"), ground)?
                );
                out.push(self.forall_indices(&body));
                // Distinguished instances at the witness
                // and neighbour positions.
                let positions = self.positions(features);
                for (idx, idx2) in &positions {
                    out.push(format!(
                        "(=> {} (= {} {}))",
                        self.cell_range(idx, idx2.as_deref()),
                        self.select_term(&f.name, t + 1, idx, idx2.as_deref(), ground),
                        self.emit_cell(&f.next, t, idx, idx2.as_deref(), ground)?
                    ));
                }
            }
        }
        Ok(out)
    }

    fn invariant_asserts(
        &self,
        prop: &StructuralProperty,
        t: usize,
        ground: bool,
        features: &Features,
    ) -> Result<Vec<String>, String> {
        let mut out = vec![
            self.emit_scalar(&prop.scalar_invariant, t)?,
            self.forall_cell(&prop.cell_invariant, t, ground, features)?,
        ];
        if !ground {
            out.extend(self.cell_instances(&prop.cell_invariant, t, ground, features)?);
        }
        Ok(out)
    }

    /// Negated invariant at tick `t`, at the witness
    /// cell: scalar violation, or a cell violation at
    /// `__w`[, `__w2`] (range-guarded for the empty
    /// family).
    fn invariant_violation(
        &self,
        prop: &StructuralProperty,
        t: usize,
        ground: bool,
    ) -> Result<String, String> {
        Ok(format!(
            "(or (not {}) (and {} (not {})))",
            self.emit_scalar(&prop.scalar_invariant, t)?,
            self.witness_range(),
            self.emit_cell(&prop.cell_invariant, t, "__w", Some("__w2"), ground)?
        ))
    }

    fn bad_assert(
        &self,
        prop: &StructuralProperty,
        t: usize,
        ground: bool,
    ) -> Result<String, String> {
        Ok(format!(
            "(or {} (and {} {}))",
            self.emit_scalar(&prop.scalar_bad, t)?,
            self.witness_range(),
            self.emit_cell(&prop.cell_bad, t, "__w", Some("__w2"), ground)?
        ))
    }

    fn not_bad_asserts(
        &self,
        prop: &StructuralProperty,
        t: usize,
        ground: bool,
        features: &Features,
    ) -> Result<Vec<String>, String> {
        let mut out = vec![
            format!("(not {})", self.emit_scalar(&prop.scalar_bad, t)?),
            self.forall_cell(&prop.cell_bad.clone().not(), t, ground, features)?,
        ];
        if !ground {
            out.extend(self.cell_instances(&prop.cell_bad.clone().not(), t, ground, features)?);
        }
        Ok(out)
    }
}

/// Collect Int subterms over `scalar_names` (parameters
/// / scalar state) plus constants, as bound-lemma
/// instance candidates. Subterms reading an index, a
/// field, an input, a neighbour, or an aggregate are
/// not scalar bound terms and are skipped whole.
fn collect_bound_candidates(
    e: &Expr,
    scalar_names: &BTreeSet<&str>,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<Expr>,
) {
    if out.len() >= 12 {
        return;
    }
    let mut vars = BTreeMap::new();
    if e.sort() == Sort::Int
        && collect_vars(e, &mut vars).is_ok()
        && vars.keys().all(|n| scalar_names.contains(n.as_str()))
    {
        let key = format!("{e:?}");
        if seen.insert(key) {
            out.push(e.clone());
        }
        // Still walk inside: a smaller bound term nested
        // in a larger one (LIMIT inside LIMIT + 1) is a
        // candidate in its own right.
    }
    match e {
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => collect_bound_candidates(a, scalar_names, seen, out),
        Expr::And(v) | Expr::Or(v) => {
            for e in v {
                collect_bound_candidates(e, scalar_names, seen, out);
            }
        }
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => {
            collect_bound_candidates(a, scalar_names, seen, out);
            collect_bound_candidates(b, scalar_names, seen, out);
        }
        Expr::Ite(c, a, b) => {
            collect_bound_candidates(c, scalar_names, seen, out);
            collect_bound_candidates(a, scalar_names, seen, out);
            collect_bound_candidates(b, scalar_names, seen, out);
        }
        _ => {}
    }
}

enum Discharge {
    /// At least one engine SAT. `pair` when the
    /// agreement policy is met with no UNSAT against;
    /// `disagreement` when another engine said UNSAT.
    /// A non-pair SAT is not a verdict by itself: it
    /// goes through concrete-instance confirmation.
    Sat {
        model: BTreeMap<String, u128>,
        pair: bool,
        disagreement: bool,
    },
    Unsat,
    Unknown,
}

fn discharge(
    sys: &StructuralSystem,
    options: &StructuralOptions,
    obligations: &mut Vec<StructuralObligation>,
    name: &'static str,
    last: usize,
    asserts: &[String],
    ground: bool,
    features: &Features,
) -> Result<Discharge, String> {
    let text = sys.query_text(last, asserts, ground, features);
    let results = options.solver.check_smtlib(&text, sys.needs(ground))?;
    Ok(discharge_outcome(options, obligations, name, results))
}

fn discharge_outcome(
    options: &StructuralOptions,
    obligations: &mut Vec<StructuralObligation>,
    name: &'static str,
    results: Vec<SolverResult>,
) -> Discharge {
    let need = match options.solver.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let outcome = if sat >= 1 {
        Discharge::Sat {
            model: results
                .iter()
                .filter_map(|r| r.model().cloned())
                .next()
                .unwrap_or_default(),
            pair: sat >= need && unsat == 0,
            disagreement: unsat > 0,
        }
    } else if unsat >= need {
        Discharge::Unsat
    } else {
        Discharge::Unknown
    };
    obligations.push(StructuralObligation { name, results });
    outcome
}

fn domain_leg(
    sys: &StructuralSystem,
    options: &StructuralOptions,
    obligations: &mut Vec<StructuralObligation>,
) -> Result<Option<bool>, String> {
    let mut asserts = vec![format!("(>= {} 0)", sys.size_term())];
    if let Some(m) = sys.second_size_term() {
        asserts.push(format!("(>= {m} 0)"));
    }
    asserts.push(sys.emit_scalar(&sys.domain, 0)?);
    // Domain satisfiability is a scalar query; a single
    // SAT model is a domain witness, pair or not, and
    // UNSAT must meet the agreement policy.
    match discharge(
        sys,
        options,
        obligations,
        "domain",
        0,
        &asserts,
        true,
        &Features::default(),
    )? {
        Discharge::Sat { disagreement, .. } => Ok(if disagreement { None } else { Some(true) }),
        Discharge::Unsat => Ok(Some(false)),
        Discharge::Unknown => Ok(None),
    }
}

// ---- concrete replay ----

struct ModelView {
    size: i128,
    second_size: Option<i128>,
    parameters: BTreeMap<String, u128>,
    index: i128,
    index2: i128,
}

impl ModelView {
    /// A witness cell exists (both sizes `>= 1`).
    fn in_range(&self) -> bool {
        self.size >= 1 && self.second_size.map_or(true, |m| m >= 1)
    }
    /// Instantiation values naming this size/parameter
    /// point.
    fn values(&self, sys: &StructuralSystem) -> BTreeMap<String, u128> {
        let mut values = self.parameters.clone();
        values.insert(sys.size_param.clone(), self.size as u128);
        if let (Some(name), Some(m)) = (&sys.second_size_param, self.second_size) {
            values.insert(name.clone(), m as u128);
        }
        values
    }
}

fn model_view(sys: &StructuralSystem, model: &BTreeMap<String, u128>) -> Result<ModelView, String> {
    let size = model.get(&sys.size_param).map(|v| *v as i128).unwrap_or(0);
    if size < 0 {
        return Err(format!("witness length {size} is negative"));
    }
    let second_size = match &sys.second_size_param {
        Some(name) => {
            let m = model.get(name).map(|v| *v as i128).unwrap_or(0);
            if m < 0 {
                return Err(format!("witness second length {m} is negative"));
            }
            Some(m)
        }
        None => None,
    };
    let parameters = sys
        .params
        .iter()
        .map(|p| (p.name.clone(), model.get(&p.name).copied().unwrap_or(0)))
        .collect::<BTreeMap<_, _>>();
    let mut env = parameters.clone();
    env.insert(sys.size_param.clone(), size as u128);
    if let (Some(name), Some(m)) = (&sys.second_size_param, second_size) {
        env.insert(name.clone(), m as u128);
    }
    if sys.domain.eval(&env) == 0 {
        return Err("witness sizes/parameters lie outside the domain".into());
    }
    let index = model.get("__w").map(|v| *v as i128).unwrap_or(0);
    let index2 = model.get("__w2").map(|v| *v as i128).unwrap_or(0);
    let view = ModelView {
        size,
        second_size,
        parameters,
        index,
        index2,
    };
    if view.in_range() {
        if !(0 <= index && index < size) {
            return Err(format!(
                "witness index {index} outside the family of length {size}"
            ));
        }
        if let Some(m) = second_size {
            if !(0 <= index2 && index2 < m) {
                return Err(format!(
                    "witness second index {index2} outside the family of \\
                     second length {m}"
                ));
            }
        }
    }
    Ok(view)
}

fn values_at(vars: &[Var], model: &BTreeMap<String, u128>, t: usize) -> BTreeMap<String, u128> {
    vars.iter()
        .map(|v| {
            (
                v.name.clone(),
                model.get(&format!("{}@{t}", v.name)).copied().unwrap_or(0),
            )
        })
        .collect()
}

fn cell_values_at(
    sys: &StructuralSystem,
    model: &BTreeMap<String, u128>,
    t: usize,
) -> (BTreeMap<String, u128>, BTreeMap<String, u128>) {
    let state = sys
        .fields
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                model
                    .get(&format!("__cell_{}@{t}", f.name))
                    .copied()
                    .unwrap_or(0),
            )
        })
        .collect();
    let inputs = sys
        .family_inputs
        .iter()
        .map(|v| {
            (
                v.name.clone(),
                model
                    .get(&format!("__cellin_{}@{t}", v.name))
                    .copied()
                    .unwrap_or(0),
            )
        })
        .collect();
    (state, inputs)
}

/// Neighbour values at tick `t`, split field / input,
/// keyed `<base>@<dir>`.
fn neighbour_values_at(
    sys: &StructuralSystem,
    features: &Features,
    model: &BTreeMap<String, u128>,
    t: usize,
) -> (BTreeMap<String, u128>, BTreeMap<String, u128>) {
    let mut state = BTreeMap::new();
    let mut inputs = BTreeMap::new();
    for (base, dir) in &features.neighbours {
        let value = model
            .get(&format!("__nbr_{}_{base}@{t}", dir.name()))
            .copied()
            .unwrap_or(0);
        if sys.fields.iter().any(|f| &f.name == base) {
            state.insert(format!("{base}@{}", dir.name()), value);
        } else {
            inputs.insert(format!("{base}@{}", dir.name()), value);
        }
    }
    (state, inputs)
}

/// Aggregate values at tick `t`, keyed
/// `__agg_<kind>_<field>`.
fn aggregate_values_at(
    features: &Features,
    model: &BTreeMap<String, u128>,
    t: usize,
) -> BTreeMap<String, u128> {
    features
        .aggregates
        .iter()
        .map(|(kind, field)| {
            (
                format!("__agg_{}_{field}", kind.name()),
                model
                    .get(&format!("__aggprobe_{}_{field}@{t}", kind.name()))
                    .copied()
                    .unwrap_or(0),
            )
        })
        .collect()
}

/// Template evaluation environment at tick `t`: sizes,
/// parameters, indices, scalar state/inputs, witness
/// cell fields/inputs, neighbour values, aggregate
/// values -- everything a template in any scope reads.
fn env_at(
    sys: &StructuralSystem,
    features: &Features,
    view: &ModelView,
    model: &BTreeMap<String, u128>,
    t: usize,
) -> BTreeMap<String, u128> {
    let mut env = view.parameters.clone();
    env.insert(sys.size_param.clone(), view.size as u128);
    if let (Some(name), Some(m)) = (&sys.second_size_param, view.second_size) {
        env.insert(name.clone(), m as u128);
    }
    env.insert(STRUCTURAL_INDEX.to_string(), view.index as u128);
    if sys.second_size_param.is_some() {
        env.insert(STRUCTURAL_INDEX2.to_string(), view.index2 as u128);
    }
    env.extend(values_at(&sys.scalar_state, model, t));
    env.extend(values_at(&sys.shared_inputs, model, t));
    let (cell_state, cell_inputs) = cell_values_at(sys, model, t);
    env.extend(cell_state);
    env.extend(cell_inputs);
    let (nbr_state, nbr_inputs) = neighbour_values_at(sys, features, model, t);
    env.extend(nbr_state);
    env.extend(nbr_inputs);
    env.extend(aggregate_values_at(features, model, t));
    env
}

fn replay_witness(
    sys: &StructuralSystem,
    leg: &'static str,
    prop: &StructuralProperty,
    model: &BTreeMap<String, u128>,
    features: &Features,
) -> Result<StructuralWitness, String> {
    let view = model_view(sys, model)?;
    let scalar_state = values_at(&sys.scalar_state, model, 0);
    let shared_inputs = values_at(&sys.shared_inputs, model, 0);
    let (cell_state, cell_inputs) = cell_values_at(sys, model, 0);
    let (cell_next, _) = cell_values_at(sys, model, 1);
    let scalar_next = values_at(&sys.scalar_state, model, 1);
    let (neighbour_state, neighbour_inputs) = neighbour_values_at(sys, features, model, 0);
    let (neighbour_next, _) = neighbour_values_at(sys, features, model, 1);
    let env = env_at(sys, features, &view, model, 0);
    let in_range = view.in_range();
    let witness = |cell: bool| StructuralWitness {
        leg,
        size: view.size,
        second_size: view.second_size,
        parameters: view.parameters.clone(),
        index: if cell { Some(view.index) } else { None },
        index2: if cell && sys.second_size_param.is_some() {
            Some(view.index2)
        } else {
            None
        },
        scalar_state: scalar_state.clone(),
        shared_inputs: shared_inputs.clone(),
        cell_state: cell_state.clone(),
        cell_inputs: cell_inputs.clone(),
        cell_next: cell_next.clone(),
        neighbour_state: neighbour_state.clone(),
        neighbour_inputs: neighbour_inputs.clone(),
        neighbour_next: neighbour_next.clone(),
        aggregates: aggregate_values_at(features, model, 0),
        aggregates_next: aggregate_values_at(features, model, 1),
        model: model.clone(),
    };
    match leg {
        "base" => {
            for (name, expr) in &sys.scalar_init {
                if expr.eval(&env) != scalar_state[name] {
                    return Err(format!(
                        "base witness scalar init of `{name}` disagrees with the model"
                    ));
                }
            }
            let scalar_violated = prop.scalar_invariant.eval(&env) == 0;
            let mut cell_violated = false;
            if in_range {
                for f in &sys.fields {
                    if f.init.eval(&env) != cell_state[&f.name] {
                        return Err(format!(
                            "base witness cell init of `{}` disagrees with the model",
                            f.name
                        ));
                    }
                }
                cell_violated = prop.cell_invariant.eval(&env) == 0;
            }
            if !scalar_violated && !cell_violated {
                return Err("base witness satisfies the invariant".into());
            }
            Ok(witness(cell_violated))
        }
        "safety" | "step" => {
            if prop.scalar_invariant.eval(&env) == 0 {
                return Err("witness scalar state violates the invariant".into());
            }
            if in_range && prop.cell_invariant.eval(&env) == 0 {
                return Err("witness cell violates the invariant".into());
            }
            for c in &sys.scalar_constraints {
                if c.eval(&env) == 0 {
                    return Err("witness tick violates a scalar legality constraint".into());
                }
            }
            if in_range {
                for c in &sys.cell_constraints {
                    if c.eval(&env) == 0 {
                        return Err("witness cell violates a cell legality constraint".into());
                    }
                }
            }
            for (name, expr) in &sys.scalar_next {
                if expr.eval(&env) != scalar_next[name] {
                    return Err(format!(
                        "witness scalar next of `{name}` disagrees with the model"
                    ));
                }
            }
            if in_range {
                for f in &sys.fields {
                    if f.next.eval(&env) != cell_next[&f.name] {
                        return Err(format!(
                            "witness cell next of `{}` disagrees with the model",
                            f.name
                        ));
                    }
                }
            }
            let scalar_bad = prop.scalar_bad.eval(&env) != 0;
            let cell_bad = in_range && prop.cell_bad.eval(&env) != 0;
            if leg == "safety" {
                if !scalar_bad && !cell_bad {
                    return Err("safety witness tick is not bad".into());
                }
                return Ok(witness(cell_bad));
            }
            if scalar_bad || cell_bad {
                return Err("step witness tick is bad".into());
            }
            // Next-boundary environment: state / neighbour
            // fields / aggregates at tick 1, inputs still
            // the tick-0 inputs (the invariant reads no
            // inputs, but keep the environment exact).
            let mut next_env = env_at(sys, features, &view, model, 1);
            for (name, value) in &shared_inputs {
                next_env.insert(name.clone(), *value);
            }
            for (name, value) in &cell_inputs {
                next_env.insert(name.clone(), *value);
            }
            for (name, value) in &neighbour_inputs {
                next_env.insert(name.clone(), *value);
            }
            let scalar_violated = prop.scalar_invariant.eval(&next_env) == 0;
            let cell_violated = in_range && prop.cell_invariant.eval(&next_env) == 0;
            if !scalar_violated && !cell_violated {
                return Err("step witness next state satisfies the invariant".into());
            }
            Ok(witness(cell_violated))
        }
        other => Err(format!("unknown leg `{other}`")),
    }
}

// ---- concrete-instance confirmation ----

/// Cell-count cap for the concrete-instance witness
/// confirmation. The expansion cap is
/// [`STRUCTURAL_INSTANTIATE_CAP`]; the confirmation
/// query is a ground leg over every cell, so it caps
/// lower and names the boundary in the `Unknown`.
const STRUCTURAL_CONFIRM_CAP: u128 = 256;

/// Ground leg query over the concrete instantiation at
/// `values`: base / safety / step leg, or the BMC
/// unrolling when `leg` is `"bmc"` (depth ticks).
/// Aggregates expand exactly in the instantiation, so
/// a pair-confirmed SAT here is a real instance of the
/// leg failing inside the domain.
fn concrete_leg_query(
    sys: &StructuralSystem,
    prop: &StructuralProperty,
    leg: &str,
    depth: usize,
    values: &BTreeMap<String, u128>,
) -> Result<(String, QueryNeeds), String> {
    let ts = sys.instantiate(values)?;
    let (invariant, bad) = sys.instantiated_property(values, prop)?;
    let last = match leg {
        "base" => 0,
        "safety" | "step" => 1,
        "bmc" => depth,
        other => return Err(format!("unknown leg `{other}`")),
    };
    let bv = ts
        .state
        .iter()
        .chain(ts.inputs.iter())
        .any(|v| matches!(v.sort, Sort::Bv(_)));
    let needs = QueryNeeds {
        lia: true,
        bv,
        quantified: false,
        mutual_rec: false,
        datatypes: false,
        fp: false,
        arrays: false,
    };
    let mut out = format!("(set-logic {})\n", needs.logic_name());
    for t in 0..=last {
        for v in ts.state.iter().chain(ts.inputs.iter()) {
            out.push_str(&format!(
                "(declare-const {} {})\n",
                smt_name(&format!("{}@{t}", v.name)),
                v.sort.smt()
            ));
        }
    }
    let emit_at = |e: &Expr, t: usize| -> Result<String, String> {
        emit(e, &|n| Some(smt_name(&format!("{n}@{t}"))))
    };
    let mut asserts: Vec<String> = Vec::new();
    let init_asserts = |asserts: &mut Vec<String>| -> Result<(), String> {
        for (name, expr) in &ts.init {
            asserts.push(format!(
                "(= {} {})",
                smt_name(&format!("{name}@0")),
                emit_at(expr, 0)?
            ));
        }
        Ok(())
    };
    let tick_asserts = |asserts: &mut Vec<String>, t: usize| -> Result<(), String> {
        for c in &ts.constraints {
            asserts.push(emit_at(c, t)?);
        }
        for (name, expr) in &ts.next_state {
            asserts.push(format!(
                "(= {} {})",
                smt_name(&format!("{name}@{}", t + 1)),
                emit_at(expr, t)?
            ));
        }
        Ok(())
    };
    match leg {
        "base" => {
            init_asserts(&mut asserts)?;
            asserts.push(format!("(not {})", emit_at(&invariant, 0)?));
        }
        "safety" => {
            asserts.push(emit_at(&invariant, 0)?);
            tick_asserts(&mut asserts, 0)?;
            asserts.push(emit_at(&bad, 0)?);
        }
        "step" => {
            asserts.push(emit_at(&invariant, 0)?);
            tick_asserts(&mut asserts, 0)?;
            asserts.push(format!("(not {})", emit_at(&bad, 0)?));
            asserts.push(format!("(not {})", emit_at(&invariant, 1)?));
        }
        "bmc" => {
            init_asserts(&mut asserts)?;
            for t in 0..depth {
                tick_asserts(&mut asserts, t)?;
            }
            let bads: Result<Vec<String>, String> = (0..depth).map(|t| emit_at(&bad, t)).collect();
            asserts.push(format!("(or {})", bads?.join(" ")));
        }
        _ => unreachable!(),
    }
    for a in &asserts {
        out.push_str(&format!("(assert {a})\n"));
    }
    out.push_str("(check-sat)\n(get-model)\n");
    Ok((out, needs))
}

/// Rebuild an abstract-shaped model map from a concrete
/// instance model, distinguished at cell `(i, j)`:
/// probe values are the concrete cell / clamped
/// neighbour values, aggregate probes the exact
/// concrete reductions. `replay_witness` /
/// `replay_counterexample` then check the concrete
/// witness through exactly the abstract replay path.
fn synthetic_model(
    sys: &StructuralSystem,
    features: &Features,
    view: &ModelView,
    concrete: &BTreeMap<String, u128>,
    i: u128,
    j: u128,
    last: usize,
) -> BTreeMap<String, u128> {
    let size = view.size as u128;
    let second = view.second_size.map(|m| m as u128).unwrap_or(1);
    let mut model = view.values(sys);
    model.insert("__w".to_string(), i);
    model.insert("__w2".to_string(), j);
    let at = |name: &str, t: usize| -> u128 {
        concrete.get(&format!("{name}@{t}")).copied().unwrap_or(0)
    };
    for t in 0..=last {
        for v in sys.scalar_state.iter().chain(sys.shared_inputs.iter()) {
            model.insert(format!("{}@{t}", v.name), at(&v.name, t));
        }
        for f in &sys.fields {
            model.insert(
                format!("__cell_{}@{t}", f.name),
                at(&sys.cell_name(&f.name, i, j), t),
            );
        }
        for v in &sys.family_inputs {
            model.insert(
                format!("__cellin_{}@{t}", v.name),
                at(&sys.cell_name(&v.name, i, j), t),
            );
        }
        let prev = i.saturating_sub(1);
        let next = if i + 1 < size { i + 1 } else { i };
        let left = j.saturating_sub(1);
        let right = if j + 1 < second { j + 1 } else { j };
        for (base, dir) in &features.neighbours {
            let (ni, nj) = match dir {
                Dir::Prev => (prev, j),
                Dir::Next => (next, j),
                Dir::Left => (i, left),
                Dir::Right => (i, right),
            };
            model.insert(
                format!("__nbr_{}_{base}@{t}", dir.name()),
                at(&sys.cell_name(base, ni, nj), t),
            );
        }
        for (kind, field) in &features.aggregates {
            let cells = StructuralSystem::cells(size, second);
            let value = match kind {
                AggKind::Sum => cells
                    .iter()
                    .map(|&(ci, cj)| at(&sys.cell_name(field, ci, cj), t) as i128)
                    .sum::<i128>() as u128,
                AggKind::Count => cells
                    .iter()
                    .filter(|&&(ci, cj)| at(&sys.cell_name(field, ci, cj), t) != 0)
                    .count() as u128,
                AggKind::Any => cells
                    .iter()
                    .any(|&(ci, cj)| at(&sys.cell_name(field, ci, cj), t) != 0)
                    as u128,
                AggKind::All => cells
                    .iter()
                    .all(|&(ci, cj)| at(&sys.cell_name(field, ci, cj), t) != 0)
                    as u128,
            };
            model.insert(format!("__aggprobe_{}_{field}@{t}", kind.name()), value);
        }
    }
    model
}

/// Discharge the concrete instance leg pair-required;
/// `Some(model)` only on a pair-confirmed SAT.
fn concrete_leg_model(
    sys: &StructuralSystem,
    prop: &StructuralProperty,
    leg: &'static str,
    depth: usize,
    values: &BTreeMap<String, u128>,
    options: &StructuralOptions,
    obligations: &mut Vec<StructuralObligation>,
) -> Result<Option<BTreeMap<String, u128>>, String> {
    let (text, needs) = concrete_leg_query(sys, prop, leg, depth, values)?;
    let results = options.solver.check_smtlib(&text, needs)?;
    let name: &'static str = match leg {
        "base" => "base-instance",
        "safety" => "safety-instance",
        "step" => "step-instance",
        _ => "bmc-instance",
    };
    match discharge_outcome(options, obligations, name, results) {
        Discharge::Sat {
            model, pair: true, ..
        } => Ok(Some(model)),
        _ => Ok(None),
    }
}

/// Sizes to try for concrete-instance confirmation:
/// the abstract model's size first (when within the
/// confirmation cap), then a small-size search -- an
/// abstract model may name a huge family (measured:
/// `N = 18460` on a one-cell count mutation) while the
/// leg already fails at a small instance. Any
/// in-domain instance whose leg pair-confirms SAT
/// proves the leg fails, so the search is sound; it is
/// bounded and named in the `Unknown` when it does not
/// confirm.
fn confirmation_sizes(sys: &StructuralSystem, view: &ModelView) -> Vec<(u128, u128)> {
    let second = view.second_size.map(|m| m as u128).unwrap_or(1);
    let mut out: Vec<(u128, u128)> = Vec::new();
    let cells = (view.size as u128).checked_mul(second).unwrap_or(u128::MAX);
    if cells <= STRUCTURAL_CONFIRM_CAP {
        out.push((view.size as u128, second));
    }
    let small: &[(u128, u128)] = if sys.second_size_param.is_some() {
        &[
            (1, 1),
            (2, 1),
            (1, 2),
            (2, 2),
            (3, 1),
            (1, 3),
            (3, 3),
            (4, 1),
            (1, 4),
        ]
    } else {
        &[(1, 1), (2, 1), (3, 1), (4, 1)]
    };
    for &size in small {
        if !out.contains(&size) {
            out.push(size);
        }
    }
    out
}

/// Confirm an abstract SAT leg concretely and rebuild
/// the witness from the concrete model. `None` (with
/// the reason appended to `why`) when no tried instance
/// pair-confirms SAT or no cell replays.
#[allow(clippy::too_many_arguments)]
fn confirm_witness(
    sys: &StructuralSystem,
    prop: &StructuralProperty,
    leg: &'static str,
    abstract_model: &BTreeMap<String, u128>,
    features: &Features,
    options: &StructuralOptions,
    obligations: &mut Vec<StructuralObligation>,
    why: &mut String,
) -> Result<Option<StructuralWitness>, String> {
    let view = match model_view(sys, abstract_model) {
        Ok(view) => view,
        Err(e) => {
            why.push_str(&format!("; abstract witness unusable ({e})"));
            return Ok(None);
        }
    };
    for (size, second) in confirmation_sizes(sys, &view) {
        let trial = ModelView {
            size: size as i128,
            second_size: view.second_size.map(|_| second as i128),
            parameters: view.parameters.clone(),
            index: 0,
            index2: 0,
        };
        let values = trial.values(sys);
        // An instance outside the domain is not a
        // confirmation candidate; skip it by name of the
        // instantiation refusal, other errors propagate.
        let concrete = match concrete_leg_model(sys, prop, leg, 0, &values, options, obligations) {
            Ok(concrete) => concrete,
            Err(e) if e.contains("outside the domain") => continue,
            Err(e) => return Err(e),
        };
        let Some(concrete) = concrete else {
            continue;
        };
        let positions = StructuralSystem::cells(size, second);
        let positions = if positions.is_empty() {
            vec![(0, 0)]
        } else {
            positions
        };
        for (i, j) in positions {
            let synthetic = synthetic_model(sys, features, &trial, &concrete, i, j, 1);
            if let Ok(witness) = replay_witness(sys, leg, prop, &synthetic, features) {
                return Ok(Some(witness));
            }
        }
    }
    why.push_str(
        "; concrete-instance confirmation (model size within cap, then \
         small-size search) did not pair-confirm SAT",
    );
    Ok(None)
}

/// Prove safety for every family size in the domain
/// by induction. Solver configuration from the
/// environment; see [`prove_safety_structural_with`].
pub fn prove_safety_structural(
    sys: &StructuralSystem,
    prop: &StructuralProperty,
) -> Result<StructuralReport, String> {
    let mut options = StructuralOptions::default();
    options.solver = SolverConfig::from_env()?;
    prove_safety_structural_with(sys, prop, &options)
}

/// [`prove_safety_structural`] with explicit options.
pub fn prove_safety_structural_with(
    sys: &StructuralSystem,
    prop: &StructuralProperty,
    options: &StructuralOptions,
) -> Result<StructuralReport, String> {
    options.solver.check_shape()?;
    sys.validate()?;
    sys.validate_property(prop)?;
    let ground = sys.ground_for(prop);
    let features = sys.features(prop);
    let mut obligations = Vec::new();
    let report =
        |verdict: StructuralVerdict, obligations: Vec<StructuralObligation>| StructuralReport {
            verdict,
            size_param: sys.size_param.clone(),
            second_size_param: sys.second_size_param.clone(),
            parameters: sys.params.clone(),
            obligations,
            assumptions: sys.assumptions(),
            solver_description: options.solver.describe(),
        };
    match domain_leg(sys, options, &mut obligations)? {
        Some(true) => {}
        Some(false) => return Ok(report(StructuralVerdict::VacuousDomain, obligations)),
        None => {
            return Ok(report(
                StructuralVerdict::Unknown(
                    "domain leg undecided under the agreement policy".into(),
                ),
                obligations,
            ))
        }
    }
    // base: domain /\ init /\ !invariant(witness)
    let mut asserts = sys.frame_asserts(0, ground, &features)?;
    asserts.extend(sys.init_asserts(ground, &features)?);
    asserts.push(sys.invariant_violation(prop, 0, ground)?);
    if let Some(verdict) = leg_verdict(
        sys,
        prop,
        "base",
        0,
        &asserts,
        ground,
        &features,
        options,
        &mut obligations,
    )? {
        return Ok(report(verdict, obligations));
    }
    // safety: domain /\ invariant /\ tick /\ bad(witness)
    let mut asserts = sys.frame_asserts(1, ground, &features)?;
    asserts.extend(sys.invariant_asserts(prop, 0, ground, &features)?);
    asserts.extend(sys.tick_asserts(0, ground, &features)?);
    asserts.push(sys.bad_assert(prop, 0, ground)?);
    if let Some(verdict) = leg_verdict(
        sys,
        prop,
        "safety",
        1,
        &asserts,
        ground,
        &features,
        options,
        &mut obligations,
    )? {
        return Ok(report(verdict, obligations));
    }
    // step: domain /\ invariant /\ tick /\ !bad
    //       /\ !invariant-next(witness)
    let mut asserts = sys.frame_asserts(1, ground, &features)?;
    asserts.extend(sys.invariant_asserts(prop, 0, ground, &features)?);
    asserts.extend(sys.tick_asserts(0, ground, &features)?);
    asserts.extend(sys.not_bad_asserts(prop, 0, ground, &features)?);
    asserts.push(sys.invariant_violation(prop, 1, ground)?);
    match leg_verdict(
        sys,
        prop,
        "step",
        1,
        &asserts,
        ground,
        &features,
        options,
        &mut obligations,
    )? {
        Some(verdict) => Ok(report(verdict, obligations)),
        None => Ok(report(StructuralVerdict::Proven, obligations)),
    }
}

/// Discharge one induction leg. `None` is a
/// pair-confirmed UNSAT (the leg holds); `Some` is the
/// terminal verdict: `NotProven` only on a replayed
/// pair-confirmed witness or a concrete-instance
/// confirmation, otherwise `Unknown` named.
#[allow(clippy::too_many_arguments)]
fn leg_verdict(
    sys: &StructuralSystem,
    prop: &StructuralProperty,
    leg: &'static str,
    last: usize,
    asserts: &[String],
    ground: bool,
    features: &Features,
    options: &StructuralOptions,
    obligations: &mut Vec<StructuralObligation>,
) -> Result<Option<StructuralVerdict>, String> {
    match discharge(
        sys,
        options,
        obligations,
        leg,
        last,
        asserts,
        ground,
        features,
    )? {
        Discharge::Unsat => Ok(None),
        Discharge::Unknown => Ok(Some(StructuralVerdict::Unknown(format!(
            "{leg} leg undecided under the agreement policy"
        )))),
        Discharge::Sat {
            model,
            pair,
            disagreement,
        } => {
            let replay = replay_witness(sys, leg, prop, &model, features);
            if pair && !features.has_abstracted_aggregate() {
                if let Ok(witness) = replay {
                    return Ok(Some(StructuralVerdict::NotProven(witness)));
                }
            }
            let mut why = if disagreement {
                format!("{leg} leg engines disagree (SAT against UNSAT)")
            } else if !pair {
                format!(
                    "{leg} leg SAT not pair-confirmed (quantified-array \\
                     incompleteness)"
                )
            } else if features.has_abstracted_aggregate() {
                format!(
                    "{leg} leg SAT under the sum/count aggregate \\
                     abstraction, whose witness need not correspond to a \\
                     concrete family"
                )
            } else {
                format!("{leg} leg SAT but witness did not replay")
            };
            if let Err(e) = &replay {
                why.push_str(&format!("; abstract replay: {e}"));
            }
            match confirm_witness(
                sys,
                prop,
                leg,
                &model,
                features,
                options,
                obligations,
                &mut why,
            )? {
                Some(witness) => Ok(Some(StructuralVerdict::NotProven(witness))),
                None => Ok(Some(StructuralVerdict::Unknown(why))),
            }
        }
    }
}

/// Bounded structural check: no bad tick within
/// `depth` ticks for any family size in the domain,
/// or a replayed counterexample naming the sizes and
/// bad cell. Solver configuration from the
/// environment.
pub fn check_structural_bmc(
    sys: &StructuralSystem,
    depth: usize,
    prop: &StructuralProperty,
) -> Result<StructuralBmcReport, String> {
    let mut options = StructuralOptions::default();
    options.solver = SolverConfig::from_env()?;
    check_structural_bmc_with(sys, depth, prop, &options)
}

/// [`check_structural_bmc`] with explicit options.
pub fn check_structural_bmc_with(
    sys: &StructuralSystem,
    depth: usize,
    prop: &StructuralProperty,
    options: &StructuralOptions,
) -> Result<StructuralBmcReport, String> {
    if depth == 0 || depth > 128 {
        return Err(refuse(format!("BMC depth {depth} outside 1..=128")));
    }
    options.solver.check_shape()?;
    sys.validate()?;
    sys.validate_property(prop)?;
    let ground = sys.ground_for(prop);
    let features = sys.features(prop);
    let mut obligations = Vec::new();
    let report = |verdict: StructuralBmcVerdict, obligations: Vec<StructuralObligation>| {
        StructuralBmcReport {
            verdict,
            depth,
            size_param: sys.size_param.clone(),
            second_size_param: sys.second_size_param.clone(),
            parameters: sys.params.clone(),
            obligations,
            assumptions: sys.assumptions(),
            solver_description: options.solver.describe(),
        }
    };
    match domain_leg(sys, options, &mut obligations)? {
        Some(true) => {}
        Some(false) => return Ok(report(StructuralBmcVerdict::VacuousDomain, obligations)),
        None => {
            return Ok(report(
                StructuralBmcVerdict::Unknown(
                    "domain leg undecided under the agreement policy".into(),
                ),
                obligations,
            ))
        }
    }
    let mut asserts = sys.frame_asserts(depth, ground, &features)?;
    asserts.extend(sys.init_asserts(ground, &features)?);
    for t in 0..depth {
        asserts.extend(sys.tick_asserts(t, ground, &features)?);
    }
    let bads: Result<Vec<String>, String> = (0..depth)
        .map(|t| sys.bad_assert(prop, t, ground))
        .collect();
    asserts.push(format!("(or {})", bads?.join(" ")));
    let verdict = match discharge(
        sys,
        options,
        &mut obligations,
        "bmc",
        depth,
        &asserts,
        ground,
        &features,
    )? {
        Discharge::Unsat => StructuralBmcVerdict::NoBadWithinBound,
        Discharge::Unknown => {
            StructuralBmcVerdict::Unknown("BMC leg undecided under the agreement policy".into())
        }
        Discharge::Sat {
            model,
            pair,
            disagreement,
        } => {
            let replay = replay_counterexample(sys, depth, prop, &model, &features);
            if pair && !features.has_abstracted_aggregate() {
                if let Ok(cex) = replay {
                    return Ok(report(
                        StructuralBmcVerdict::Counterexample(cex),
                        obligations,
                    ));
                }
            }
            let mut why = if disagreement {
                "BMC leg engines disagree (SAT against UNSAT)".to_string()
            } else if !pair {
                "BMC leg SAT not pair-confirmed (quantified-array \
                 incompleteness)"
                    .to_string()
            } else if features.has_abstracted_aggregate() {
                "BMC leg SAT under the sum/count aggregate abstraction, \
                 whose witness need not correspond to a concrete family"
                    .to_string()
            } else {
                "BMC leg SAT but counterexample did not replay".to_string()
            };
            if let Err(e) = &replay {
                why.push_str(&format!("; abstract replay: {e}"));
            }
            match confirm_counterexample(
                sys,
                prop,
                depth,
                &model,
                &features,
                options,
                &mut obligations,
                &mut why,
            )? {
                Some(cex) => StructuralBmcVerdict::Counterexample(cex),
                None => StructuralBmcVerdict::Unknown(why),
            }
        }
    };
    Ok(report(verdict, obligations))
}

/// BMC counterpart of [`confirm_witness`].
#[allow(clippy::too_many_arguments)]
fn confirm_counterexample(
    sys: &StructuralSystem,
    prop: &StructuralProperty,
    depth: usize,
    abstract_model: &BTreeMap<String, u128>,
    features: &Features,
    options: &StructuralOptions,
    obligations: &mut Vec<StructuralObligation>,
    why: &mut String,
) -> Result<Option<StructuralCounterexample>, String> {
    let view = match model_view(sys, abstract_model) {
        Ok(view) => view,
        Err(e) => {
            why.push_str(&format!("; abstract witness unusable ({e})"));
            return Ok(None);
        }
    };
    for (size, second) in confirmation_sizes(sys, &view) {
        let trial = ModelView {
            size: size as i128,
            second_size: view.second_size.map(|_| second as i128),
            parameters: view.parameters.clone(),
            index: 0,
            index2: 0,
        };
        let values = trial.values(sys);
        let concrete =
            match concrete_leg_model(sys, prop, "bmc", depth, &values, options, obligations) {
                Ok(concrete) => concrete,
                Err(e) if e.contains("outside the domain") => continue,
                Err(e) => return Err(e),
            };
        let Some(concrete) = concrete else {
            continue;
        };
        let positions = StructuralSystem::cells(size, second);
        let positions = if positions.is_empty() {
            vec![(0, 0)]
        } else {
            positions
        };
        for (i, j) in positions {
            let synthetic = synthetic_model(sys, features, &trial, &concrete, i, j, depth);
            if let Ok(cex) = replay_counterexample(sys, depth, prop, &synthetic, features) {
                return Ok(Some(cex));
            }
        }
    }
    why.push_str(
        "; concrete-instance confirmation (model size within cap, then \
         small-size search) did not pair-confirm SAT",
    );
    Ok(None)
}

fn replay_counterexample(
    sys: &StructuralSystem,
    depth: usize,
    prop: &StructuralProperty,
    model: &BTreeMap<String, u128>,
    features: &Features,
) -> Result<StructuralCounterexample, String> {
    let view = model_view(sys, model)?;
    let in_range = view.in_range();
    let mut scalar_states = Vec::new();
    let mut shared_inputs = Vec::new();
    let mut cell_states = Vec::new();
    let mut cell_inputs = Vec::new();
    let mut neighbour_states = Vec::new();
    let mut neighbour_inputs = Vec::new();
    let mut aggregates = Vec::new();
    for t in 0..=depth {
        scalar_states.push(values_at(&sys.scalar_state, model, t));
        let (state, inputs) = cell_values_at(sys, model, t);
        cell_states.push(state);
        let (nbr_state, nbr_inputs) = neighbour_values_at(sys, features, model, t);
        neighbour_states.push(nbr_state);
        aggregates.push(aggregate_values_at(features, model, t));
        if t < depth {
            shared_inputs.push(values_at(&sys.shared_inputs, model, t));
            cell_inputs.push(inputs);
            neighbour_inputs.push(nbr_inputs);
        }
    }
    // Init replay.
    let env0 = env_at(sys, features, &view, model, 0);
    for (name, expr) in &sys.scalar_init {
        if expr.eval(&env0) != scalar_states[0][name] {
            return Err(format!(
                "counterexample scalar init of `{name}` disagrees with the model"
            ));
        }
    }
    if in_range {
        for f in &sys.fields {
            if f.init.eval(&env0) != cell_states[0][&f.name] {
                return Err(format!(
                    "counterexample cell init of `{}` disagrees with the model",
                    f.name
                ));
            }
        }
    }
    let mut bad_cycle = None;
    let mut bad_cell = false;
    for t in 0..depth {
        let env = env_at(sys, features, &view, model, t);
        for c in &sys.scalar_constraints {
            if c.eval(&env) == 0 {
                return Err(format!(
                    "counterexample tick {t} violates a scalar legality constraint"
                ));
            }
        }
        if in_range {
            for c in &sys.cell_constraints {
                if c.eval(&env) == 0 {
                    return Err(format!(
                        "counterexample cell violates a cell legality constraint on tick {t}"
                    ));
                }
            }
        }
        for (name, expr) in &sys.scalar_next {
            if expr.eval(&env) != scalar_states[t + 1][name] {
                return Err(format!(
                    "counterexample scalar next of `{name}` disagrees on tick {t}"
                ));
            }
        }
        if in_range {
            for f in &sys.fields {
                if f.next.eval(&env) != cell_states[t + 1][&f.name] {
                    return Err(format!(
                        "counterexample cell next of `{}` disagrees on tick {t}",
                        f.name
                    ));
                }
            }
        }
        if bad_cycle.is_none() {
            let scalar_bad = prop.scalar_bad.eval(&env) != 0;
            let cell_bad = in_range && prop.cell_bad.eval(&env) != 0;
            if scalar_bad || cell_bad {
                bad_cycle = Some(t);
                bad_cell = cell_bad;
            }
        }
    }
    let bad_cycle =
        bad_cycle.ok_or_else(|| "counterexample trace is not bad on any tick".to_string())?;
    Ok(StructuralCounterexample {
        size: view.size,
        second_size: view.second_size,
        parameters: view.parameters,
        index: if bad_cell { Some(view.index) } else { None },
        index2: if bad_cell && sys.second_size_param.is_some() {
            Some(view.index2)
        } else {
            None
        },
        scalar_states,
        shared_inputs,
        cell_states,
        cell_inputs,
        neighbour_states,
        neighbour_inputs,
        aggregates,
        bad_cycle,
    })
}
