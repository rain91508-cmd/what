//! SVA-style property surface: AST, concrete evaluator over
//! simulation traces, and monitor compilation to SMT bad-state
//! expressions over an unrolled transition system.
//!
//! Surface (function combinators over leaf comparisons, parsed
//! from attribute tokens or built programmatically):
//!   leaf comparisons: `count > 0`, `pop_accepted`, `!reset`
//!   boolean: `&&`, `||`, `!`
//!   temporal: `next(p)`, `delay(n, p)`, `delay_range(m, n, p)`,
//!     `eventually(n, p)`, `until(a, b, n)`
//!   sampled-value system functions over a census leaf:
//!     `rose(x)` / `fell(x)` (LSB 0->1 / 1->0, SVA
//!     `$rose`/`$fell`), `stable(x)` / `changed(x)`
//!     (full value vs previous cycle, `$stable`/`$changed`),
//!     `onehot(x)` / `onehot0(x)` (exactly / at most one
//!     bit set), and `countones(x)` as an arithmetic term.
//!     Arguments are arbitrary expressions, not only
//!     leaves (`$onehot(grant & mask)`,
//!     `$countones(count + 1)`), evaluated self-determined
//!     at the operand width (2026-12-27 sysfn args); the
//!     optional clock argument of
//!     `$rose/$fell/$stable/$changed/$onehot/$onehot0/
//!     $isunknown` must spell `@(posedge clk)`.
//!     (`$countones(x) <= 1`). History functions are
//!     undecided at attempt cycle 0, like `$past`.
//!   implication: `overlap(a, b)` (|->), `nonoverlap(a, b)` (|=>)
//!   `disable_if(c, p)` / SVA `disable iff (c) p`: true
//!     asynchronous abort (IEEE 1800): if the boolean
//!     condition `c` holds at any cycle from the attempt
//!     start through the cycle `p` decides (inclusive),
//!     the attempt is aborted -- evaluator undecided
//!     (never a pass, never a cover hit), SMT/monitor
//!     neither bad nor hit, native SVA spells the actual
//!     `disable iff`. A disable after `p` has decided
//!     does not retroactively abort it. The condition
//!     must be a boolean (window-0) expression; a
//!     temporal/liveness/nested-disable condition
//!     refuses by name.
//!   `always(p)` (bounded by the trace / unroll depth)
//!   full LTL (2026-12-25): `s_eventually(p)`, `s_always(p)`
//!     (unbounded G; SVA spelling `always`, since SVA
//!     `s_always` is bounded-range only), `s_until(a, b)`,
//!     `weak_until(a, b)` (SVA `a until b`). Nesting is
//!     unrestricted (`s_always(s_eventually(grant))` is
//!     fairness). Finite-trace evaluation is three-valued:
//!     a strong obligation not yet discharged at trace end
//!     is undecided (None), never a pass. Monitor/SMT
//!     compilation refuses liveness by name (no finite
//!     window); discharge is by ranking function
//!     (`crate::ltl`) or native SVA emission to an external
//!     formal tool.
//! SVA breadth (2026-12-25): cycle-bounded goto
//! `p[->n within bound]` /
//! non-consecutive `p[=n within bound]` repetition
//! (combinators `goto(p, n, bound)` /
//! `nonconsecutive(p, n, bound)`; Ratchet spellings --
//! IEEE `[->m:n]` / `[=m:n]` are occurrence ranges,
//! `GotoRange` / `NonConsecutiveRange`, liveness like
//! unbounded goto, fixed 2026-12-27),
//! `intersect`, `throughout`, `within`, `first_match`.
//! Sequence operands carry match-end sets: goto ends at
//! the n-th occurrence, non-consecutive may end after it
//! (before the next occurrence), intersect needs a common
//! end, throughout holds on every cycle of a match, within
//! contains a match, first_match keeps only the earliest
//! end. The bound is explicit for non-consecutive:
 //! unbounded `[=n]` refuses by name naming the bounded
 //! spelling. Unbounded goto `p[->n]` / `p[->n:$]`
 //! (2026-12-26, combinator `goto_unbounded(p, n)`) is
 //! liveness: the match ends at the n-th occurrence
 //! whenever it comes, so there is no finite monitor
 //! window -- the evaluator is three-valued (true once
 //! the n-th occurrence is seen, undecided before, never
 //! false finitely), monitor/SMT compilation refuses by
 //! name, and discharge is ranking
 //! (`crate::ltl::prove_goto_ranked`) or native SVA
 //! emission spelling `[->n]` natively. Sequence
 //! operators that need a bounded match end
 //! (`intersect`/`throughout`/`within`/`first_match`/
 //! `.triggered`) refuse an unbounded-goto operand by
 //! name.
//! SVA tail (2026-12-26): `$isunknown(expr)` (combinator
//! `isunknown(x)`) and sequence `.triggered`
//! (combinator `triggered(seq)`, IEEE 1800 16.13.6: true
//! in the cycle a match of the bounded sequence ends,
//! matches attempted every cycle). The prop model is
//! 2-state (Bool/BV/Int leaves, no X/Z, no per-cycle
//! validity leaf), so `$isunknown` is constant-false in
//! the evaluator and SMT compilation -- named boundary:
//! `!$isunknown(x)` is vacuous on those routes and live
//! only where the monitor/native SVA spelling reaches a
//! 4-state tool (Verilator folds X to 2-state, checked
//! 5.055, so it cannot witness X either). `.triggered`
//! attempts before cycle `window(seq)` are undecided
//! (pre-trace match starts), SMT compilation refuses
//! them by name; liveness/unbounded operands refuse by
//! name (no match end). Multi-clock clocking events,
//! `.matched`, and checker packaging are authoring /
//! native-SVA only (2026-12-27): the model has a
//! single tick, so evaluator/SMT/monitor refuse them
//! by name (`Prop::native_only_error`) and native
//! emission spells them for an external tool.
//! Repetition completion (2026-12-27): consecutive
//! repetition `seq[*lo:hi]` / `seq[*lo:$]` / `seq[*]` /
//! `seq[+]` (combinators `repeat_range` /
//! `repeat_unbounded`; `[*0]` and a zero `lo` admit the
//! IEEE empty match), unbounded non-consecutive
//! `b[=n]` / `b[=n:$]` (`nonconsecutive_unbounded`,
//! liveness like unbounded goto), unbounded delay
//! concatenation `a ##[lo:$] b` / `a ##[*] b` /
//! `a ##[+] b`, and sequence `a and b` / `a or b`
//! (`seq_and` / `seq_or`: both/either match from a
//! common start, `and` ends at the later operand end,
//! `or` at either end -- not boolean `&&`/`||`, and
//! not property `and`/`or`). Concatenation `a ##n b`
//! is a real sequence node: `b` starts `n` cycles
//! after a match of `a` ends (empty-match rules of
//! IEEE 1800 16.9.2.1: `empty ##0 seq` and
//! `seq ##0 empty` do not match, `empty ##n seq` is
//! `##(n-1) seq`, `seq ##n empty` is `seq ##(n-1) 1`
//! for n > 0), and an implication antecedent starts
//! its consequent at each antecedent match end.
//! Unbounded forms have no finite monitor/SMT window
//! (refused by name there; native SVA spells them,
//! ranking discharge where a goal form exists).
//! Cheap property operators (2026-12-27 syntax audit):
//! `not p`, property `p and q` / `p or q` (Not/And/Or
//! nodes; sequence operands parse to SeqAnd/SeqOr
//! above), `p implies q`, `p iff q`,
//! `if (c) p else q`, `case (e) v: p; default: q;
//! endcase`, `nexttime [n] p` (weak: passes if the
//! trace ends before the n-th tick) / `s_nexttime [n]
//! p` (strong: fails then), `p until_with q` /
//! `p s_until_with q` (p holds through the q cycle;
//! liveness like until). Combinators: `pnot(p)`,
//! `pand(a, b)`, `por(a, b)`, `implies(a, b)`,
//! `iff(a, b)`, `pif(c, p, q)`, `nexttime(n, p)`,
//! `s_nexttime(n, p)`, `until_with(a, b)`,
//! `s_until_with(a, b)`; case is sva!-surface + AST.
//! Abort / strength / ranged (2026-12-27 syntax audit):
//! `accept_on (c) p` / `reject_on (c) p` /
//! `sync_accept_on (c) p` / `sync_reject_on (c) p` --
//! abort with a pass (accept) or fail (reject) verdict
//! if the boolean condition holds at any cycle from the
//! attempt start through p's deciding cycle inclusive
//! (abort wins at the deciding cycle; after the decision
//! it does not retroactively change the verdict --
//! checked under Verilator 5.055). Async vs sync differ
//! only between ticks, which the cycle-row model does
//! not carry (named boundary): both evaluate c on cycle
//! rows here, native SVA spells the distinct forms for
//! tools that see asynchronous signals. `strong(seq)` /
//! `weak(seq)`: the sequence must match; at trace end an
//! unmatched strong fails and an unmatched weak passes
//! (a decided no-match fails both). Ranged
//! `always [m:n] p` (weak) / `s_always [m:n] p`
//! (strong: the n-th tick must exist), `always [m:$] p`,
//! `eventually [m:n] p` (weak: passes if time ends
//! first) / `s_eventually [m:n] p` /
//! `s_eventually [m:$] p`. IEEE-illegal ranges refuse by
//! name: `s_always [m:$]` and `eventually [m:$]` (weak
//! eventually must be bounded; checked under Verilator,
//! IEEE 1800 16.12.11/16.12.13). Bounded ranged forms
//! have a finite window (SMT/monitor exact, weak/strong
//! agree inside the unroll); unbounded ranged and
//! liveness operands are liveness (monitor/SMT refuse
//! by name, native spells them; Verilator 5.055 rejects
//! `strong(...)` and `eventually [..]` /
//! `s_eventually [..]`, checked, so those native texts
//! are for external formal tools).
//! Statement forms (2026-12-27 syntax audit):
//! `restrict property` (formal-only assume: ignored in
//! simulation evaluation, legality constraint in SMT /
//! monitor / native `restrict`), `cover sequence`
//! (hit at sequence match end), immediate
//! `assert/assume/cover (expr)` and deferred
//! `assert #0 (expr)` / `assert final (expr)` (boolean
//! window-0 expression only, attempted every cycle in
//! the declarative sva! block; temporal expressions
//! refuse by name), action blocks (pass / `else` fail
//! statement lists: display/severity/`$finish`/`$stop`
//! calls with format arguments, `begin .. end`, and
//! `if`/`case` guards; assignments, user task calls,
//! loops, and continuous `$monitor` refuse by name;
//! cover takes pass only, deferred a single call), and `expect (@(posedge clk) prop)` (single
//! blocking attempt at cycle 0, pass/fail action at
//! the deciding cycle; Verilator 5.055 rejects
//! `expect`, checked, so the native text is for
//! external tools and evaluator/monitor are the
//! differential routes). `NamedProp::action_events`
//! is the concrete action execution over a trace;
//! `NamedProp::first_violation` is kind-aware
//! (restrict/cover never violate in simulation).
//! Expression breadth (2026-12-27 syntax audit): SV
//! bitwise `& | ^ ~`, reduction `&x |x ^x ~&x ~|x ~^x`,
//! shifts `<< >> >>>` (`<<<` = `<<`), ternary `c ? a : b`,
//! bit/part/indexed-part selects `x[i]`, `x[hi:lo]`,
//! `x[i +: w]`, `x[i -: w]`, and sized/unsized based
//! literals `4'b1010`, `8'hff`, `4'sb1111`, `'b1010`
//! in arithmetic predicates, at SV precedence (equality
//! binds tighter than `&`, unlike Rust). Bare `x[3]` stays
//! the const family index; a bit select spells `x[3:3]`,
//! `x[i]`, or `(x)[3]`. Width-true semantics
//! (2026-12-27): at a binding (transition-system census
//! for SMT, bound leaves for monitor/native,
//! `eval_with_widths` for the concrete evaluator)
//! arithmetic expressions take IEEE 1800 sizing -- a
//! comparison sizes both sides to the wider operand, an
//! unsized constant is 32-bit signed, binary/ternary
//! results truncate to the context width, signedness
//! holds only when every operand is signed (one
//! unsigned operand makes the expression unsigned and
//! zero-extends), shifts take the left operand's size
//! with a self-determined shift amount, and
//! select/concat/reduction operands are
//! self-determined. `Prop::bind_leaf_widths` spells the
//! sizing as `Typed` contexts so every route evaluates
//! the same bits; bare `~x`, `&x`/`~&x`,
//! signed-sized-vs-leaf, and bare-leaf concat are exact
//! bound. Unbound concrete evaluation has no leaf
//! widths in its trace rows, so those forms stay
//! undecided there (never a wrong pass), and Int-sorted
//! (count-like) leaves keep mathematical arithmetic at
//! every route -- the census carries no SV width for
//! them. Concatenation
//! `{a, b}` / replication `{n{a}}` (2026-12-27) is a
//! width-carrying form: operand widths sum, an unsized
//! constant operand refuses by name (IEEE); streaming
//! concatenation `{>>[slice]{..}}` / `{<<[slice]{..}}`
//! (IEEE 1800 11.4.14) packs the operand bits MSB-first
//! and, for `<<`, reverses the order of `slice`-bit
//! blocks sliced from the right (the leftmost block may
//! be short, no padding; default slice 1 bit, so bare
//! `{<<{x}}` bit-reverses; `>>` ignores the slice).
//! Slice size is a constant expression or a simple type
//! (`byte`/`shortint`/`int`/`longint`/...); zero or
//! negative refuses by name (IEEE), as does a `with`
//! array-range clause (dynamic-array streaming has no
//! fixed-width operand here). The evaluator is exact
//! when every operand width is static (sized literal /
//! select / cast / nested concat) and undecided for a
//! bare-leaf operand unbound, and exact at a binding
//! (operand widths from the census). `x inside {v, [lo:hi]}` desugars to the
//! equality/range disjunction (native emission spells
//! the expansion). Case equality `===`/`!==` is
//! `==`/`!=` in this 2-state model (named boundary,
//! like `$isunknown`); wildcard equality `==?`/`!=?`
//! takes a pattern literal with x/z/? digits and
//! desugars to the masked comparison (a known pattern
//! MSB also pins the bits above the pattern width to
//! zero; a wildcard MSB leaves them free). A pattern
//! literal outside `==?`/`!=?`/`inside` refuses by
//! name.
//! Refused loudly: unknown combinators and
//! out-of-fragment operands are parse errors / named
//! refusals, never dropped.
//!
//! Leaves are census-validated when a property is bound to a
//! transition system (and at macro time by the attribute
//! expanders in ratchet-derive): an unknown leaf is a hard
//! error naming the leaf.

use crate::smt::Expr;
use crate::spec::{substitute_params, SpecParamTy, SpecRegistry, MAX_SPEC_DEPTH};
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet};

/// Leaf widths at a binding: name -> (signed, width).
/// Census leaves are unsigned (Bool = 1 bit, BV = its
/// width); Int-sorted leaves are absent and keep
/// mathematical arithmetic (named boundary).
pub type LeafWidths = BTreeMap<String, (bool, u32)>;

/// Arithmetic expression over property leaves (Tier 2
/// value specs / guarded division in invariant and
/// property predicates): leaves, constants, `+`/`-`/`*`,
/// guarded `/`/`%` (Rust truncation), negation, and a
/// signedness/width marker from a value spec's declared
/// return type or a cast. Direct leaf arithmetic is
/// unsigned (matching leaf comparisons); a value spec
/// carries its declared signedness/width into the
/// expansion so signed division truncates as Rust does.
#[derive(Clone, Debug, PartialEq)]
pub enum PropExpr {
    Leaf(String),
    Const(i128),
    Neg(Box<PropExpr>),
    Bin(&'static str, Box<PropExpr>, Box<PropExpr>),
    /// Signedness/width context: (signed, width).
    Typed(Box<PropExpr>, bool, u32),
    /// `$countones(expr)`: population count of the
    /// operand's bits at its self-determined width (SVA
    /// returns a 32-bit integer; a typed context
    /// resizes). Bool leaf counts 0/1; an Int-sorted
    /// operand refuses by name in SMT compilation (no
    /// width).
    CountOnes(Box<PropExpr>),
    /// Sized/unsized based literal `4'b1010` / `'b1010`:
    /// (sign-interpreted value, width, signed). The value
    /// is truncated to the width at parse (IEEE), then
    /// sign-interpreted when `signed`.
    SizedConst(i128, u32, bool),
    /// Bitwise not `~x` (Rust surface `!x`).
    BitNot(Box<PropExpr>),
    /// Reduction operator: `&x` / `|x` / `^x` / `~&x` /
    /// `~|x` / `~^x`, result 0/1.
    Reduce(&'static str, Box<PropExpr>),
    /// Ternary `c ? a : b`; the condition is a boolean
    /// (window-0) property, branches are expressions.
    Ternary(Box<Prop>, Box<PropExpr>, Box<PropExpr>),
    /// Select: bits `[lo + width - 1 : lo]` of the base.
    /// Part select `x[hi:lo]` is lo=const, width=hi-lo+1;
    /// bit select `x[i]` width 1; indexed part select
    /// `x[i +: w]` lo=i, `x[i -: w]` lo=i-w+1.
    Select(Box<PropExpr>, Box<PropExpr>, u32),
    /// `$past(expr, n)`: arithmetic expression sampled
    /// n cycles before the evaluation cycle. This is
    /// the lowering of a sequence/property local
    /// variable captured at a fixed offset (match item
    /// `(seq, x = expr)`) and used a fixed number of
    /// cycles later; the sva! surface spells the
    /// capture, never this node directly.
    Past(Box<PropExpr>, u32),
    /// `$past(expr, n, enable)`: value of `expr` at the
    /// n-th tick strictly before the evaluation cycle
    /// at which `enable` was true (IEEE 1800 16.9.3
    /// gating expression: only enabled ticks count).
    /// History search is unbounded in general, but SMT
    /// compilation over a finite unroll is exact: the
    /// search ranges over the unroll's cycles before
    /// the attempt, and fewer than n enabled ticks (or
    /// an undecided enable in the scan) is undecided,
    /// matching the evaluator. Monitor RTL is exact
    /// enabled-sample shift-register state; native SVA
    /// spells it natively.
    PastEnabled(Box<PropExpr>, u32, Box<Prop>),
    /// Concatenation `{a, b, ..}` (replication
    /// `{n{a}}` expands to n copies at parse): operand
    /// widths sum; each operand contributes its low
    /// width bits, first operand most significant.
    Concat(Vec<PropExpr>),
    /// Streaming concatenation `{>>[slice]{..}}` /
    /// `{<<[slice]{..}}`: (reverse, slice bits,
    /// operands). Operand widths sum like `Concat`;
    /// `reverse` (`<<`) reverses slice-block order.
    StreamConcat(bool, u32, Vec<PropExpr>),
}

impl PropExpr {
    pub fn leaves(&self, out: &mut BTreeSet<String>) {
        match self {
            PropExpr::Leaf(name) => {
                out.insert(name.clone());
            }
            PropExpr::Const(_) | PropExpr::SizedConst(..) => {}
            PropExpr::Neg(e)
            | PropExpr::Typed(e, ..)
            | PropExpr::BitNot(e)
            | PropExpr::Reduce(_, e) => e.leaves(out),
            PropExpr::Ternary(c, a, b) => {
                c.leaves(out);
                a.leaves(out);
                b.leaves(out);
            }
            PropExpr::Select(base, lo, _) => {
                base.leaves(out);
                lo.leaves(out);
            }
            PropExpr::CountOnes(e) => e.leaves(out),
            PropExpr::Past(e, _) => e.leaves(out),
            PropExpr::PastEnabled(e, _, en) => {
                e.leaves(out);
                en.leaves(out);
            }
            PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
                for e in v {
                    e.leaves(out);
                }
            }
            PropExpr::Bin(_, a, b) => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }
    fn wrap(v: i128, ctx: Option<(bool, u32)>) -> i128 {
        match ctx {
            None => v,
            Some((signed, w)) => {
                if w >= 128 {
                    return v;
                }
                let masked = v & ((1i128 << w) - 1);
                if signed && masked >= (1i128 << (w - 1)) {
                    masked - (1i128 << w)
                } else {
                    masked
                }
            }
        }
    }
    /// Concrete value of a sampled-value / bit-function
    /// operand (`$onehot(expr)`, `$countones(expr)`,
    /// `$stable(expr)`): the operand is self-determined,
    /// so a static/bound width masks it exactly; a
    /// width-sensitive form (`count + count`, `~count`)
    /// with no static width is undecided unbound, never
    /// a mathematical-width guess. Width-independent
    /// forms (leaf, select, `&`/`|`/`^` of exact
    /// operands) are exact unbound.
    pub fn sysfn_operand_value(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
    ) -> Option<u128> {
        fn width_sensitive(e: &PropExpr) -> bool {
            match e {
                PropExpr::Neg(_) | PropExpr::BitNot(_) => true,
                PropExpr::Bin(op, a, b) => {
                    !matches!(*op, "&" | "|" | "^")
                        || width_sensitive(a)
                        || width_sensitive(b)
                }
                PropExpr::Ternary(_, a, b) => {
                    width_sensitive(a) || width_sensitive(b)
                }
                PropExpr::Past(e, _) | PropExpr::PastEnabled(e, ..) => {
                    width_sensitive(e)
                }
                PropExpr::Typed(..) => false,
                _ => false,
            }
        }
        if let Some(w) = self.static_width() {
            if w == 0 || w > 128 {
                return None;
            }
            let v = self.eval_hist(rows, t, Some((false, w)))? as u128;
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            return Some(v & mask);
        }
        if width_sensitive(self) {
            return None;
        }
        let v = self.eval_hist(rows, t, None)?;
        if v < 0 {
            return None;
        }
        Some(v as u128)
    }
    /// Width known without a census binding (sized
    /// literal, select, cast, nested concat, and the
    /// fixed-width forms over them). A bare leaf and an
    /// unsized constant have no static width.
    pub fn static_width(&self) -> Option<u32> {
        match self {
            PropExpr::SizedConst(_, w, _) => Some(*w),
            PropExpr::Select(_, _, w) => Some(*w),
            PropExpr::Typed(_, _, w) => Some(*w),
            PropExpr::CountOnes(_) => Some(32),
            PropExpr::Reduce(..) => Some(1),
            PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
                let mut total = 0u32;
                for e in v {
                    total = total.checked_add(e.static_width()?)?;
                }
                Some(total)
            }
            PropExpr::Neg(e) | PropExpr::BitNot(e) | PropExpr::Past(e, _) | PropExpr::PastEnabled(e, ..) => {
                e.static_width()
            }
            PropExpr::Ternary(_, a, b) => {
                if matches!(&**a, PropExpr::Const(0 | 1))
                    && matches!(&**b, PropExpr::Const(0 | 1))
                {
                    return Some(1);
                }
                match (a.static_width(), b.static_width()) {
                    (Some(x), Some(y)) => Some(x.max(y)),
                    (Some(x), None) if sv_const_fold(b).is_some() => Some(x),
                    (None, Some(y)) if sv_const_fold(a).is_some() => Some(y),
                    _ => None,
                }
            }
            PropExpr::Bin(op, a, b) => match *op {
                "<<" | ">>" | ">>>" => a.static_width(),
                _ => match (a.static_width(), b.static_width()) {
                    (Some(x), Some(y)) => Some(x.max(y)),
                    (Some(x), None) if sv_const_fold(b).is_some() => Some(x),
                    (None, Some(y)) if sv_const_fold(a).is_some() => Some(y),
                    _ => None,
                },
            },
            PropExpr::Leaf(_) | PropExpr::Const(_) => None,
        }
    }
    /// IEEE 1800 self-determined size/signedness of this
    /// expression at a leaf-width binding. None when a
    /// leaf has no bound width (Int-sorted / unknown):
    /// such expressions keep mathematical arithmetic.
    pub fn sv_size(&self, widths: &LeafWidths) -> Option<(bool, u32)> {
        match self {
            PropExpr::Leaf(name) => widths.get(name).copied(),
            PropExpr::Const(v) => {
                // Unsized constant: at least 32-bit signed.
                let bits = if *v >= 0 {
                    128 - (*v as u128).leading_zeros() + 1
                } else {
                    128 - ((!*v) as u128).leading_zeros() + 1
                };
                Some((true, bits.max(32).min(128)))
            }
            PropExpr::SizedConst(_, w, signed) => Some((*signed, *w)),
            PropExpr::Typed(_, signed, w) => Some((*signed, *w)),
            PropExpr::CountOnes(e) => {
                e.sv_size(widths).map(|_| (true, 32))
            }
            PropExpr::Reduce(_, e) => e.sv_size(widths).map(|_| (false, 1)),
            PropExpr::Select(base, lo, w) => {
                base.sv_size(widths)?;
                lo.sv_size(widths)?;
                Some((false, *w))
            }
            PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
                let mut total = 0u32;
                for e in v {
                    total = total.checked_add(e.sv_size(widths)?.1)?;
                }
                Some((false, total))
            }
            PropExpr::Neg(e)
            | PropExpr::BitNot(e)
            | PropExpr::Past(e, _)
            | PropExpr::PastEnabled(e, ..) => e.sv_size(widths),
            PropExpr::Ternary(_, a, b) => {
                let (sa, wa) = a.sv_size(widths)?;
                let (sb, wb) = b.sv_size(widths)?;
                Some((sa && sb, wa.max(wb)))
            }
            PropExpr::Bin(op, a, b) => {
                let (sa, wa) = a.sv_size(widths)?;
                if matches!(*op, "<<" | ">>" | ">>>") {
                    b.sv_size(widths)?;
                    Some((sa, wa))
                } else {
                    let (sb, wb) = b.sv_size(widths)?;
                    Some((sa && sb, wa.max(wb)))
                }
            }
        }
    }
    /// Spell IEEE sizing inside this expression as
    /// `Typed` contexts at the self-determined positions
    /// (reduction/select/concat operands, shift amount);
    /// context-determined positions take the comparison
    /// context `Prop::bind_leaf_widths` wraps around the
    /// whole side. Idempotent.
    pub fn bind_widths(&self, widths: &LeafWidths) -> PropExpr {
        fn typed(e: PropExpr, size: Option<(bool, u32)>) -> PropExpr {
            match size {
                Some((signed, w))
                    if !matches!(&e, PropExpr::Typed(_, s, x) if *s == signed && *x == w) =>
                {
                    PropExpr::Typed(Box::new(e), signed, w)
                }
                _ => e,
            }
        }
        match self {
            PropExpr::Neg(e) => {
                PropExpr::Neg(Box::new(e.bind_widths(widths)))
            }
            PropExpr::Typed(e, signed, w) => PropExpr::Typed(
                Box::new(e.bind_widths(widths)),
                *signed,
                *w,
            ),
            PropExpr::BitNot(e) => {
                PropExpr::BitNot(Box::new(e.bind_widths(widths)))
            }
            PropExpr::Reduce(op, e) => PropExpr::Reduce(
                op,
                Box::new(typed(e.bind_widths(widths), e.sv_size(widths))),
            ),
            PropExpr::Ternary(c, a, b) => PropExpr::Ternary(
                Box::new(c.bind_leaf_widths(widths)),
                Box::new(a.bind_widths(widths)),
                Box::new(b.bind_widths(widths)),
            ),
            PropExpr::Select(base, lo, w) => PropExpr::Select(
                Box::new(typed(
                    base.bind_widths(widths),
                    base.sv_size(widths),
                )),
                Box::new(typed(lo.bind_widths(widths), lo.sv_size(widths))),
                *w,
            ),
            PropExpr::CountOnes(e) => PropExpr::CountOnes(Box::new(
                typed(e.bind_widths(widths), e.sv_size(widths)),
            )),
            PropExpr::Past(e, n) => {
                PropExpr::Past(Box::new(e.bind_widths(widths)), *n)
            }
            PropExpr::PastEnabled(e, n, en) => PropExpr::PastEnabled(
                Box::new(e.bind_widths(widths)),
                *n,
                Box::new(en.bind_leaf_widths(widths)),
            ),
            PropExpr::Concat(v) => PropExpr::Concat(
                v.iter()
                    .map(|e| typed(e.bind_widths(widths), e.sv_size(widths)))
                    .collect(),
            ),
            PropExpr::StreamConcat(reverse, slice, v) => {
                PropExpr::StreamConcat(
                    *reverse,
                    *slice,
                    v.iter()
                        .map(|e| {
                            typed(e.bind_widths(widths), e.sv_size(widths))
                        })
                        .collect(),
                )
            }
            PropExpr::Bin(op, a, b) => {
                let b = if matches!(*op, "<<" | ">>" | ">>>") {
                    typed(b.bind_widths(widths), b.sv_size(widths))
                } else {
                    b.bind_widths(widths)
                };
                PropExpr::Bin(
                    op,
                    Box::new(a.bind_widths(widths)),
                    Box::new(b),
                )
            }
            _ => self.clone(),
        }
    }
    /// Streaming concatenation constructor (combinator
    /// surface): `reverse` is `<<`, else `>>`; `slice`
    /// is the block size in bits (1 = default).
    pub fn stream_concat(
        reverse: bool,
        slice: u32,
        operands: Vec<PropExpr>,
    ) -> PropExpr {
        PropExpr::StreamConcat(reverse, slice, operands)
    }
    /// Reverse the order of `slice`-bit blocks of the
    /// low `total` bits, blocks sliced from the right
    /// (leftmost block may be short; IEEE 1800
    /// streaming `<<` re-ordering, no padding).
    pub(crate) fn reverse_slices(
        acc: u128,
        total: u32,
        slice: u32,
    ) -> u128 {
        if slice == 0 || total == 0 {
            return acc;
        }
        let mut out: u128 = 0;
        let mut lo = 0u32;
        while lo < total {
            let w = slice.min(total - lo);
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            out = (out << w) | ((acc >> lo) & mask);
            lo += w;
        }
        out
    }
    /// Concrete evaluation; None on division by zero (the
    /// guard conjunct/disjunct decides the property then)
    /// or a missing leaf.
    pub fn eval(
        &self,
        row: &BTreeMap<String, u128>,
        ctx: Option<(bool, u32)>,
    ) -> Option<i128> {
        match self {
            PropExpr::Leaf(name) => {
                let v = *row.get(name)? as i128;
                Some(Self::wrap(v, ctx))
            }
            PropExpr::Const(v) => Some(Self::wrap(*v, ctx)),
            PropExpr::Neg(e) => Some(Self::wrap(-e.eval(row, ctx)?, ctx)),
            PropExpr::Typed(e, signed, w) => e.eval(row, Some((*signed, *w))),
            PropExpr::CountOnes(e) => {
                let rows = [row.clone()];
                let v = e.sysfn_operand_value(&rows, 0)?;
                Some(Self::wrap(v.count_ones() as i128, ctx))
            }
            PropExpr::SizedConst(v, w, signed) => {
                let own = Self::wrap(*v, Some((*signed, *w)));
                Some(Self::wrap(own, ctx))
            }
            PropExpr::BitNot(e) => {
                // Width boundary (module doc): without a
                // width context the leaf width is unknown
                // to the evaluator; undecided, never a
                // wrong pass. Masked/select/cast forms
                // supply the width and are exact.
                let (_, w) = ctx?;
                let x = e.eval(row, ctx)?;
                Some(Self::wrap(!x, Some((false, w))))
            }
            PropExpr::Reduce(op, e) => {
                let v = match *op {
                    // Width-independent reductions.
                    "|" => (e.eval(row, None)? != 0) as i128,
                    "~|" => (e.eval(row, None)? == 0) as i128,
                    "^" => (e.eval(row, None)?.count_ones() % 2) as i128,
                    "~^" => (e.eval(row, None)?.count_ones() % 2 == 0) as i128,
                    // & / ~& need the operand width: exact
                    // when it is static (the bound form
                    // wraps the operand in its Typed width),
                    // undecided unbound.
                    "&" | "~&" => {
                        let w = e.static_width()?;
                        if w == 0 || w > 128 {
                            return None;
                        }
                        let x = e.eval(row, Some((false, w)))? as u128;
                        let mask = if w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << w) - 1
                        };
                        let all = x & mask == mask;
                        (if *op == "&" { all } else { !all }) as i128
                    }
                    _ => unreachable!(),
                };
                Some(Self::wrap(v, ctx))
            }
            PropExpr::Ternary(c, a, b) => {
                // Condition is window-0 (breadth-checked);
                // evaluate it on this row alone.
                let rows = [row.clone()];
                match c.eval(&rows, 0)? {
                    true => a.eval(row, ctx),
                    false => b.eval(row, ctx),
                }
            }
            PropExpr::Select(base, lo, width) => {
                let lo_v = lo.eval(row, None)?;
                if *width == 0 || *width > 128 {
                    return None;
                }
                // A const lo bounds the bits the base must
                // supply, so a width-needing base (~x)
                // evaluates exactly under that context.
                let base_ctx = match &**lo {
                    PropExpr::Const(_) | PropExpr::SizedConst(..) => {
                        Some((false, (lo_v as u32).saturating_add(*width)))
                    }
                    _ => ctx,
                };
                let x = base.eval(row, base_ctx)? as u128;
                // Indexed part select below bit 0: the
                // out-of-range low bits read as zero.
                let shifted = if lo_v >= 128 {
                    0
                } else if lo_v < 0 {
                    if lo_v <= -128 {
                        0
                    } else {
                        x << (-lo_v)
                    }
                } else {
                    x >> lo_v
                };
                let mask = if *width >= 128 {
                    u128::MAX
                } else {
                    (1u128 << width) - 1
                };
                Some(Self::wrap((shifted & mask) as i128, ctx))
            }
            // History needs the trace; eval_hist handles
            // it. A bare row has no past: undecided.
            PropExpr::Past(_, _) | PropExpr::PastEnabled(..) => None,
            PropExpr::Concat(v) => {
                // Exact only when every operand width is
                // static; a bare-leaf operand's width is
                // bound-route knowledge (module doc).
                let mut acc: u128 = 0;
                for e in v {
                    let w = e.static_width()?;
                    if w == 0 || w > 128 {
                        return None;
                    }
                    let x = e.eval(row, Some((false, w)))? as u128;
                    let mask = if w >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << w) - 1
                    };
                    acc = (acc << w) | (x & mask);
                }
                Some(Self::wrap(acc as i128, ctx))
            }
            PropExpr::StreamConcat(reverse, slice, v) => {
                if *slice == 0 || *slice > 128 {
                    return None;
                }
                let total = self.static_width()?;
                if total == 0 || total > 128 {
                    return None;
                }
                let acc = PropExpr::Concat(v.clone()).eval(row, None)?
                    as u128;
                let acc = if *reverse {
                    Self::reverse_slices(acc, total, *slice)
                } else {
                    acc
                };
                Some(Self::wrap(acc as i128, ctx))
            }
            PropExpr::Bin(op, a, b) => {
                // (~x & const) is exact without the leaf
                // width: the mask bounds the result bits.
                if *op == "&" {
                    let masked = |not_side: &PropExpr,
                                  mask_side: &PropExpr|
                     -> Option<i128> {
                        if let PropExpr::BitNot(inner) = not_side {
                            if let Some(m) = mask_side.eval(row, None) {
                                if m >= 0 {
                                    let x = inner.eval(row, None)?;
                                    return Some(Self::wrap(!x & m, ctx));
                                }
                            }
                        }
                        None
                    };
                    if let Some(v) = masked(a, b).or_else(|| masked(b, a)) {
                        return Some(v);
                    }
                }
                let x = a.eval(row, ctx)?;
                let y = b.eval(row, ctx)?;
                let v = match *op {
                    "+" => x.wrapping_add(y),
                    "-" => x.wrapping_sub(y),
                    "*" => x.wrapping_mul(y),
                "/" if y != 0 => x.wrapping_div(y),
                "%" if y != 0 => x.wrapping_rem(y),
                    "/" => {
                        if y == 0 {
                            return None;
                        }
                        x.wrapping_div(y)
                    }
                    "%" => {
                        if y == 0 {
                            return None;
                        }
                        x.wrapping_rem(y)
                    }
                    "&" => x & y,
                    "|" => x | y,
                    "^" => x ^ y,
                    "<<" => {
                        if !(0..128).contains(&y) {
                            0
                        } else {
                            x.wrapping_shl(y as u32)
                        }
                    }
                    ">>" => {
                        if !(0..128).contains(&y) {
                            0
                        } else if x < 0 && ctx.is_none() {
                            // Unsigned reading: shift the
                            // two's-complement bits.
                            ((x as u128) >> y) as i128
                        } else {
                            x.wrapping_shr(y as u32)
                        }
                    }
                    ">>>" => {
                        // Arithmetic only under a signed
                        // context / signed sized operand;
                        // otherwise the SV logical reading.
                        let signed = ctx.map(|(s, _)| s).unwrap_or(false)
                            || matches!(&**a, PropExpr::SizedConst(_, _, true))
                            || matches!(&**a, PropExpr::Typed(_, true, _));
                        if !(0..128).contains(&y) {
                            if signed && x < 0 {
                                -1
                            } else {
                                0
                            }
                        } else if signed {
                            x.wrapping_shr(y as u32)
                        } else {
                            ((x as u128) >> y) as i128
                        }
                    }
                    _ => unreachable!(),
                };
                Some(Self::wrap(v, ctx))
            }
        }
    }
}

impl PropExpr {
    /// True when the expression contains a
    /// `$past(expr, n, enable)` anywhere.
    pub fn contains_past_enabled(&self) -> bool {
        match self {
            PropExpr::PastEnabled(..) => true,
            PropExpr::Leaf(_)
            | PropExpr::Const(_)
            | PropExpr::SizedConst(..) => false,
            PropExpr::Neg(e)
            | PropExpr::Typed(e, ..)
            | PropExpr::BitNot(e)
            | PropExpr::Reduce(_, e)
            | PropExpr::CountOnes(e)
            | PropExpr::Past(e, _) => e.contains_past_enabled(),
            PropExpr::Ternary(c, a, b) => {
                c.contains_past_enabled()
                    || a.contains_past_enabled()
                    || b.contains_past_enabled()
            }
            PropExpr::Select(base, lo, _) => {
                base.contains_past_enabled()
                    || lo.contains_past_enabled()
            }
            PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
                v.iter().any(|e| e.contains_past_enabled())
            }
            PropExpr::Bin(_, a, b) => {
                a.contains_past_enabled() || b.contains_past_enabled()
            }
        }
    }
    /// Concrete evaluation with trace history at cycle
    /// t: `Past(e, n)` evaluates e at t-n (undecided
    /// before the trace start, like `$past`).
    pub fn eval_hist(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
        ctx: Option<(bool, u32)>,
    ) -> Option<i128> {
        match self {
            PropExpr::Past(e, n) => {
                let back = t.checked_sub(*n as usize)?;
                e.eval_hist(rows, back, ctx)
            }
            PropExpr::PastEnabled(e, n, en) => {
                if *n == 0 {
                    return e.eval_hist(rows, t, ctx);
                }
                let mut seen = 0u32;
                let mut k = t;
                while k > 0 {
                    k -= 1;
                    match en.eval(rows, k) {
                        Some(true) => {
                            seen += 1;
                            if seen == *n {
                                return e.eval_hist(rows, k, ctx);
                            }
                        }
                        Some(false) => {}
                        None => return None,
                    }
                }
                None
            }
            PropExpr::Neg(e) => Some(Self::wrap(
                -e.eval_hist(rows, t, ctx)?,
                ctx,
            )),
            PropExpr::Typed(e, signed, w) => {
                e.eval_hist(rows, t, Some((*signed, *w)))
            }
            PropExpr::Bin(op, a, b) => {
                if self.past_depth() == 0 {
                    return self.eval(rows.get(t)?, ctx);
                }
                let x = a.eval_hist(rows, t, ctx)?;
                let y = b.eval_hist(rows, t, ctx)?;
                let v = match *op {
                    "+" => x.wrapping_add(y),
                    "-" => x.wrapping_sub(y),
                    "*" => x.wrapping_mul(y),
                    "/" => {
                        if y == 0 {
                            return None;
                        }
                        x.wrapping_div(y)
                    }
                    "%" => {
                        if y == 0 {
                            return None;
                        }
                        x.wrapping_rem(y)
                    }
                    "&" => x & y,
                    "|" => x | y,
                    "^" => x ^ y,
                    "<<" => {
                        if (0..128).contains(&y) {
                            x.wrapping_shl(y as u32)
                        } else {
                            0
                        }
                    }
                    ">>" => {
                        if (0..128).contains(&y) {
                            ((x as u128) >> y) as i128
                        } else {
                            0
                        }
                    }
                    ">>>" => {
                        if (0..128).contains(&y) {
                            if matches!(
                                &**a,
                                PropExpr::SizedConst(_, _, true)
                            ) || ctx.map(|(s, _)| s).unwrap_or(false)
                            {
                                x.wrapping_shr(y as u32)
                            } else {
                                ((x as u128) >> y) as i128
                            }
                        } else if x < 0
                            && (matches!(
                                &**a,
                                PropExpr::SizedConst(_, _, true)
                            ) || ctx.map(|(s, _)| s).unwrap_or(false))
                        {
                            -1
                        } else {
                            0
                        }
                    }
                    _ => unreachable!(),
                };
                Some(Self::wrap(v, ctx))
            }
            PropExpr::BitNot(e) => {
                let (_, w) = ctx?;
                let x = e.eval_hist(rows, t, ctx)?;
                Some(Self::wrap(!x, Some((false, w))))
            }
            PropExpr::Reduce(op, e) => {
                let v = match *op {
                    "|" => (e.eval_hist(rows, t, None)? != 0) as i128,
                    "~|" => (e.eval_hist(rows, t, None)? == 0) as i128,
                    "^" => {
                        (e.eval_hist(rows, t, None)?.count_ones() % 2)
                            as i128
                    }
                    "~^" => {
                        (e.eval_hist(rows, t, None)?.count_ones() % 2
                            == 0) as i128
                    }
                    "&" | "~&" => {
                        let w = e.static_width()?;
                        if w == 0 || w > 128 {
                            return None;
                        }
                        let x = e.eval_hist(rows, t, Some((false, w)))?
                            as u128;
                        let mask = if w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << w) - 1
                        };
                        let all = x & mask == mask;
                        (if *op == "&" { all } else { !all }) as i128
                    }
                    _ => unreachable!(),
                };
                Some(Self::wrap(v, ctx))
            }
            PropExpr::Ternary(c, a, b) => match c.eval(rows, t)? {
                true => a.eval_hist(rows, t, ctx),
                false => b.eval_hist(rows, t, ctx),
            },
            PropExpr::Select(base, lo, width) => {
                if self.past_depth() == 0 {
                    return self.eval(rows.get(t)?, ctx);
                }
                let lo_v = lo.eval_hist(rows, t, None)?;
                if *width == 0 || *width > 128 {
                    return None;
                }
                let x = base.eval_hist(rows, t, ctx)? as u128;
                let shifted = if lo_v >= 128 {
                    0
                } else if lo_v < 0 {
                    if lo_v <= -128 {
                        0
                    } else {
                        x << (-lo_v)
                    }
                } else {
                    x >> lo_v
                };
                let mask = if *width >= 128 {
                    u128::MAX
                } else {
                    (1u128 << width) - 1
                };
                Some(Self::wrap((shifted & mask) as i128, ctx))
            }
            PropExpr::Concat(v) => {
                let mut acc: u128 = 0;
                for e in v {
                    let w = e.static_width()?;
                    if w == 0 || w > 128 {
                        return None;
                    }
                    let x = e.eval_hist(rows, t, Some((false, w)))? as u128;
                    let mask = if w >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << w) - 1
                    };
                    acc = (acc << w) | (x & mask);
                }
                Some(Self::wrap(acc as i128, ctx))
            }
            PropExpr::StreamConcat(reverse, slice, v) => {
                if *slice == 0 || *slice > 128 {
                    return None;
                }
                let total = self.static_width()?;
                if total == 0 || total > 128 {
                    return None;
                }
                let acc = PropExpr::Concat(v.clone())
                    .eval_hist(rows, t, None)? as u128;
                let acc = if *reverse {
                    Self::reverse_slices(acc, total, *slice)
                } else {
                    acc
                };
                Some(Self::wrap(acc as i128, ctx))
            }
            PropExpr::CountOnes(e) => {
                let v = e.sysfn_operand_value(rows, t)?;
                Some(Self::wrap(v.count_ones() as i128, ctx))
            }
            _ => self.eval(rows.get(t)?, ctx),
        }
    }
    /// Deepest `$past` offset in the expression.
    pub fn past_depth(&self) -> u32 {
        match self {
            PropExpr::Past(e, n) => n + e.past_depth(),
            PropExpr::PastEnabled(e, n, _) => {
                // At least n cycles before the attempt
                // (n enabled ticks), plus the operand's
                // own history at the selected tick.
                n + e.past_depth()
            }
            PropExpr::Neg(e)
            | PropExpr::Typed(e, ..)
            | PropExpr::BitNot(e)
            | PropExpr::Reduce(_, e)
            | PropExpr::CountOnes(e) => e.past_depth(),
            PropExpr::Bin(_, a, b) => a.past_depth().max(b.past_depth()),
            PropExpr::Ternary(_, a, b) => {
                a.past_depth().max(b.past_depth())
            }
            PropExpr::Select(base, lo, _) => {
                base.past_depth().max(lo.past_depth())
            }
            PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
                v.iter().map(|e| e.past_depth()).max().unwrap_or(0)
            }
            _ => 0,
        }
    }
}

/// Sampled-value system function over an expression
/// (IEEE 1800 sampled value functions): `$rose`/`$fell`
/// test the operand's least significant bit against the
/// previous cycle, `$stable`/`$changed` the full value,
/// `$onehot`/`$onehot0` the current bit population. The
/// operand is self-determined (bound at its own width);
/// a leaf operand is the common case.
/// `$countones` is the arithmetic form
/// (`PropExpr::CountOnes`). `$isunknown` is true iff any
/// bit is X/Z (IEEE 1800); the 2-state prop model has
/// no X/Z, so it is constant-false in evaluator/SMT
/// (named boundary, see module doc) and spelled
/// natively in monitor/native SVA for 4-state tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysFn {
    Rose,
    Fell,
    Stable,
    Changed,
    OneHot,
    OneHot0,
    IsUnknown,
}

impl SysFn {
    /// SVA spelling, e.g. `$rose`.
    pub fn name(&self) -> &'static str {
        match self {
            SysFn::Rose => "$rose",
            SysFn::Fell => "$fell",
            SysFn::Stable => "$stable",
            SysFn::Changed => "$changed",
            SysFn::OneHot => "$onehot",
            SysFn::OneHot0 => "$onehot0",
            SysFn::IsUnknown => "$isunknown",
        }
    }
    /// History functions need the previous cycle: attempt
    /// cycle 0 is undecided (evaluator) / refused (SMT
    /// compile) / disabled (native SVA, monitor invalid).
    pub fn needs_history(&self) -> bool {
        matches!(
            self,
            SysFn::Rose | SysFn::Fell | SysFn::Stable | SysFn::Changed
        )
    }
}

/// Abort operator kind (IEEE 1800 16.12.14):
/// `accept_on` / `sync_accept_on` abort with a pass
/// verdict, `reject_on` / `sync_reject_on` with a fail
/// verdict. Async vs sync differ only between ticks
/// (named boundary in the module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortKind {
    AcceptOn,
    RejectOn,
    SyncAcceptOn,
    SyncRejectOn,
}

impl AbortKind {
    pub fn name(&self) -> &'static str {
        match self {
            AbortKind::AcceptOn => "accept_on",
            AbortKind::RejectOn => "reject_on",
            AbortKind::SyncAcceptOn => "sync_accept_on",
            AbortKind::SyncRejectOn => "sync_reject_on",
        }
    }
    /// Verdict an abort produces: accept passes,
    /// reject fails.
    pub fn verdict(&self) -> bool {
        matches!(self, AbortKind::AcceptOn | AbortKind::SyncAcceptOn)
    }
}

/// Clock edge in a clocking event (IEEE 1800 16.12):
/// `@(posedge sig)`, `@(negedge sig)`, `@(edge sig)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockEdge {
    Posedge,
    Negedge,
    Edge,
}

impl ClockEdge {
    pub fn name(&self) -> &'static str {
        match self {
            ClockEdge::Posedge => "posedge",
            ClockEdge::Negedge => "negedge",
            ClockEdge::Edge => "edge",
        }
    }
}

/// One clocking event. The model has a single tick,
/// `@(posedge clk)`; every other event is authoring /
/// native-SVA only (evaluator/SMT/monitor refuse by
/// name, see `Prop::native_only_error`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockEvent {
    pub edge: ClockEdge,
    pub signal: String,
}

impl ClockEvent {
    pub fn new(edge: ClockEdge, signal: &str) -> ClockEvent {
        ClockEvent {
            edge,
            signal: signal.to_string(),
        }
    }
    /// The single model tick `@(posedge clk)`.
    pub fn single_tick() -> ClockEvent {
        ClockEvent::new(ClockEdge::Posedge, "clk")
    }
    pub fn is_single_tick(&self) -> bool {
        self.edge == ClockEdge::Posedge && self.signal == "clk"
    }
    pub fn to_sv(&self) -> String {
        format!("@({} {})", self.edge.name(), self.signal)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Prop {
    /// Leaf comparison: leaf <op> const, op in ==,!=,<,<=,>,>=;
    /// bare leaf is `leaf != 0`, `!leaf` is `leaf == 0`.
    Leaf { name: String, op: &'static str, value: i128 },
    /// Arithmetic comparison (Tier 2): value-spec calls and
    /// guarded division in invariant/property predicates,
    /// e.g. `hist == count`, `room(count, cap) >= 1`,
    /// `d != 0 && x / d == q` (the division arm).
    ArithCmp {
        lhs: PropExpr,
        op: &'static str,
        rhs: PropExpr,
    },
    Not(Box<Prop>),
    And(Vec<Prop>),
    Or(Vec<Prop>),
    Next(Box<Prop>),
    Delay(u32, Box<Prop>),
    DelayRange(u32, u32, Box<Prop>),
    Eventually(u32, Box<Prop>),
    Until(Box<Prop>, Box<Prop>, u32),
    /// a |-> b : a at t implies b at t.
    Overlap(Box<Prop>, Box<Prop>),
    /// a |=> b : a at t implies b at t+1.
    NonOverlap(Box<Prop>, Box<Prop>),
    /// Followed-by (IEEE 1800 16.12.9): `seq #-# p`
    /// (overlap=true, p starts at a seq match end) /
    /// `seq #=# p` (overlap=false, p starts the cycle
    /// after a match end). Existential dual of
    /// implication: true iff some seq match end has p
    /// holding there -- no seq match is false, never
    /// vacuous (equivalently `not (seq |-> not p)`).
    FollowedBy(bool, Box<Prop>, Box<Prop>),
    DisableIf(Box<Prop>, Box<Prop>),
    /// Abort family: `accept_on (c) p` etc. (see
    /// `AbortKind`); c is a boolean (window-0) condition.
    Abort(AbortKind, Box<Prop>, Box<Prop>),
    /// `strong(seq)` (true) / `weak(seq)` (false): the
    /// sequence must match; unmatched at trace end,
    /// strong fails and weak passes.
    SeqStrength(bool, Box<Prop>),
    /// Ranged always: `always [m:n] p` (strong=false),
    /// `s_always [m:n] p` (strong=true), `always [m:$] p`
    /// (n=None, weak only -- `s_always [m:$]` is
    /// IEEE-illegal and refuses by name in breadth_error).
    RangedAlways(u32, Option<u32>, bool, Box<Prop>),
    /// Ranged eventually: `eventually [m:n] p`
    /// (strong=false, weak), `s_eventually [m:n] p`,
    /// `s_eventually [m:$] p` (n=None, strong only --
    /// `eventually [m:$]` is IEEE-illegal).
    RangedEventually(u32, Option<u32>, bool, Box<Prop>),
    Always(Box<Prop>),
    /// Full LTL: F p, strong (p must occur). SVA
    /// `s_eventually p`.
    StrongEventually(Box<Prop>),
    /// Full LTL: G p, unbounded, nestable (unlike the
    /// trace-bounded `Always`, which unwraps at top level
    /// in monitor/SVA emission). SVA spelling `always p`
    /// (SVA `s_always` requires a bounded range).
    StrongAlways(Box<Prop>),
    /// Full LTL: a U b, strong (b must occur, a until
    /// then). SVA `a s_until b`.
    StrongUntil(Box<Prop>, Box<Prop>),
    /// Full LTL: a W b, weak until (a forever if b never
    /// occurs). SVA `a until b`.
    WeakUntil(Box<Prop>, Box<Prop>),
    /// `a until_with b`: weak overlapping until -- a
    /// holds on every cycle through the first b cycle
    /// (b may never occur). Liveness, like WeakUntil;
    /// equivalent to `a until (a and b)`.
    UntilWith(Box<Prop>, Box<Prop>),
    /// `a s_until_with b`: strong overlapping until --
    /// b must occur and a holds through that cycle.
    StrongUntilWith(Box<Prop>, Box<Prop>),
    /// `a implies b`: property implication (not the
    /// sequence `|->`): b holds if a holds, both
    /// attempted at the same cycle.
    Implies(Box<Prop>, Box<Prop>),
    /// `a iff b`: property equivalence, both attempted
    /// at the same cycle.
    Iff(Box<Prop>, Box<Prop>),
    /// `if (c) p else q`: c is a boolean (window-0)
    /// condition; no else means vacuously true when c
    /// is false.
    If(Box<Prop>, Box<Prop>, Option<Box<Prop>>),
    /// `case (e) v1, v2: p; default: q; endcase`: e and
    /// item values are arithmetic expressions evaluated
    /// at the attempt cycle; the first matching item's
    /// property holds, else the default, else true.
    Case(
        PropExpr,
        Vec<(Vec<PropExpr>, Prop)>,
        Option<Box<Prop>>,
    ),
    /// `nexttime [n] p` (strong=false, weak: passes if
    /// the trace ends before the n-th tick) /
    /// `s_nexttime [n] p` (strong=true: fails then).
    /// Inside a trace with the tick present both are
    /// `##n p`.
    NextTime(u32, bool, Box<Prop>),
    /// $past(p): p at the previous cycle. Attempt cycles in
    /// BMC/monitor compilation must start at >= 1 when present.
    Past(Box<Prop>),
    /// `$past(p, n, enable)`: p at the n-th tick
    /// strictly before the attempt cycle at which
    /// `enable` was true (IEEE 1800 16.9.3 gating
    /// expression; only enabled ticks count). Fixed
    /// depth without enable desugars to nested `Past`.
    /// SMT compilation over a finite unroll is exact
    /// (search over pre-attempt unroll cycles;
    /// insufficient enabled ticks is undecided);
    /// monitor RTL is exact enabled-sample
    /// shift-register state, native SVA spells it
    /// natively.
    PastEnabled(Box<Prop>, u32, Box<Prop>),
    /// Sampled-value system function over an expression:
    /// `$rose(req)`, `$stable(count)`, `$onehot(grant)`,
    /// `$onehot(grant & mask)`.
    SysFn(SysFn, Box<PropExpr>),
    /// Cycle-bounded goto repetition
    /// `p[->count within bound]` (Ratchet spelling, NOT
    /// IEEE `[->count:bound]`): match ends at the
    /// count-th cycle where p holds, within `bound`
    /// cycles of the attempt.
    Goto(Box<Prop>, u32, u32),
    /// IEEE occurrence-range goto `p[->lo:hi]`: match
    /// ends at the lo-th through hi-th cycle where p
    /// holds, whenever they come. Liveness -- no finite
    /// decision window (2026-12-27 divergence fix).
    GotoRange(Box<Prop>, u32, u32),
    /// Unbounded goto repetition `p[->count]` (also
    /// spelled `p[->count:$]`): match ends at the
    /// count-th cycle where p holds, with no bound.
    /// Liveness -- no finite decision window.
    GotoUnbounded(Box<Prop>, u32),
    /// Cycle-bounded non-consecutive repetition
    /// `p[=count within bound]` (Ratchet spelling, NOT
    /// IEEE `[=count:bound]`): match may end at or after
    /// the count-th p cycle (before any further p),
    /// within `bound` cycles.
    NonConsecutive(Box<Prop>, u32, u32),
    /// IEEE occurrence-range non-consecutive
    /// `p[=lo:hi]`: match may end on any cycle where
    /// the p count so far is in lo..=hi. Liveness.
    NonConsecutiveRange(Box<Prop>, u32, u32),
    /// `a intersect b`: both sequences match from the
    /// attempt cycle and end on a common cycle.
    Intersect(Box<Prop>, Box<Prop>),
    /// `e throughout seq`: boolean e holds on every cycle
    /// of a seq match (attempt through match end).
    Throughout(Box<Prop>, Box<Prop>),
    /// `inner within outer`: an inner match is contained
    /// in an outer match starting at the attempt cycle.
    Within(Box<Prop>, Box<Prop>),
    /// `first_match(seq)`: only the earliest-ending match.
    FirstMatch(Box<Prop>),
    /// Consecutive repetition `seq[*lo:hi]` (hi =
    /// Some), `seq[*lo:$]` / `seq[*]` (lo 0) / `seq[+]`
    /// (lo 1) with hi = None. Each repetition starts
    /// the cycle after the previous match ends. A zero
    /// `lo` admits the empty match (zero ticks);
    /// hi = None is liveness (no finite window),
    /// although a failed repetition decides false.
    Repeat(Box<Prop>, u32, Option<u32>),
    /// Unbounded non-consecutive repetition `b[=n]`
    /// (hi = Some(n): exactly n occurrences, match may
    /// end at/after the n-th `b` cycle, before any
    /// further `b`) / `b[=n:$]` (hi = None: n or more
    /// occurrences). No cycle bound: liveness, like
    /// unbounded goto.
    NonConsecutiveUnbounded(Box<Prop>, u32, Option<u32>),
    /// Sequence `a and b`: both match from the attempt
    /// cycle; the composite ends at the later operand
    /// end (an empty operand contributes no end).
    SeqAnd(Box<Prop>, Box<Prop>),
    /// Sequence `a or b`: either matches from the
    /// attempt cycle; ends are the union (an empty
    /// operand contributes the empty match).
    SeqOr(Box<Prop>, Box<Prop>),
    /// Sequence concatenation `a ##[lo:hi] b` (hi =
    /// Some; exact `##n` is lo == hi == n), unbounded
    /// `a ##[lo:$] b` / `##[*]` (lo 0) / `##[+]`
    /// (lo 1) with hi = None: `b` starts `lo..=hi`
    /// cycles after a match of `a` ends, with the
    /// IEEE empty-match concatenation rules.
    Concat(Box<Prop>, u32, Option<u32>, Box<Prop>),
    /// `seq.triggered` (IEEE 1800 16.13.6): boolean, true
    /// at cycle t iff a match of the bounded sequence
    /// (attempted every cycle) ends at t. Attempts before
    /// cycle `window(seq)` are undecided (pre-trace match
    /// starts may end there).
    Triggered(Box<Prop>),
    /// Clocked property/sequence (IEEE 1800 16.12
    /// multi-clock): `@(posedge clk2) p`, nested as in
    /// `req |-> @(posedge clk2) grant` or at statement
    /// level. Authoring/native-SVA only unless the
    /// event is the single tick `@(posedge clk)` (then
    /// it is the identity): the model has no second
    /// clock, so evaluator/SMT/monitor refuse by name
    /// and native emission spells the event for an
    /// external formal/simulation tool.
    Clocked(ClockEvent, Box<Prop>),
    /// `seq.matched` (IEEE 1800 16.13.6): multi-clock
    /// sequence method, true in the destination-clock
    /// cycle a match ends. Authoring/native-SVA only,
    /// like `Clocked` (`.triggered` is the single-clock
    /// form with full route support).
    Matched(Box<Prop>),
    /// Checker packaging (IEEE 1800 17): one statement
    /// of `checker name; ... endchecker`, flattened by
    /// the sva! surface. Authoring/native-SVA only:
    /// native emission spells a `checker` declaration,
    /// evaluator/SMT/monitor refuse by name (the
    /// statements are not evaluated outside the
    /// checker packaging on those routes).
    InChecker(String, Box<Prop>),
}

impl Prop {
    pub fn leaf(name: &str) -> Prop {
        Prop::Leaf {
            name: name.into(),
            op: "!=",
            value: 0,
        }
    }
    pub fn rose(name: &str) -> Prop {
        Prop::SysFn(SysFn::Rose, Box::new(PropExpr::Leaf(name.into())))
    }
    pub fn fell(name: &str) -> Prop {
        Prop::SysFn(SysFn::Fell, Box::new(PropExpr::Leaf(name.into())))
    }
    pub fn stable(name: &str) -> Prop {
        Prop::SysFn(SysFn::Stable, Box::new(PropExpr::Leaf(name.into())))
    }
    pub fn changed(name: &str) -> Prop {
        Prop::SysFn(SysFn::Changed, Box::new(PropExpr::Leaf(name.into())))
    }
    pub fn onehot(name: &str) -> Prop {
        Prop::SysFn(SysFn::OneHot, Box::new(PropExpr::Leaf(name.into())))
    }
    pub fn onehot0(name: &str) -> Prop {
        Prop::SysFn(SysFn::OneHot0, Box::new(PropExpr::Leaf(name.into())))
    }
    pub fn isunknown(name: &str) -> Prop {
        Prop::SysFn(SysFn::IsUnknown, Box::new(PropExpr::Leaf(name.into())))
    }
    /// Sampled-value system function over an arbitrary
    /// expression: `$onehot(grant & mask)`,
    /// `$stable(count + 1)`.
    pub fn sysfn_expr(kind: SysFn, expr: PropExpr) -> Prop {
        Prop::SysFn(kind, Box::new(expr))
    }
    /// `$past(p, n)`: fixed depth; n=0 is `$sampled(p)`.
    pub fn past_n(p: Prop, n: u32) -> Prop {
        let mut out = p;
        for _ in 0..n {
            out = Prop::Past(Box::new(out));
        }
        out
    }
    /// `$past(p, n, enable)`; n=0 is `$sampled(p)`.
    pub fn past_enabled(p: Prop, n: u32, enable: Prop) -> Prop {
        if n == 0 {
            p
        } else {
            Prop::PastEnabled(Box::new(p), n, Box::new(enable))
        }
    }
    /// `$sampled(p)`: census leaves are sampled at the
    /// tick, so this is the identity in the cycle model.
    pub fn sampled(p: Prop) -> Prop {
        p
    }
    pub fn triggered(seq: Prop) -> Prop {
        Prop::Triggered(Box::new(seq))
    }
    /// `@(posedge sig) p` / `@(negedge sig) p`:
    /// multi-clock authoring (native-SVA only unless
    /// the event is the single tick).
    pub fn clocked(edge: ClockEdge, signal: &str, p: Prop) -> Prop {
        Prop::Clocked(ClockEvent::new(edge, signal), Box::new(p))
    }
    /// `seq.matched`: multi-clock sequence method
    /// (native-SVA only).
    pub fn matched(seq: Prop) -> Prop {
        Prop::Matched(Box::new(seq))
    }
    /// One statement of `checker name; ... endchecker`
    /// (native-SVA only packaging).
    pub fn in_checker(name: &str, p: Prop) -> Prop {
        Prop::InChecker(name.to_string(), Box::new(p))
    }

    /// Named refusal for authoring/native-SVA-only
    /// forms (multi-clock clocking events, `.matched`,
    /// checker packaging): the model has a single tick
    /// `@(posedge clk)` and no checker execution, so
    /// evaluator/SMT/monitor refuse by name and native
    /// SVA emission is the only route. None when the
    /// property is single-clock and unpackaged.
    pub fn native_only_error(&self) -> Option<String> {
        match self {
            Prop::Clocked(ev, p) => {
                if ev.is_single_tick() {
                    p.native_only_error()
                } else {
                    Some(format!(
                        "multi-clock clocking event {} is native-SVA-only (refused by name; the model has a single tick @(posedge clk), so evaluator/SMT/monitor have no multi-clock semantics -- native SVA emission spells it for an external formal/simulation tool)",
                        ev.to_sv()
                    ))
                }
            }
            Prop::Matched(_) => Some(
                ".matched sequence method is native-SVA-only (refused by name; .matched is the multi-clock form and the model has a single tick @(posedge clk) -- use .triggered for single-clock routes, native SVA emission spells .matched for an external tool)"
                    .to_string(),
            ),
            Prop::InChecker(name, p) => p.native_only_error().or_else(|| {
                Some(format!(
                    "checker `{name}` packaging is native-SVA-only (refused by name; evaluator/SMT/monitor do not execute checker declarations -- native SVA emission spells the checker for an external formal/simulation tool)"
                ))
            }),
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => None,
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => p.native_only_error(),
            Prop::And(v) | Prop::Or(v) => {
                v.iter().find_map(|p| p.native_only_error())
            }
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::DisableIf(a, b)
            | Prop::Abort(_, a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => {
                a.native_only_error().or_else(|| b.native_only_error())
            }
            Prop::If(c, p, q) => c
                .native_only_error()
                .or_else(|| p.native_only_error())
                .or_else(|| q.as_ref().and_then(|q| q.native_only_error())),
            Prop::Case(e, items, default) => {
                let _ = e;
                items
                    .iter()
                    .find_map(|(_, p)| p.native_only_error())
                    .or_else(|| {
                        default.as_ref().and_then(|q| q.native_only_error())
                    })
            }
        }
    }

    /// Clock signals used by clocking events in this
    /// property (native emission ports), in first-use
    /// order, duplicates removed. The single tick
    /// `clk` is included when spelled.
    pub fn clock_signals(&self) -> Vec<String> {
        fn walk(p: &Prop, out: &mut Vec<String>) {
            match p {
                Prop::Clocked(ev, inner) => {
                    if !out.contains(&ev.signal) {
                        out.push(ev.signal.clone());
                    }
                    walk(inner, out);
                }
                Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => {}
                Prop::Not(q)
                | Prop::Next(q)
                | Prop::Delay(_, q)
                | Prop::DelayRange(_, _, q)
                | Prop::Eventually(_, q)
                | Prop::Always(q)
                | Prop::StrongEventually(q)
                | Prop::StrongAlways(q)
                | Prop::Past(q)
                | Prop::Goto(q, ..)
                | Prop::GotoRange(q, ..)
                | Prop::GotoUnbounded(q, ..)
                | Prop::NonConsecutive(q, ..)
                | Prop::NonConsecutiveRange(q, ..)
                | Prop::Repeat(q, ..)
                | Prop::NonConsecutiveUnbounded(q, ..)
                | Prop::FirstMatch(q)
                | Prop::Triggered(q)
                | Prop::Matched(q)
                | Prop::InChecker(_, q)
                | Prop::SeqStrength(_, q)
                | Prop::RangedAlways(_, _, _, q)
                | Prop::RangedEventually(_, _, _, q)
                | Prop::NextTime(_, _, q) => walk(q, out),
                Prop::And(v) | Prop::Or(v) => {
                    v.iter().for_each(|q| walk(q, out))
                }
                Prop::PastEnabled(a, _, b)
                | Prop::Until(a, b, _)
                | Prop::StrongUntil(a, b)
                | Prop::WeakUntil(a, b)
                | Prop::UntilWith(a, b)
                | Prop::StrongUntilWith(a, b)
                | Prop::Implies(a, b)
                | Prop::Iff(a, b)
                | Prop::Overlap(a, b)
                | Prop::NonOverlap(a, b)
                | Prop::FollowedBy(_, a, b)
                | Prop::DisableIf(a, b)
                | Prop::Abort(_, a, b)
                | Prop::Intersect(a, b)
                | Prop::Throughout(a, b)
                | Prop::Within(a, b)
                | Prop::SeqAnd(a, b)
                | Prop::SeqOr(a, b)
                | Prop::Concat(a, _, _, b) => {
                    walk(a, out);
                    walk(b, out);
                }
                Prop::If(c, q, r) => {
                    walk(c, out);
                    walk(q, out);
                    if let Some(r) = r {
                        walk(r, out);
                    }
                }
                Prop::Case(_, items, default) => {
                    for (_, q) in items {
                        walk(q, out);
                    }
                    if let Some(q) = default {
                        walk(q, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(self, &mut out);
        out
    }
    pub fn implies(a: Prop, b: Prop) -> Prop {
        Prop::Implies(Box::new(a), Box::new(b))
    }
    pub fn iff(a: Prop, b: Prop) -> Prop {
        Prop::Iff(Box::new(a), Box::new(b))
    }
    /// `seq #-# p`: overlapping followed-by.
    pub fn followed_by(seq: Prop, p: Prop) -> Prop {
        Prop::FollowedBy(true, Box::new(seq), Box::new(p))
    }
    /// `seq #=# p`: non-overlapping followed-by.
    pub fn followed_by_next(seq: Prop, p: Prop) -> Prop {
        Prop::FollowedBy(false, Box::new(seq), Box::new(p))
    }
    pub fn nexttime(n: u32, p: Prop) -> Prop {
        Prop::NextTime(n, false, Box::new(p))
    }
    pub fn s_nexttime(n: u32, p: Prop) -> Prop {
        Prop::NextTime(n, true, Box::new(p))
    }
    pub fn until_with(a: Prop, b: Prop) -> Prop {
        Prop::UntilWith(Box::new(a), Box::new(b))
    }
    pub fn s_until_with(a: Prop, b: Prop) -> Prop {
        Prop::StrongUntilWith(Box::new(a), Box::new(b))
    }
    pub fn accept_on(c: Prop, p: Prop) -> Prop {
        Prop::Abort(AbortKind::AcceptOn, Box::new(c), Box::new(p))
    }
    pub fn reject_on(c: Prop, p: Prop) -> Prop {
        Prop::Abort(AbortKind::RejectOn, Box::new(c), Box::new(p))
    }
    pub fn sync_accept_on(c: Prop, p: Prop) -> Prop {
        Prop::Abort(AbortKind::SyncAcceptOn, Box::new(c), Box::new(p))
    }
    pub fn sync_reject_on(c: Prop, p: Prop) -> Prop {
        Prop::Abort(AbortKind::SyncRejectOn, Box::new(c), Box::new(p))
    }
    pub fn strong_seq(seq: Prop) -> Prop {
        Prop::SeqStrength(true, Box::new(seq))
    }
    pub fn weak_seq(seq: Prop) -> Prop {
        Prop::SeqStrength(false, Box::new(seq))
    }
    /// `always [m:n] p` (weak) / `s_always [m:n] p`
    /// (strong=true).
    pub fn ranged_always(m: u32, n: u32, strong: bool, p: Prop) -> Prop {
        Prop::RangedAlways(m, Some(n), strong, Box::new(p))
    }
    /// `eventually [m:n] p` (weak) /
    /// `s_eventually [m:n] p` (strong=true).
    pub fn ranged_eventually(m: u32, n: u32, strong: bool, p: Prop) -> Prop {
        Prop::RangedEventually(m, Some(n), strong, Box::new(p))
    }
    pub fn cmp(name: &str, op: &'static str, value: i128) -> Prop {
        Prop::Leaf {
            name: name.into(),
            op,
            value,
        }
    }
    pub fn leaves(&self, out: &mut BTreeSet<String>) {
        match self {
            Prop::Leaf { name, .. } => {
                out.insert(name.clone());
            }
            Prop::ArithCmp { lhs, rhs, .. } => {
                lhs.leaves(out);
                rhs.leaves(out);
            }
            Prop::SysFn(_, e) => e.leaves(out),
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::Matched(p)
            | Prop::Clocked(_, p)
            | Prop::InChecker(_, p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => p.leaves(out),
            Prop::And(v) | Prop::Or(v) => v.iter().for_each(|p| p.leaves(out)),
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::DisableIf(a, b)
            | Prop::Abort(_, a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => {
                a.leaves(out);
                b.leaves(out);
            }
            Prop::If(c, p, q) => {
                c.leaves(out);
                p.leaves(out);
                if let Some(q) = q {
                    q.leaves(out);
                }
            }
            Prop::Case(e, items, default) => {
                e.leaves(out);
                for (values, p) in items {
                    for v in values {
                        v.leaves(out);
                    }
                    p.leaves(out);
                }
                if let Some(q) = default {
                    q.leaves(out);
                }
            }
        }
    }
    /// Decision window: cycles beyond the attempt cycle the
    /// property may inspect. `always` is unbounded (None).
    pub fn window(&self) -> Option<u32> {
        match self {
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => Some(0),
            Prop::Not(p) => p.window(),
            Prop::And(v) | Prop::Or(v) => {
                let mut m = 0;
                for p in v {
                    m = m.max(p.window()?);
                }
                Some(m)
            }
            Prop::Next(p) => p.window().map(|w| w + 1),
            Prop::Delay(n, p) => p.window().map(|w| w + n),
            Prop::DelayRange(_, n, p) => p.window().map(|w| w + n),
            Prop::Eventually(n, p) => p.window().map(|w| w + n),
            Prop::Until(a, b, n) => Some(a.window()?.max(b.window()?) + n),
            Prop::Implies(a, b) | Prop::Iff(a, b) => {
                Some(a.window()?.max(b.window()?))
            }
            Prop::If(c, p, q) => Some(
                c.window()?
                    .max(p.window()?)
                    .max(match q { Some(q) => q.window()?, None => 0 }),
            ),
            Prop::Case(_, items, default) => {
                let mut m = match default {
                    Some(q) => q.window()?,
                    None => 0,
                };
                for (_, p) in items {
                    m = m.max(p.window()?);
                }
                Some(m)
            }
            Prop::NextTime(n, _, p) => p.window().map(|w| w + n),
            Prop::Overlap(a, b) => {
                if a.is_sequence_form() {
                    // Consequent starts at each antecedent
                    // match end.
                    Some(a.window()? + b.window()?)
                } else {
                    Some(a.window()?.max(b.window()?))
                }
            }
            Prop::NonOverlap(a, b) => {
                if a.is_sequence_form() {
                    Some(a.window()? + 1 + b.window()?)
                } else {
                    Some(a.window()?.max(b.window()? + 1))
                }
            }
            Prop::FollowedBy(overlap, a, b) => {
                let shift = if *overlap { 0 } else { 1 };
                Some(a.window()? + shift + b.window()?)
            }
            Prop::DisableIf(c, p) => Some(c.window()?.max(p.window()?)),
            Prop::Abort(_, c, p) => Some(c.window()?.max(p.window()?)),
            Prop::SeqStrength(_, p) => p.window(),
            Prop::RangedAlways(m, n, _, p)
            | Prop::RangedEventually(m, n, _, p) => match n {
                Some(n) => p.window().map(|w| w + (*n).max(*m)),
                None => None,
            },
            Prop::Always(_)
            | Prop::StrongEventually(_)
            | Prop::StrongAlways(_)
            | Prop::StrongUntil(..)
            | Prop::WeakUntil(..)
            | Prop::UntilWith(..)
            | Prop::StrongUntilWith(..)
            | Prop::GotoRange(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::GotoUnbounded(..)
            | Prop::NonConsecutiveUnbounded(..)
            | Prop::Repeat(_, _, None)
            | Prop::Concat(_, _, None, _) => None,
            Prop::Past(p) => p.window(),
            Prop::PastEnabled(p, _, en) => {
                Some(p.window()?.max(en.window()?))
            }
            Prop::Goto(p, _, bound) | Prop::NonConsecutive(p, _, bound) => {
                p.window().map(|w| w + bound)
            }
            Prop::Repeat(p, _, Some(hi)) => {
                if *hi == 0 {
                    Some(0)
                } else {
                    // Each repetition starts the cycle
                    // after the previous match ends.
                    p.window().map(|w| hi * (w + 1) - 1)
                }
            }
            Prop::SeqAnd(a, b) | Prop::SeqOr(a, b) => {
                Some(a.window()?.max(b.window()?))
            }
            Prop::Concat(a, _, Some(hi), b) => {
                Some(a.window()? + hi + b.window()?)
            }
            Prop::Intersect(a, b) => Some(a.window()?.max(b.window()?)),
            Prop::Throughout(_, seq) => seq.window(),
            Prop::Within(_, outer) => outer.window(),
            Prop::FirstMatch(p) => p.window(),
            // Boolean at the attempt cycle; the history it
            // inspects is accounted by past depth, not window.
            Prop::Triggered(_) => Some(0),
            // Multi-clock / .matched: no window on the
            // single tick (native-SVA only). Checker
            // packaging delegates to the statement.
            Prop::Clocked(ev, p) => {
                if ev.is_single_tick() {
                    p.window()
                } else {
                    None
                }
            }
            Prop::Matched(_) => None,
            Prop::InChecker(_, p) => p.window(),
        }
    }

    /// True when this sequence form admits the empty
    /// match (zero clock ticks, IEEE 1800 16.9.2.1):
    /// a zero-`lo` consecutive repetition, a sequence
    /// `or` with an empty branch, a sequence `and` /
    /// `intersect` / `throughout` / `within` /
    /// `first_match` whose deciding operand(s) admit
    /// it. The empty match is structural (zero
    /// repetitions need no leaf facts), so it always
    /// exists when admitted. Concatenation never
    /// admits it (the empty-match concatenation rules
    /// produce a nonempty match or no match).
    pub fn admits_empty(&self) -> bool {
        match self {
            Prop::Repeat(_, lo, _) => *lo == 0,
            Prop::SeqOr(a, b) => a.admits_empty() || b.admits_empty(),
            Prop::Or(v) => v.iter().any(|p| p.admits_empty()),
            Prop::SeqAnd(a, b) => a.admits_empty() && b.admits_empty(),
            Prop::And(v) => {
                !v.is_empty() && v.iter().all(|p| p.admits_empty())
            }
            Prop::Intersect(a, b) => a.admits_empty() && b.admits_empty(),
            Prop::Throughout(_, seq) => seq.admits_empty(),
            Prop::Within(inner, outer) => {
                inner.admits_empty() && outer.admits_empty()
            }
            Prop::FirstMatch(p) => p.admits_empty(),
            _ => false,
        }
    }

    /// True when this form is a sequence (has match
    /// ends, possibly empty / unbounded), as opposed
    /// to a property form (`s_eventually`, implication,
    /// `always`, disable, ...). Boolean forms are
    /// length-1 sequences. Bounded until is read as a
    /// sequence ending at its `b` cycle, as before.
    pub fn is_sequence_form(&self) -> bool {
        match self {
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => true,
            Prop::Not(inner) => {
                inner.window() == Some(0)
                    && !inner.is_liveness()
                    && !inner.admits_empty()
            }
            Prop::And(v) | Prop::Or(v) => {
                v.iter().all(|p| p.is_sequence_form())
            }
            Prop::Next(inner)
            | Prop::Delay(_, inner)
            | Prop::DelayRange(_, _, inner)
            | Prop::Eventually(_, inner)
            | Prop::Past(inner)
            | Prop::FirstMatch(inner)
            | Prop::Triggered(inner)
            | Prop::Repeat(inner, ..)
            | Prop::NonConsecutiveUnbounded(inner, ..)
            | Prop::Goto(inner, ..)
            | Prop::GotoRange(inner, ..)
            | Prop::GotoUnbounded(inner, ..)
            | Prop::NonConsecutive(inner, ..)
            | Prop::NonConsecutiveRange(inner, ..) => {
                inner.is_sequence_form()
            }
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::Intersect(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => {
                a.is_sequence_form() && b.is_sequence_form()
            }
            Prop::Throughout(e, seq) => {
                e.window() == Some(0)
                    && !e.is_liveness()
                    && !e.admits_empty()
                    && seq.is_sequence_form()
            }
            _ => false,
        }
    }

    /// Named refusal for malformed SVA-breadth operands:
    /// repetition count/bound, liveness or property-form
    /// sequence operands, temporal throughout expression.
    pub fn breadth_error(&self) -> Option<String> {
        fn seq_ok(p: &Prop) -> bool {
            p.is_sequence_form()
        }
        match self {
            Prop::Goto(p, count, bound) | Prop::NonConsecutive(p, count, bound) => {
                let kind = if matches!(self, Prop::Goto(..)) {
                    "goto [->n within bound]"
                } else {
                    "non-consecutive [=n within bound]"
                };
                if *count == 0 {
                    return Some(format!(
                        "{kind} repetition count 0 (named refusal; count >= 1)"
                    ));
                }
                if *bound > 64 {
                    return Some(format!(
                        "{kind} bound {bound} exceeds the named cap 64 (refused by name)"
                    ));
                }
                if *count > bound + 1 {
                    return Some(format!(
                        "{kind} count {count} cannot occur within bound {bound} (named refusal)"
                    ));
                }
                if p.is_liveness() || p.window().is_none() || !seq_ok(p) || p.admits_empty() {
                    return Some(format!(
                        "{kind} operand is not a bounded sequence (named refusal)"
                    ));
                }
                p.breadth_error()
            }
            Prop::GotoRange(p, lo, hi) | Prop::NonConsecutiveRange(p, lo, hi) => {
                let kind = if matches!(self, Prop::GotoRange(..)) {
                    "goto range [->lo:hi]"
                } else {
                    "non-consecutive range [=lo:hi]"
                };
                if *lo == 0 {
                    return Some(format!(
                        "{kind} repetition count 0 (named refusal; lo >= 1)"
                    ));
                }
                if hi < lo {
                    return Some(format!(
                        "{kind} empty occurrence range lo {lo} > hi {hi} (named refusal)"
                    ));
                }
                if *hi > 64 {
                    return Some(format!(
                        "{kind} hi {hi} exceeds the named cap 64 (refused by name)"
                    ));
                }
                if p.is_liveness() || p.window().is_none() || !seq_ok(p) || p.admits_empty() {
                    return Some(format!(
                        "{kind} operand is not a bounded sequence (named refusal)"
                    ));
                }
                p.breadth_error()
            }
            Prop::GotoUnbounded(p, count) => {
                if *count == 0 {
                    return Some(
                        "unbounded goto [->n] repetition count 0 (named refusal; count >= 1)"
                            .into(),
                    );
                }
                if *count > 64 {
                    return Some(format!(
                        "unbounded goto [->n] count {count} exceeds the named cap 64 (refused by name)"
                    ));
                }
                if p.is_liveness() || p.window().is_none() || !seq_ok(p) || p.admits_empty() {
                    return Some(
                        "unbounded goto [->n] operand is not a bounded sequence (named refusal)"
                            .into(),
                    );
                }
                p.breadth_error()
            }
            Prop::Repeat(p, lo, hi) => {
                if *lo > 64 || hi.map(|h| h > 64).unwrap_or(false) {
                    return Some(format!(
                        "consecutive repetition [*lo:hi] lo {lo} hi {hi:?} exceeds the named cap 64 (refused by name)"
                    ));
                }
                if let Some(h) = hi {
                    if h < lo {
                        return Some(format!(
                            "consecutive repetition [*lo:hi] empty range lo {lo} > hi {h} (named refusal)"
                        ));
                    }
                }
                if p.is_liveness()
                    || p.window().is_none()
                    || !seq_ok(p)
                    || p.admits_empty()
                {
                    return Some(
                        "consecutive repetition [*lo:hi] operand is not a bounded nonempty sequence (named refusal; liveness/property/empty-match operands have no repetition step)"
                            .into(),
                    );
                }
                p.breadth_error()
            }
            Prop::NonConsecutiveUnbounded(p, count, hi) => {
                if hi.map(|h| h < *count || h > 64).unwrap_or(false) {
                    return Some(format!(
                        "unbounded non-consecutive [=lo:hi] lo {count} hi {hi:?} is empty or exceeds the named cap 64 (named refusal)"
                    ));
                }
                if *count == 0 {
                    return Some(
                        "unbounded non-consecutive [=n] repetition count 0 (named refusal; count >= 1)"
                            .into(),
                    );
                }
                if *count > 64 {
                    return Some(format!(
                        "unbounded non-consecutive [=n] count {count} exceeds the named cap 64 (refused by name)"
                    ));
                }
                if p.is_liveness()
                    || p.window().is_none()
                    || !seq_ok(p)
                    || p.admits_empty()
                {
                    return Some(
                        "unbounded non-consecutive [=n] operand is not a bounded nonempty sequence (named refusal)"
                            .into(),
                    );
                }
                p.breadth_error()
            }
            Prop::SeqAnd(a, b) | Prop::SeqOr(a, b) => {
                let kind = if matches!(self, Prop::SeqAnd(..)) {
                    "sequence `and`"
                } else {
                    "sequence `or`"
                };
                if !seq_ok(a) || !seq_ok(b) {
                    return Some(format!(
                        "{kind} operand is not a sequence (named refusal; property `and`/`or` over property forms is outside the sequence fragment)"
                    ));
                }
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::Concat(a, lo, hi, b) => {
                if let Some(h) = hi {
                    if h < lo {
                        return Some(format!(
                            "concatenation delay ##[lo:hi] empty range lo {lo} > hi {h} (named refusal)"
                        ));
                    }
                }
                if !seq_ok(a) || !seq_ok(b) {
                    return Some(
                        "concatenation ## operand is not a sequence (named refusal; ## joins sequences, property forms have no match end)"
                            .into(),
                    );
                }
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::Intersect(a, b) => {
                if !seq_ok(a) || !seq_ok(b) || a.window().is_none() || b.window().is_none() {
                    return Some(
                        "intersect operand is not a bounded sequence (named refusal; liveness/property forms have no match end)"
                            .into(),
                    );
                }
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::Throughout(e, seq) => {
                if e.contains_disable() {
                    return Some(
                        "throughout expression contains disable iff (named refusal; disable is a property_spec abort, not a boolean expression)"
                            .into(),
                    );
                }
                if e.window() != Some(0) || e.is_liveness() || e.admits_empty() {
                    return Some(
                        "throughout expression must be boolean (window 0; temporal throughout expression refused by name)"
                            .into(),
                    );
                }
                if !seq_ok(seq) || seq.window().is_none() {
                    return Some(
                        "throughout sequence is not a bounded sequence (named refusal)".into(),
                    );
                }
                e.breadth_error().or_else(|| seq.breadth_error())
            }
            Prop::Within(a, b) => {
                if !seq_ok(a) || !seq_ok(b) || a.window().is_none() || b.window().is_none() {
                    return Some(
                        "within operand is not a bounded sequence (named refusal)".into(),
                    );
                }
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::FirstMatch(p) => {
                if !seq_ok(p) || p.window().is_none() {
                    return Some(
                        "first_match operand is not a bounded sequence (named refusal)".into(),
                    );
                }
                p.breadth_error()
            }
            Prop::Triggered(p) => {
                if p.is_liveness()
                    || !seq_ok(p)
                    || p.window().is_none()
                    || p.admits_empty()
                {
                    return Some(
                        ".triggered operand is not a bounded nonempty sequence (named refusal; liveness/unbounded/empty-match operands have no match end)"
                            .into(),
                    );
                }
                p.breadth_error()
            }
            Prop::Not(p) => {
                if p.admits_empty() {
                    return Some(
                        "negation of an empty-match sequence (named refusal; an empty match has no boolean negation)"
                            .into(),
                    );
                }
                p.breadth_error()
            }
            Prop::PastEnabled(p, n, en) => {
                if *n == 0 || *n > 128 {
                    return Some(format!(
                        "$past(expr, {n}, enable) depth outside 1..=128 (named refusal)"
                    ));
                }
                if p.admits_empty() || p.window() != Some(0) {
                    return Some(
                        "$past of a temporal/empty-match sequence (named refusal; $past takes a boolean expression)".into(),
                    );
                }
                if en.window() != Some(0) || en.is_liveness() || en.admits_empty() {
                    return Some(
                        "$past enable expression is not a boolean expression (named refusal; temporal/liveness enable)".into(),
                    );
                }
                p.breadth_error().or_else(|| en.breadth_error())
            }
            Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Past(p) => {
                if p.admits_empty() {
                    return Some(
                        "delay/$past of an empty-match sequence (named refusal; spell the empty branch inside a ## concatenation, e.g. ##1 seq[*0:hi])"
                            .into(),
                    );
                }
                p.breadth_error()
            }
            Prop::Always(p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p) => p.breadth_error(),
            Prop::And(v) | Prop::Or(v) => v.iter().find_map(|p| p.breadth_error()),
            Prop::Abort(kind, c, p) => {
                if c.window() != Some(0)
                    || c.is_liveness()
                    || c.contains_disable()
                    || c.contains_always()
                {
                    return Some(format!(
                        "{} condition is not a boolean expression (named refusal; temporal/liveness/disable condition has no abort meaning)",
                        kind.name()
                    ));
                }
                if !matches!(p.as_ref(), Prop::Always(_)) && p.contains_always() {
                    return Some(format!(
                        "{} over nested always (named refusal; only a top-level always unwraps per attempt)",
                        kind.name()
                    ));
                }
                c.breadth_error().or_else(|| p.breadth_error())
            }
            Prop::SeqStrength(strong, seq) => {
                let name = if *strong { "strong" } else { "weak" };
                if !seq_ok(seq) {
                    return Some(format!(
                        "{name}(sequence) operand is not a sequence (named refusal; {name} takes a sequence expression, not a property form)"
                    ));
                }
                seq.breadth_error()
            }
            Prop::RangedAlways(m, n, strong, p)
            | Prop::RangedEventually(m, n, strong, p) => {
                let always = matches!(self, Prop::RangedAlways(..));
                let name = match (always, *strong) {
                    (true, true) => "s_always",
                    (true, false) => "always",
                    (false, true) => "s_eventually",
                    (false, false) => "eventually",
                };
                match n {
                    Some(n) => {
                        if n < m {
                            return Some(format!(
                                "{name} [{m}:{n}] empty range (named refusal; m <= n)"
                            ));
                        }
                        if *n > 128 {
                            return Some(format!(
                                "{name} [{m}:{n}] range end exceeds the named expansion cap 128 (refused by name)"
                            ));
                        }
                    }
                    None => {
                        if always && *strong {
                            return Some(
                                "s_always [m:$] unbounded strong always (named refusal; IEEE 1800 16.12.11 requires a bounded range for s_always -- spell always [m:$] or always)"
                                    .into(),
                            );
                        }
                        if !always && !*strong {
                            return Some(
                                "eventually [m:$] unbounded weak eventually (named refusal; IEEE 1800 16.12.13 requires a bounded range for weak eventually -- spell s_eventually [m:$] or eventually [m:n])"
                                    .into(),
                            );
                        }
                        if *m > 128 {
                            return Some(format!(
                                "{name} [{m}:$] range start exceeds the named expansion cap 128 (refused by name)"
                            ));
                        }
                    }
                }
                p.breadth_error()
            }
            Prop::DisableIf(c, p) => {
                if c.window() != Some(0)
                    || c.is_liveness()
                    || c.contains_disable()
                    || c.contains_always()
                    || c.admits_empty()
                {
                    return Some(
                        "disable iff condition is not a boolean expression (named refusal; temporal/liveness/nested-disable condition has no async-abort meaning)"
                            .into(),
                    );
                }
                if !matches!(p.as_ref(), Prop::Always(_)) && p.contains_always() {
                    return Some(
                        "disable iff over nested always (named refusal; only a top-level always unwraps per attempt)"
                            .into(),
                    );
                }
                c.breadth_error().or_else(|| p.breadth_error())
            }
            Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b) => {
                if a.admits_empty() || b.admits_empty() {
                    return Some(
                        "until operand admits the empty match (named refusal; until sides are boolean/property forms)"
                            .into(),
                    );
                }
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
                if a.admits_empty() {
                    return Some(
                        "implication antecedent admits the empty match (named refusal; IEEE 1800 antecedent sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                            .into(),
                    );
                }
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::FollowedBy(overlap, a, b) => {
                let op = if *overlap { "#-#" } else { "#=#" };
                if !seq_ok(a) {
                    return Some(format!(
                        "followed-by {op} left operand is not a sequence (named refusal; IEEE 1800 16.12.9 followed-by takes a sequence expression on the left and a property on the right -- property forms have no match end)"
                    ));
                }
                if a.admits_empty() {
                    return Some(format!(
                        "followed-by {op} sequence admits the empty match (named refusal; IEEE 1800 followed-by sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                    ));
                }
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::Implies(a, b) | Prop::Iff(a, b) => {
                a.breadth_error().or_else(|| b.breadth_error())
            }
            Prop::If(c, p, q) => {
                if c.window() != Some(0)
                    || c.is_liveness()
                    || c.contains_disable()
                    || c.contains_always()
                {
                    return Some(
                        "property if condition is not a boolean expression (named refusal; temporal/liveness/disable condition)"
                            .into(),
                    );
                }
                c.breadth_error()
                    .or_else(|| p.breadth_error())
                    .or_else(|| q.as_ref().and_then(|q| q.breadth_error()))
            }
            Prop::Case(e, items, default) => {
                fn has_div(e: &PropExpr) -> bool {
                    match e {
                        PropExpr::Bin(op, a, b) => {
                            matches!(*op, "/" | "%") || has_div(a) || has_div(b)
                        }
                        PropExpr::Neg(x)
                        | PropExpr::Typed(x, ..)
                        | PropExpr::BitNot(x)
                        | PropExpr::Reduce(_, x)
                        | PropExpr::Past(x, _) | PropExpr::PastEnabled(x, ..) => has_div(x),
                        PropExpr::Ternary(_, a, b) => has_div(a) || has_div(b),
                        PropExpr::Select(base, lo, _) => {
                            has_div(base) || has_div(lo)
                        }
                        PropExpr::Concat(v)
                        | PropExpr::StreamConcat(_, _, v) => {
                            v.iter().any(has_div)
                        }
                        _ => false,
                    }
                }
                if items.is_empty() && default.is_none() {
                    return Some(
                        "property case with no items and no default (named refusal)"
                            .into(),
                    );
                }
                if has_div(e)
                    || items
                        .iter()
                        .any(|(vs, _)| vs.iter().any(has_div))
                {
                    return Some(
                        "division/remainder in property case expression/item (named refusal; guarded division has no case spelling)"
                            .into(),
                    );
                }
                for (_, p) in items {
                    if let Some(err) = p.breadth_error() {
                        return Some(err);
                    }
                }
                default.as_ref().and_then(|q| q.breadth_error())
            }
            Prop::NextTime(_, _, p) => p.breadth_error(),
            Prop::ArithCmp { lhs, rhs, .. } => {
                fn expr_error(e: &PropExpr) -> Option<String> {
                    match e {
                        PropExpr::Ternary(c, a, b) => {
                            if c.window() != Some(0)
                                || c.is_liveness()
                                || c.contains_disable()
                                || matches!(c.as_ref(), Prop::SysFn(..))
                                || matches!(c.as_ref(), Prop::Past(_) | Prop::PastEnabled(..))
                                || matches!(c.as_ref(), Prop::Triggered(_))
                            {
                                return Some(
                                    "ternary ?: condition is not a boolean expression (named refusal; temporal/liveness/sampled-value condition)"
                                        .into(),
                                );
                            }
                            c.breadth_error()
                                .or_else(|| expr_error(a))
                                .or_else(|| expr_error(b))
                        }
                        PropExpr::Select(base, lo, width) => {
                            if *width == 0 || *width > 128 {
                                return Some(format!(
                                    "select width {width} outside 1..=128 (named refusal)"
                                ));
                            }
                            expr_error(base).or_else(|| expr_error(lo))
                        }
                        PropExpr::Bin(_, a, b) => {
                            expr_error(a).or_else(|| expr_error(b))
                        }
                        PropExpr::Concat(v)
                        | PropExpr::StreamConcat(_, _, v) => {
                            if let PropExpr::StreamConcat(_, slice, _) = e
                            {
                                if *slice == 0 || *slice > 128 {
                                    return Some(format!(
                                        "streaming concatenation slice size {slice} outside 1..=128 (named refusal)"
                                    ));
                                }
                            }
                            if v.is_empty() {
                                return Some(
                                    "empty concatenation {} (named refusal)"
                                        .into(),
                                );
                            }
                            if let Some(w) = e.static_width() {
                                if w > 128 {
                                    return Some(format!(
                                        "concatenation width {w} exceeds 128 (named refusal)"
                                    ));
                                }
                            }
                            for operand in v {
                                if matches!(operand, PropExpr::Const(_)) {
                                    return Some(
                                        "unsized constant operand in concatenation {..} (IEEE requires sized operands; spell a sized literal; named refusal)"
                                            .into(),
                                    );
                                }
                                if let Some(err) = expr_error(operand) {
                                    return Some(err);
                                }
                            }
                            None
                        }
                        PropExpr::Neg(x)
                        | PropExpr::Typed(x, ..)
                        | PropExpr::BitNot(x)
                        | PropExpr::Reduce(_, x)
                        | PropExpr::CountOnes(x)
                        | PropExpr::Past(x, _) => expr_error(x),
                        PropExpr::PastEnabled(x, n, en) => {
                            if *n == 0 || *n > 128 {
                                return Some(format!(
                                    "$past(expr, {n}, enable) depth outside 1..=128 (named refusal)"
                                ));
                            }
                            en.breadth_error().or_else(|| expr_error(x))
                        }
                        _ => None,
                    }
                }
                expr_error(lhs).or_else(|| expr_error(rhs))
            }
            Prop::SysFn(kind, e) => {
                // Reuse the arithmetic-operand checks by
                // viewing the operand as a comparison side.
                let probe = Prop::ArithCmp {
                    lhs: (**e).clone(),
                    op: "!=",
                    rhs: PropExpr::Const(0),
                };
                let _ = kind;
                probe.breadth_error()
            }
            Prop::Leaf { .. } => None,
            // Authoring/native-only forms: malformed
            // operands inside still refuse by name here;
            // the form itself is native_only_error.
            Prop::Clocked(_, p) | Prop::Matched(p) | Prop::InChecker(_, p) => {
                p.breadth_error()
            }
        }
    }

    /// True when the property contains an unbounded LTL
    /// operator (strong eventually/always/until, weak
    /// until): no finite decision window, monitor/SMT
    /// compilation refuses by name, discharge is ranking
    /// (`crate::ltl`) or native SVA to an external tool.
    pub fn is_liveness(&self) -> bool {
        match self {
            Prop::StrongEventually(_)
            | Prop::StrongAlways(_)
            | Prop::StrongUntil(..)
            | Prop::WeakUntil(..)
            | Prop::UntilWith(..)
            | Prop::StrongUntilWith(..)
            | Prop::GotoRange(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::GotoUnbounded(..)
            | Prop::NonConsecutiveUnbounded(..)
            | Prop::Repeat(_, _, None)
            | Prop::Concat(_, _, None, _)
            | Prop::RangedAlways(_, None, ..)
            | Prop::RangedEventually(_, None, ..) => true,
            // Multi-clock / .matched have no finite
            // single-tick window (native-SVA only).
            Prop::Matched(_) => true,
            Prop::Clocked(ev, p) => {
                !ev.is_single_tick() || p.is_liveness()
            }
            Prop::InChecker(_, p) => p.is_liveness(),
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => false,
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => p.is_liveness(),
            Prop::And(v) | Prop::Or(v) => v.iter().any(|p| p.is_liveness()),
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::DisableIf(a, b)
            | Prop::Abort(_, a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => a.is_liveness() || b.is_liveness(),
            Prop::If(c, p, q) => {
                c.is_liveness()
                    || p.is_liveness()
                    || q.as_ref().is_some_and(|q| q.is_liveness())
            }
            Prop::Case(_, items, default) => {
                items.iter().any(|(_, p)| p.is_liveness())
                    || default.as_ref().is_some_and(|q| q.is_liveness())
            }
        }
    }

    /// True when the property contains a `disable iff`
    /// abort anywhere (nested combinator form included).
    pub fn contains_disable(&self) -> bool {
        match self {
            Prop::DisableIf(..) => true,
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => false,
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::Matched(p)
            | Prop::Clocked(_, p)
            | Prop::InChecker(_, p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => p.contains_disable(),
            Prop::And(v) | Prop::Or(v) => v.iter().any(|p| p.contains_disable()),
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::Abort(_, a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => a.contains_disable() || b.contains_disable(),
            Prop::If(c, p, q) => {
                c.contains_disable()
                    || p.contains_disable()
                    || q.as_ref().is_some_and(|q| q.contains_disable())
            }
            Prop::Case(_, items, default) => {
                items.iter().any(|(_, p)| p.contains_disable())
                    || default.as_ref().is_some_and(|q| q.contains_disable())
            }
        }
    }

    /// True when the property contains an abort operator
    /// (`accept_on` family) anywhere.
    pub fn contains_abort(&self) -> bool {
        match self {
            Prop::Abort(..) => true,
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => false,
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::Matched(p)
            | Prop::Clocked(_, p)
            | Prop::InChecker(_, p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => p.contains_abort(),
            Prop::And(v) | Prop::Or(v) => v.iter().any(|p| p.contains_abort()),
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::DisableIf(a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Within(a, b) => a.contains_abort() || b.contains_abort(),
            Prop::Concat(a, _, _, b) => a.contains_abort() || b.contains_abort(),
            Prop::If(c, p, q) => {
                c.contains_abort()
                    || p.contains_abort()
                    || q.as_ref().is_some_and(|q| q.contains_abort())
            }
            Prop::Case(_, items, default) => {
                items.iter().any(|(_, p)| p.contains_abort())
                    || default.as_ref().is_some_and(|q| q.contains_abort())
            }
        }
    }

    /// True when the property contains trace-bounded
    /// `always` anywhere.
    pub fn contains_always(&self) -> bool {
        match self {
            Prop::Always(_) => true,
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => false,
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::Matched(p)
            | Prop::Clocked(_, p)
            | Prop::InChecker(_, p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => p.contains_always(),
            Prop::And(v) | Prop::Or(v) => v.iter().any(|p| p.contains_always()),
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::DisableIf(a, b)
            | Prop::Abort(_, a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => a.contains_always() || b.contains_always(),
            Prop::If(c, p, q) => {
                c.contains_always()
                    || p.contains_always()
                    || q.as_ref().is_some_and(|q| q.contains_always())
            }
            Prop::Case(_, items, default) => {
                items.iter().any(|(_, p)| p.contains_always())
                    || default.as_ref().is_some_and(|q| q.contains_always())
            }
        }
    }

    /// True when the property contains a
    /// `$past(expr, n, enable)` anywhere, boolean or
    /// arithmetic position. Such properties compile to
    /// SMT through the three-valued decided pair: an
    /// attempt with fewer than n enabled ticks before
    /// it (or an undecided enable in the scan) is
    /// undecided, never a pass or a fail.
    pub fn contains_past_enabled(&self) -> bool {
        match self {
            Prop::PastEnabled(..) => true,
            Prop::Leaf { .. } => false,
            Prop::ArithCmp { lhs, rhs, .. } => {
                lhs.contains_past_enabled()
                    || rhs.contains_past_enabled()
            }
            Prop::SysFn(_, e) => e.contains_past_enabled(),
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::Matched(p)
            | Prop::Clocked(_, p)
            | Prop::InChecker(_, p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => p.contains_past_enabled(),
            Prop::And(v) | Prop::Or(v) => {
                v.iter().any(|p| p.contains_past_enabled())
            }
            Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::Abort(_, a, b)
            | Prop::DisableIf(a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => {
                a.contains_past_enabled() || b.contains_past_enabled()
            }
            Prop::If(c, p, q) => {
                c.contains_past_enabled()
                    || p.contains_past_enabled()
                    || q.as_ref()
                        .is_some_and(|q| q.contains_past_enabled())
            }
            Prop::Case(e, items, default) => {
                e.contains_past_enabled()
                    || items.iter().any(|(values, p)| {
                        values
                            .iter()
                            .any(|v| v.contains_past_enabled())
                            || p.contains_past_enabled()
                    })
                    || default
                        .as_ref()
                        .is_some_and(|q| q.contains_past_enabled())
            }
        }
    }

    /// Concrete evaluation at cycle `t` over trace rows (leaf
    /// values per cycle). None = undecided within the trace
    /// (attempt still in flight at trace end; never a pass).
    pub fn eval(&self, rows: &[BTreeMap<String, u128>], t: usize) -> Option<bool> {
        self.eval_inner(rows, t, true)
    }

    /// Concrete evaluation at a leaf-width binding: IEEE
    /// expression sizing (see `bind_leaf_widths`), exact
    /// for the width forms unbound `eval` leaves
    /// undecided (bare `~x`, `&x`, signed-sized-vs-leaf,
    /// bare-leaf concat, truncating arithmetic).
    pub fn eval_with_widths(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
        widths: &LeafWidths,
    ) -> Option<bool> {
        self.bind_leaf_widths(widths).eval(rows, t)
    }

    /// Evaluator with an explicit end-of-time flag:
    /// `final_trace` false means `rows` is a prefix of a
    /// longer trace, so weak/strong `nexttime` past the
    /// prefix is undecided (its verdict is only decided
    /// by the tick arriving or by time ending). The
    /// disable-abort decision scan uses prefixes.
    fn eval_inner(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
        final_trace: bool,
    ) -> Option<bool> {
        match self {
            Prop::Leaf { name, op, value } => {
                let row = rows.get(t)?;
                let v = *row.get(name)? as i128;
                Some(match *op {
                    "==" => v == *value,
                    "!=" => v != *value,
                    "<" => v < *value,
                    "<=" => v <= *value,
                    ">" => v > *value,
                    ">=" => v >= *value,
                    _ => unreachable!(),
                })
            }
            Prop::ArithCmp { lhs, op, rhs } => {
                // Signed sized literal against a
                // leaf-width-dependent side: the bound
                // width decides sign extension, which
                // trace rows do not carry (module doc).
                fn signed_sized(e: &PropExpr) -> bool {
                    matches!(e, PropExpr::SizedConst(_, _, true))
                }
                fn width_known(e: &PropExpr) -> bool {
                    sv_const_fold(e).is_some() || e.static_width().is_some()
                }
                if (signed_sized(lhs) && !width_known(rhs))
                    || (signed_sized(rhs) && !width_known(lhs))
                {
                    return None;
                }
                let x = lhs.eval_hist(rows, t, None)?;
                let y = rhs.eval_hist(rows, t, None)?;
                Some(match *op {
                    "==" => x == y,
                    "!=" => x != y,
                    "<" => x < y,
                    "<=" => x <= y,
                    ">" => x > y,
                    ">=" => x >= y,
                    _ => unreachable!(),
                })
            }
            Prop::Not(p) => p.eval_inner(rows, t, final_trace).map(|b| !b),
            Prop::And(v) => {
                let mut undecided = false;
                for p in v {
                    match p.eval_inner(rows, t, final_trace) {
                        Some(false) => return Some(false),
                        None => undecided = true,
                        Some(true) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(true)
                }
            }
            Prop::Or(v) => {
                let mut undecided = false;
                for p in v {
                    match p.eval_inner(rows, t, final_trace) {
                        Some(true) => return Some(true),
                        None => undecided = true,
                        Some(false) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(false)
                }
            }
            Prop::Next(p) => p.eval_inner(rows, t + 1, final_trace),
            Prop::Delay(n, p) => p.eval_inner(rows, t + *n as usize, final_trace),
            Prop::DelayRange(m, n, p) => {
                let mut undecided = false;
                for k in *m..=*n {
                    match p.eval_inner(rows, t + k as usize, final_trace) {
                        Some(true) => return Some(true),
                        None => undecided = true,
                        Some(false) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(false)
                }
            }
            Prop::Eventually(n, p) => {
                Prop::DelayRange(0, *n, p.clone()).eval_inner(rows, t, final_trace)
            }
            Prop::Until(a, b, n) => {
                for k in 0..=*n {
                    match b.eval_inner(rows, t + k as usize, final_trace) {
                        Some(true) => return Some(true),
                        None => return None,
                        Some(false) => match a.eval_inner(rows, t + k as usize, final_trace) {
                            Some(true) => {}
                            Some(false) => return Some(false),
                            None => return None,
                        },
                    }
                }
                Some(false)
            }
            Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
                let shift = if matches!(self, Prop::NonOverlap(..)) {
                    1
                } else {
                    0
                };
                if a.is_sequence_form() {
                    // IEEE implication: the consequent
                    // starts at each antecedent match end
                    // (overlap) or the cycle after it
                    // (non-overlap). No antecedent match
                    // is vacuous; an undecided antecedent
                    // (more match ends may come) or an
                    // undecided consequent is undecided.
                    if a.admits_empty() || self.breadth_error().is_some() {
                        return None;
                    }
                    if let Some(w) = a.window() {
                        // Bounded antecedent: decide per
                        // match-end offset, exactly as the
                        // SMT/monitor decided pair does. An
                        // offset already decided no-match
                        // (e.g. a goto count that can no
                        // longer be reached within its
                        // bound) or with the consequent
                        // already true does not keep the
                        // attempt undecided until the bound
                        // expires, so a disable after that
                        // cycle does not abort a decided
                        // implication. The match-ends set
                        // backs up forms match_end_decided
                        // does not decide ($rose/.triggered
                        // antecedents).
                        let (ends, _empty, undecided) =
                            a.match_ends2(rows, t);
                        let mut und = false;
                        for o in 0..=w {
                            let end = t + o as usize;
                            let matched = match a
                                .match_end_decided(rows, t, end)
                            {
                                Some(v) => Some(v),
                                None if ends.contains(&end) => {
                                    Some(true)
                                }
                                None if !undecided => Some(false),
                                None => None,
                            };
                            let cons = b.eval_inner(
                                rows,
                                end + shift,
                                final_trace,
                            );
                            match (matched, cons) {
                                (Some(true), Some(false)) => {
                                    return Some(false)
                                }
                                (Some(false), _)
                                | (_, Some(true)) => {}
                                _ => und = true,
                            }
                        }
                        return if und { None } else { Some(true) };
                    }
                    let (ends, _empty, undecided) = a.match_ends2(rows, t);
                    let mut und = undecided;
                    for end in ends {
                        match b.eval_inner(rows, end + shift, final_trace) {
                            Some(false) => return Some(false),
                            Some(true) => {}
                            None => und = true,
                        }
                    }
                    if und {
                        None
                    } else {
                        Some(true)
                    }
                } else {
                    match a.eval_inner(rows, t, final_trace) {
                        Some(false) => Some(true),
                        Some(true) => b.eval_inner(rows, t + shift, final_trace),
                        None => None,
                    }
                }
            }
            Prop::FollowedBy(overlap, a, b) => {
                // Existential match end: true iff p holds
                // at (overlap) / the cycle after (non-
                // overlap) some seq match end. No match
                // decided is false; a possible future
                // match or undecided p at a match end is
                // undecided. Dual of implication.
                if self.breadth_error().is_some() {
                    return None;
                }
                let shift = if *overlap { 0 } else { 1 };
                if let Some(w) = a.window() {
                    // Bounded sequence: per-offset decision,
                    // dual of the implication arm above and
                    // exact against the SMT/monitor pair
                    // under a disable/abort scan.
                    let (ends, _empty, undecided) =
                        a.match_ends2(rows, t);
                    let mut und = false;
                    for o in 0..=w {
                        let end = t + o as usize;
                        let matched =
                            match a.match_end_decided(rows, t, end) {
                                Some(v) => Some(v),
                                None if ends.contains(&end) => {
                                    Some(true)
                                }
                                None if !undecided => Some(false),
                                None => None,
                            };
                        let cons =
                            b.eval_inner(rows, end + shift, final_trace);
                        match (matched, cons) {
                            (Some(true), Some(true)) => {
                                return Some(true)
                            }
                            (Some(false), _) | (_, Some(false)) => {}
                            _ => und = true,
                        }
                    }
                    return if und { None } else { Some(false) };
                }
                let (ends, _empty, undecided) = a.match_ends2(rows, t);
                let mut und = undecided;
                for end in ends {
                    match b.eval_inner(rows, end + shift, final_trace) {
                        Some(true) => return Some(true),
                        Some(false) => {}
                        None => und = true,
                    }
                }
                if und {
                    None
                } else {
                    Some(false)
                }
            }
            Prop::DisableIf(c, p) => {
                // True async abort: c at any cycle from the
                // attempt start through p's deciding cycle
                // (inclusive) aborts the attempt -- undecided,
                // never a pass and never a cover hit. A c
                // after p decided does not retroactively
                // abort. Decision cycle is the first trace
                // prefix on which p decides (prefix verdicts
                // are stable for every form except trace-
                // bounded `always`, whose true verdict is
                // only confirmed at trace end; nested
                // `always` under disable refuses by name in
                // breadth_error).
                if self.breadth_error().is_some() || t >= rows.len() {
                    return None;
                }
                let mut decision: Option<(bool, usize)> = None;
                if matches!(p.as_ref(), Prop::Always(_)) {
                    for d in t..rows.len() {
                        if p.eval_inner(&rows[..=d], t, false) == Some(false) {
                            decision = Some((false, d));
                            break;
                        }
                    }
                    if decision.is_none() && p.eval(rows, t) == Some(true) {
                        decision = Some((true, rows.len() - 1));
                    }
                } else {
                    for d in t..rows.len() {
                        if let Some(v) = p.eval_inner(&rows[..=d], t, false) {
                            decision = Some((v, d));
                            break;
                        }
                    }
                    // End-of-time verdict (weak/strong
                    // nexttime past the trace end) decides
                    // at the last cycle.
                    if decision.is_none() {
                        if let Some(v) = p.eval(rows, t) {
                            decision = Some((v, rows.len() - 1));
                        }
                    }
                }
                let last = decision.map(|(_, d)| d).unwrap_or(rows.len() - 1);
                for k in t..=last {
                    match c.eval_inner(rows, k, final_trace) {
                        Some(true) => return None, // aborted
                        Some(false) => {}
                        // Undecided condition (history at
                        // cycle 0, missing leaf): abort
                        // cannot be ruled out before the
                        // decision, so undecided.
                        None => return None,
                    }
                }
                decision.map(|(v, _)| v)
            }
            Prop::Abort(kind, c, p) => {
                // Abort with a verdict: c at any cycle
                // from the attempt start through p's
                // deciding cycle inclusive produces the
                // accept (pass) / reject (fail) verdict,
                // winning over p at the deciding cycle;
                // c after the decision does not
                // retroactively change it. Mirrors the
                // disable-if decision scan.
                if self.breadth_error().is_some() || t >= rows.len() {
                    return None;
                }
                let mut decision: Option<(bool, usize)> = None;
                if matches!(p.as_ref(), Prop::Always(_)) {
                    for d in t..rows.len() {
                        if p.eval_inner(&rows[..=d], t, false) == Some(false) {
                            decision = Some((false, d));
                            break;
                        }
                    }
                    if decision.is_none() && p.eval(rows, t) == Some(true) {
                        decision = Some((true, rows.len() - 1));
                    }
                } else {
                    for d in t..rows.len() {
                        if let Some(v) = p.eval_inner(&rows[..=d], t, false) {
                            decision = Some((v, d));
                            break;
                        }
                    }
                    if decision.is_none() {
                        if let Some(v) = p.eval(rows, t) {
                            decision = Some((v, rows.len() - 1));
                        }
                    }
                }
                let last = decision.map(|(_, d)| d).unwrap_or(rows.len() - 1);
                for k in t..=last {
                    match c.eval_inner(rows, k, final_trace) {
                        Some(true) => return Some(kind.verdict()),
                        Some(false) => {}
                        None => return None,
                    }
                }
                decision.map(|(v, _)| v)
            }
            Prop::SeqStrength(strong, seq) => {
                if self.breadth_error().is_some() {
                    return None;
                }
                match seq.eval_inner(rows, t, final_trace) {
                    Some(v) => Some(v),
                    None => {
                        // Unmatched at trace end: strong
                        // fails, weak passes -- but only
                        // when the undecided verdict is
                        // because time ran out (window past
                        // the trace end, or a liveness
                        // sequence), not an unknown operand
                        // inside the trace.
                        let ran_out = seq.is_liveness()
                            || match seq.window() {
                                Some(w) => t + w as usize >= rows.len(),
                                None => true,
                            };
                        if final_trace && ran_out && t < rows.len() {
                            Some(!*strong)
                        } else {
                            None
                        }
                    }
                }
            }
            Prop::RangedAlways(m, n, strong, p) => {
                if self.breadth_error().is_some() || t >= rows.len() {
                    return None;
                }
                let end = n.map(|n| t + n as usize);
                let mut undecided = false;
                let mut k = t + *m as usize;
                loop {
                    if let Some(e) = end {
                        if k > e {
                            break;
                        }
                    }
                    if k >= rows.len() {
                        // Time ended inside the range:
                        // weak passes (p held on every
                        // tick that occurred), strong
                        // fails; a prefix is undecided.
                        // Unbounded always never confirms.
                        if end.is_none() || undecided {
                            return None;
                        }
                        return if final_trace {
                            Some(!*strong)
                        } else {
                            None
                        };
                    }
                    match p.eval_inner(rows, k, final_trace) {
                        Some(false) => return Some(false),
                        None => undecided = true,
                        Some(true) => {}
                    }
                    k += 1;
                }
                if undecided {
                    None
                } else {
                    Some(true)
                }
            }
            Prop::RangedEventually(m, n, strong, p) => {
                if self.breadth_error().is_some() || t >= rows.len() {
                    return None;
                }
                let end = n.map(|n| t + n as usize);
                let mut undecided = false;
                let mut k = t + *m as usize;
                loop {
                    if let Some(e) = end {
                        if k > e {
                            break;
                        }
                    }
                    if k >= rows.len() {
                        // Time ended before p occurred in
                        // range: weak passes, strong
                        // fails; a prefix is undecided.
                        if undecided {
                            return None;
                        }
                        return if final_trace {
                            Some(!*strong)
                        } else {
                            None
                        };
                    }
                    match p.eval_inner(rows, k, final_trace) {
                        Some(true) => return Some(true),
                        None => undecided = true,
                        Some(false) => {}
                    }
                    k += 1;
                }
                if undecided {
                    None
                } else {
                    Some(false)
                }
            }
            Prop::Past(p) => {
                if t == 0 {
                    None
                } else {
                    p.eval_inner(rows, t - 1, final_trace)
                }
            }
            Prop::PastEnabled(p, n, en) => {
                if *n == 0 {
                    return p.eval_inner(rows, t, final_trace);
                }
                let mut seen = 0u32;
                let mut k = t;
                while k > 0 {
                    k -= 1;
                    match en.eval_inner(rows, k, final_trace) {
                        Some(true) => {
                            seen += 1;
                            if seen == *n {
                                return p.eval_inner(rows, k, final_trace);
                            }
                        }
                        Some(false) => {}
                        None => return None,
                    }
                }
                None
            }
            Prop::SysFn(kind, e) => {
                // $isunknown decides without inspecting the
                // operand value (2-state constant-false),
                // but a missing leaf still leaves the
                // attempt undecided, as before.
                let cur = e.sysfn_operand_value(rows, t);
                Some(match kind {
                    // 2-state model: no X/Z bits (named
                    // boundary; monitor/native spell
                    // $isunknown for 4-state tools).
                    SysFn::IsUnknown => {
                        cur?;
                        false
                    }
                    SysFn::OneHot => cur?.count_ones() == 1,
                    SysFn::OneHot0 => cur?.count_ones() <= 1,
                    SysFn::Rose | SysFn::Fell | SysFn::Stable | SysFn::Changed => {
                        if t == 0 {
                            return None;
                        }
                        let cur = cur?;
                        let prev = e.sysfn_operand_value(rows, t - 1)?;
                        match kind {
                            SysFn::Rose => cur & 1 == 1 && prev & 1 == 0,
                            SysFn::Fell => cur & 1 == 0 && prev & 1 == 1,
                            SysFn::Stable => cur == prev,
                            SysFn::Changed => cur != prev,
                            _ => unreachable!(),
                        }
                    }
                })
            }
            Prop::StrongEventually(p) => {
                // F p on a finite trace: true once p holds,
                // false only if p is decided false at every
                // remaining cycle AND the trace is known
                // complete -- it never is here, so an
                // undischarged obligation is undecided.
                for tt in t..rows.len() {
                    if p.eval_inner(rows, tt, final_trace) == Some(true) {
                        return Some(true);
                    }
                }
                None
            }
            Prop::StrongAlways(p) => {
                // G p: false at the first decided-false
                // cycle; otherwise undecided (the trace
                // cannot confirm forever). Nested fairness
                // G F p therefore never passes on a finite
                // trace and fails only through an inner
                // decided-false (e.g. G of a safety body).
                for tt in t..rows.len() {
                    if p.eval_inner(rows, tt, final_trace) == Some(false) {
                        return Some(false);
                    }
                }
                None
            }
            Prop::StrongUntil(a, b) => {
                for tt in t..rows.len() {
                    match b.eval_inner(rows, tt, final_trace) {
                        Some(true) => return Some(true),
                        None => return None,
                        Some(false) => match a.eval_inner(rows, tt, final_trace) {
                            Some(true) => {}
                            Some(false) => return Some(false),
                            None => return None,
                        },
                    }
                }
                None // b never occurred: strong obligation open
            }
            Prop::WeakUntil(a, b) => {
                for tt in t..rows.len() {
                    match b.eval_inner(rows, tt, final_trace) {
                        Some(true) => return Some(true),
                        None => return None,
                        Some(false) => match a.eval_inner(rows, tt, final_trace) {
                            Some(true) => {}
                            Some(false) => return Some(false),
                            None => return None,
                        },
                    }
                }
                None // a held to trace end; forever unconfirmed
            }
            Prop::UntilWith(a, b) | Prop::StrongUntilWith(a, b) => {
                // Overlapping until: a through the first
                // b cycle. a false anywhere up to and
                // including that cycle fails, even if b
                // holds there.
                for tt in t..rows.len() {
                    match a.eval_inner(rows, tt, final_trace) {
                        Some(false) => return Some(false),
                        None => return None,
                        Some(true) => match b.eval_inner(rows, tt, final_trace) {
                            Some(true) => return Some(true),
                            None => return None,
                            Some(false) => {}
                        },
                    }
                }
                None // b never occurred; forever unconfirmed
            }
            Prop::Implies(a, b) => match a.eval_inner(rows, t, final_trace) {
                Some(false) => Some(true),
                Some(true) => b.eval_inner(rows, t, final_trace),
                None => match b.eval_inner(rows, t, final_trace) {
                    Some(true) => Some(true),
                    _ => None,
                },
            },
            Prop::Iff(a, b) => {
                match (
                    a.eval_inner(rows, t, final_trace),
                    b.eval_inner(rows, t, final_trace),
                ) {
                    (Some(x), Some(y)) => Some(x == y),
                    _ => None,
                }
            }
            Prop::If(c, p, q) => {
                if self.breadth_error().is_some() {
                    return None;
                }
                match c.eval_inner(rows, t, final_trace) {
                    Some(true) => p.eval_inner(rows, t, final_trace),
                    Some(false) => match q {
                        Some(q) => q.eval_inner(rows, t, final_trace),
                        None => Some(true),
                    },
                    None => {
                        let pv = p.eval_inner(rows, t, final_trace);
                        let qv = match q {
                            Some(q) => q.eval_inner(rows, t, final_trace),
                            None => Some(true),
                        };
                        if pv.is_some() && pv == qv {
                            pv
                        } else {
                            None
                        }
                    }
                }
            }
            Prop::Case(e, items, default) => {
                if self.breadth_error().is_some() {
                    return None;
                }
                let scrutinee = e.eval_hist(rows, t, None);
                let mut possible: Vec<Option<bool>> = Vec::new();
                let mut matched = false;
                for (values, p) in items {
                    let mut item_match = Some(false);
                    for v in values {
                        match (scrutinee, v.eval_hist(rows, t, None)) {
                            (Some(x), Some(y)) if x == y => {
                                item_match = Some(true);
                                break;
                            }
                            (Some(_), Some(_)) => {}
                            _ => item_match = None,
                        }
                    }
                    match item_match {
                        Some(true) => {
                            return p.eval_inner(rows, t, final_trace);
                        }
                        Some(false) => {}
                        None => {
                            matched = true;
                            possible.push(p.eval_inner(rows, t, final_trace));
                        }
                    }
                }
                let fallback = match default {
                    Some(q) => q.eval_inner(rows, t, final_trace),
                    None => Some(true),
                };
                if !matched {
                    return fallback;
                }
                possible.push(fallback);
                if possible.iter().all(|v| v.is_some())
                    && possible.iter().all(|v| *v == possible[0])
                {
                    possible[0]
                } else {
                    None
                }
            }
            Prop::NextTime(n, strong, p) => {
                if t >= rows.len() {
                    None
                } else if t + (*n as usize) < rows.len() {
                    p.eval_inner(rows, t + *n as usize, final_trace)
                } else if final_trace {
                    // Time ended before the n-th tick:
                    // weak nexttime passes, strong fails.
                    Some(!*strong)
                } else {
                    None
                }
            }
            Prop::Goto(..)
            | Prop::GotoRange(..)
            | Prop::GotoUnbounded(..)
            | Prop::NonConsecutive(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::Repeat(..)
            | Prop::NonConsecutiveUnbounded(..)
            | Prop::SeqAnd(..)
            | Prop::SeqOr(..)
            | Prop::Concat(..)
            | Prop::Intersect(..)
            | Prop::Throughout(..)
            | Prop::Within(..)
            | Prop::FirstMatch(_) => {
                if self.breadth_error().is_some() {
                    return None;
                }
                let (ends, empty, undecided) = self.match_ends2(rows, t);
                if empty || !ends.is_empty() {
                    Some(true)
                } else if !undecided {
                    Some(false)
                } else if let Some(w) = self.window() {
                    // Logical early false: every possible
                    // match end is already decided false
                    // (e.g. goto count unreachable with the
                    // cycles left), even though the bound
                    // cycle is not in the trace yet. This
                    // is the SMT/monitor pair's false arm,
                    // so disable-abort decision time agrees
                    // across routes.
                    if (0..=w).all(|o| {
                        self.match_end_decided(rows, t, t + o as usize)
                            == Some(false)
                    }) {
                        Some(false)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Prop::Triggered(seq) => {
                if self.breadth_error().is_some() {
                    return None;
                }
                let w = seq.window().unwrap() as usize;
                let mut undecided = t < w;
                for start in t.saturating_sub(w)..=t {
                    // Exact end-at-t decision: a sequence
                    // that may still end after t does not
                    // make .triggered at t undecided (the
                    // monitor decides at t).
                    match seq.match_end_decided(rows, start, t) {
                        Some(true) => return Some(true),
                        Some(false) => {}
                        None => undecided = true,
                    }
                }
                if undecided {
                    None
                } else {
                    Some(false)
                }
            }
            // Authoring/native-only forms: undecided on
            // the single tick, never a pass (the named
            // refusal is native_only_error / eval_checked).
            Prop::Clocked(ev, p) => {
                if ev.is_single_tick() {
                    p.eval_inner(rows, t, final_trace)
                } else {
                    None
                }
            }
            Prop::Matched(_) | Prop::InChecker(_, _) => None,
            Prop::Always(p) => {
                let mut undecided = false;
                for tt in t..rows.len() {
                    match p.eval_inner(rows, tt, final_trace) {
                        Some(false) => return Some(false),
                        None => undecided = true,
                        Some(true) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(true)
                }
            }
        }
    }

    /// Match-end cycles of this property read as a
    /// sequence starting at `t`, plus an undecided flag
    /// (a match may exist past the trace / through an
    /// undecided operand). An empty match contributes
    /// no end cycle; see `match_ends2` / `admits_empty`.
    pub fn match_ends(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
    ) -> (BTreeSet<usize>, bool) {
        let (ends, _empty, undecided) = self.match_ends2(rows, t);
        (ends, undecided)
    }

    /// Match ends plus the empty-match flag: (nonempty
    /// match end cycles, an empty match exists, the
    /// end set may grow past the trace / through an
    /// undecided operand). Boolean forms end at `t`;
    /// sequence `and` ends at the later component end,
    /// `or` at either; goto ends at the count-th
    /// occurrence, non-consecutive at/after it before
    /// the next; consecutive repetition restarts the
    /// cycle after each match end; concatenation
    /// starts its right operand after a left match
    /// end, with the IEEE empty-match rules.
    fn match_ends2(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
    ) -> (BTreeSet<usize>, bool, bool) {
        match self {
            Prop::Leaf { .. } | Prop::ArithCmp { .. } => match self.eval(rows, t) {
                Some(true) => (BTreeSet::from([t]), false, false),
                Some(false) => (BTreeSet::new(), false, false),
                None => (BTreeSet::new(), false, true),
            },
            Prop::Not(p) => {
                if p.window() != Some(0) || p.admits_empty() {
                    return (BTreeSet::new(), false, true);
                }
                match self.eval(rows, t) {
                    Some(true) => (BTreeSet::from([t]), false, false),
                    Some(false) => (BTreeSet::new(), false, false),
                    None => (BTreeSet::new(), false, true),
                }
            }
            Prop::And(v) => {
                if v.is_empty() {
                    // `true` sequence: length 1, ends at t.
                    return (BTreeSet::from([t]), false, false);
                }
                // Options per component: Some(end) for a
                // nonempty match, None for the empty
                // match. Composite end is the max Some;
                // all-None is the empty match.
                let mut combos: BTreeSet<Option<usize>> =
                    BTreeSet::from([None]);
                let mut undecided = false;
                for p in v {
                    let (ends, empty, und) = p.match_ends2(rows, t);
                    let mut options: Vec<Option<usize>> =
                        ends.into_iter().map(Some).collect();
                    if empty {
                        options.push(None);
                    }
                    if options.is_empty() {
                        return (BTreeSet::new(), false, und);
                    }
                    undecided |= und;
                    combos = combos
                        .iter()
                        .flat_map(|a| {
                            options.iter().map(move |b| match (a, b) {
                                (Some(x), Some(y)) => Some((*x).max(*y)),
                                (Some(x), None) => Some(*x),
                                (None, Some(y)) => Some(*y),
                                (None, None) => None,
                            })
                        })
                        .collect();
                }
                let empty = combos.contains(&None);
                let ends = combos.into_iter().flatten().collect();
                (ends, empty, undecided)
            }
            Prop::Or(v) => {
                let mut ends = BTreeSet::new();
                let mut empty = false;
                let mut undecided = false;
                for p in v {
                    let (e, emp, und) = p.match_ends2(rows, t);
                    ends.extend(e);
                    empty |= emp;
                    undecided |= und;
                }
                (ends, empty, undecided)
            }
            Prop::Next(p) => Prop::Delay(1, p.clone()).match_ends2(rows, t),
            Prop::Delay(n, p) => {
                let (mut ends, empty, und) =
                    p.match_ends2(rows, t + *n as usize);
                if empty && *n >= 1 {
                    // ##n empty == ##(n-1) true.
                    ends.insert(t + *n as usize - 1);
                }
                (ends, false, und)
            }
            Prop::DelayRange(m, n, p) => {
                let mut ends = BTreeSet::new();
                let mut undecided = false;
                for k in *m..=*n {
                    let (e, _emp, und) =
                        Prop::Delay(k, p.clone()).match_ends2(rows, t);
                    ends.extend(e);
                    undecided |= und;
                }
                (ends, false, undecided)
            }
            Prop::Eventually(n, p) => {
                Prop::DelayRange(0, *n, p.clone()).match_ends2(rows, t)
            }
            Prop::Until(a, b, n) => {
                let mut ends = BTreeSet::new();
                let mut undecided = false;
                for k in 0..=*n {
                    match b.eval(rows, t + k as usize) {
                        Some(true) => {
                            let mut ok = true;
                            for j in 0..k {
                                match a.eval(rows, t + j as usize) {
                                    Some(true) => {}
                                    Some(false) => ok = false,
                                    None => {
                                        ok = false;
                                        undecided = true;
                                    }
                                }
                            }
                            if ok {
                                ends.insert(t + k as usize);
                            }
                        }
                        None => undecided = true,
                        Some(false) => {}
                    }
                }
                (ends, false, undecided)
            }
            Prop::Past(p) => {
                if t == 0 {
                    (BTreeSet::new(), false, true)
                } else {
                    let (ends, _empty, und) = p.match_ends2(rows, t - 1);
                    if ends.is_empty() {
                        (ends, false, und)
                    } else {
                        (BTreeSet::from([t]), false, und)
                    }
                }
            }
            Prop::PastEnabled(..) => {
                // Boolean at t: ends {t} iff p held at the
                // n-th enabled tick strictly before t.
                match self.eval(rows, t) {
                    Some(true) => (BTreeSet::from([t]), false, false),
                    Some(false) => (BTreeSet::new(), false, false),
                    None => (BTreeSet::new(), false, true),
                }
            }
            Prop::Goto(p, count, bound)
            | Prop::NonConsecutive(p, count, bound) => {
                let goto = matches!(self, Prop::Goto(..));
                let mut ends = BTreeSet::new();
                let mut seen = 0u32;
                let mut unknown = false;
                // The end set is final once the count is
                // reached (goto: the single end is known;
                // non-consecutive: a further occurrence
                // closes the end run) with no unknown
                // operand before it, or when the bound
                // expires fully known. Cycles past
                // finality -- including past the trace
                // prefix a disable-abort scan is deciding
                // on -- must not re-open undecided: the
                // SMT/monitor decided pair resolves every
                // offset at that cycle, so an implication
                // over this antecedent decides there too
                // and a later disable does not abort it.
                let mut final_ends = false;
                for k in 0..=*bound {
                    let seen_before = seen;
                    match p.eval(rows, t + k as usize) {
                        Some(true) => {
                            seen += 1;
                            if goto && seen == *count && !unknown {
                                ends.insert(t + k as usize);
                            }
                        }
                        Some(false) => {}
                        None => unknown = true,
                    }
                    // IEEE [=n]: the match ends after
                    // the n-th occurrence, never on its
                    // cycle (Verilator-checked 2026-12-27).
                    if !goto && seen_before >= *count && seen == *count && !unknown {
                        ends.insert(t + k as usize);
                    }
                    if !unknown
                        && ((goto && seen == *count)
                            || (!goto && seen > *count))
                    {
                        final_ends = true;
                        break;
                    }
                }
                let undecided = unknown && !final_ends;
                (ends, false, undecided)
            }
            Prop::GotoUnbounded(p, count) => {
                let mut ends = BTreeSet::new();
                let mut seen = 0u32;
                let mut unknown = false;
                for tt in t..rows.len() {
                    match p.eval(rows, tt) {
                        Some(true) => {
                            seen += 1;
                            if seen == *count {
                                if !unknown {
                                    ends.insert(tt);
                                }
                                break;
                            }
                        }
                        Some(false) => {}
                        None => unknown = true,
                    }
                }
                (ends.clone(), false, ends.is_empty() || unknown)
            }
            Prop::GotoRange(p, lo, hi)
            | Prop::NonConsecutiveRange(p, lo, hi) => {
                let goto = matches!(self, Prop::GotoRange(..));
                let mut ends = BTreeSet::new();
                let mut seen = 0u32;
                let mut unknown = false;
                // Final once every lo..=hi end is known
                // (goto at the hi-th occurrence) or a
                // further occurrence closes the run, with
                // no unknown operand before it; otherwise
                // more ends may still come, even when
                // some end is already known.
                let mut final_ends = false;
                for tt in t..rows.len() {
                    let seen_before = seen;
                    match p.eval(rows, tt) {
                        Some(true) => {
                            seen += 1;
                            if goto && (*lo..=*hi).contains(&seen) && !unknown {
                                ends.insert(tt);
                            }
                        }
                        Some(false) => {}
                        None => unknown = true,
                    }
                    if !goto && seen_before >= *lo && seen <= *hi && !unknown {
                        ends.insert(tt);
                    }
                    if !unknown
                        && ((goto && seen == *hi) || seen > *hi)
                    {
                        final_ends = true;
                        break;
                    }
                }
                (ends, false, !final_ends)
            }
            Prop::NonConsecutiveUnbounded(p, lo, hi) => {
                // [=n] (hi = Some(n)): ends after the
                // n-th occurrence, before an (n+1)-th.
                // [=n:$] (hi = None): ends on any cycle
                // after the n-th occurrence. Pending is
                // undecided, never false.
                let mut ends = BTreeSet::new();
                let mut seen = 0u32;
                let mut unknown = false;
                let mut exceeded = false;
                for tt in t..rows.len() {
                    let seen_before = seen;
                    match p.eval(rows, tt) {
                        Some(true) => seen += 1,
                        Some(false) => {}
                        None => unknown = true,
                    }
                    if seen_before >= *lo
                        && hi.map(|h| seen <= h).unwrap_or(true)
                        && !unknown
                    {
                        ends.insert(tt);
                    }
                    if hi.map(|h| seen > h).unwrap_or(false) {
                        exceeded = true;
                        break;
                    }
                }
                let undecided = unknown || !exceeded;
                (ends, false, undecided)
            }
            Prop::Repeat(p, lo, hi) => {
                // Each repetition starts the cycle after
                // the previous match ends. Zero lo
                // contributes the empty match. The chain
                // decides false when a required
                // repetition fails decidedly, even for
                // hi = None ([+] with p false at t).
                let empty = *lo == 0;
                let mut ends = BTreeSet::new();
                let mut undecided = false;
                if *hi == Some(0) {
                    return (ends, empty, false);
                }
                let mut starts: BTreeSet<usize> = BTreeSet::from([t]);
                let mut rep = 0u32;
                loop {
                    if hi.map(|h| rep >= h).unwrap_or(false) {
                        break;
                    }
                    if starts.iter().next().map(|s| *s > rows.len())
                        .unwrap_or(true)
                    {
                        undecided = true;
                        break;
                    }
                    rep += 1;
                    let mut next_starts = BTreeSet::new();
                    for s0 in &starts {
                        let (e, _emp, und) = p.match_ends2(rows, *s0);
                        undecided |= und;
                        for end in e {
                            if rep >= *lo {
                                ends.insert(end);
                            }
                            next_starts.insert(end + 1);
                        }
                    }
                    if next_starts.is_empty() {
                        break;
                    }
                    starts = next_starts;
                    if rep as usize > rows.len() + 128 {
                        undecided = true;
                        break;
                    }
                }
                (ends, empty, undecided)
            }
            Prop::SeqAnd(a, b) => {
                // Both start together; composite ends at
                // the later end. Empty contributes none.
                let (ea, empty_a, ua) = a.match_ends2(rows, t);
                let (eb, empty_b, ub) = b.match_ends2(rows, t);
                let mut options_a: Vec<Option<usize>> =
                    ea.into_iter().map(Some).collect();
                if empty_a {
                    options_a.push(None);
                }
                let mut options_b: Vec<Option<usize>> =
                    eb.into_iter().map(Some).collect();
                if empty_b {
                    options_b.push(None);
                }
                if options_a.is_empty() || options_b.is_empty() {
                    let und = (options_a.is_empty() && ua)
                        || (options_b.is_empty() && ub);
                    return (BTreeSet::new(), false, und);
                }
                let mut ends = BTreeSet::new();
                let mut empty = false;
                for x in &options_a {
                    for y in &options_b {
                        match (x, y) {
                            (Some(u), Some(v)) => {
                                ends.insert((*u).max(*v));
                            }
                            (Some(u), None) => {
                                ends.insert(*u);
                            }
                            (None, Some(v)) => {
                                ends.insert(*v);
                            }
                            (None, None) => empty = true,
                        }
                    }
                }
                (ends, empty, ua || ub)
            }
            Prop::SeqOr(a, b) => {
                let (mut ends, empty_a, ua) = a.match_ends2(rows, t);
                let (eb, empty_b, ub) = b.match_ends2(rows, t);
                ends.extend(eb);
                (ends, empty_a || empty_b, ua || ub)
            }
            Prop::Concat(a, lo, hi, b) => {
                // Left length in ticks (0 = empty). Right
                // starts at t + len_left + delay - 1;
                // composite length is len_left + delay +
                // len_right - 1. Delay 0 with an empty
                // side does not match; zero composite
                // length (empty ##1 empty) does not match.
                let (ea, empty_a, ua) = a.match_ends2(rows, t);
                let mut left_lens: Vec<usize> =
                    ea.iter().map(|e| e - t + 1).collect();
                if empty_a {
                    left_lens.push(0);
                }
                if left_lens.is_empty() {
                    return (BTreeSet::new(), false, ua);
                }
                let mut ends = BTreeSet::new();
                let mut undecided = ua;
                let k_max = match hi {
                    Some(h) => *h,
                    None => {
                        undecided = true;
                        (rows.len().saturating_sub(t) + 2) as u32
                    }
                };
                for len_left in left_lens {
                    for k in *lo..=k_max.max(*lo) {
                        if len_left == 0 && k == 0 {
                            continue;
                        }
                        let start = t + len_left + k as usize - 1;
                        let (eb, empty_b, ub) =
                            b.match_ends2(rows, start);
                        undecided |= ub;
                        for e in eb {
                            let total = len_left + k as usize
                                + (e - start + 1) - 1;
                            if total >= 1 {
                                ends.insert(t + total - 1);
                            }
                        }
                        if empty_b && k >= 1 {
                            let total = len_left + k as usize - 1;
                            if total >= 1 {
                                ends.insert(t + total - 1);
                            }
                        }
                    }
                }
                (ends, false, undecided)
            }
            Prop::Intersect(a, b) => {
                let (ea, empty_a, ua) = a.match_ends2(rows, t);
                let (eb, empty_b, ub) = b.match_ends2(rows, t);
                let ends: BTreeSet<usize> =
                    ea.intersection(&eb).copied().collect();
                (ends, empty_a && empty_b, ua || ub)
            }
            Prop::Throughout(e, seq) => {
                let (seq_ends, empty, mut undecided) =
                    seq.match_ends2(rows, t);
                let mut ends = BTreeSet::new();
                for end in seq_ends {
                    let mut ok = true;
                    for tt in t..=end {
                        match e.eval(rows, tt) {
                            Some(true) => {}
                            Some(false) => ok = false,
                            None => {
                                ok = false;
                                undecided = true;
                            }
                        }
                    }
                    if ok {
                        ends.insert(end);
                    }
                }
                (ends, empty, undecided)
            }
            Prop::Within(inner, outer) => {
                let (outer_ends, empty_outer, mut undecided) =
                    outer.match_ends2(rows, t);
                let mut ends = BTreeSet::new();
                for end in outer_ends {
                    let mut contained = inner.admits_empty();
                    for start in t..=end {
                        let (inner_ends, _emp, und) =
                            inner.match_ends2(rows, start);
                        undecided |= und
                            && inner_ends.is_empty()
                            && end + 1 >= rows.len();
                        if inner_ends.iter().any(|e| *e <= end) {
                            contained = true;
                        }
                    }
                    if contained {
                        ends.insert(end);
                    }
                }
                (ends, empty_outer && inner.admits_empty(), undecided)
            }
            Prop::SysFn(..) | Prop::Triggered(_) => match self.eval(rows, t) {
                Some(true) => (BTreeSet::from([t]), false, false),
                Some(false) => (BTreeSet::new(), false, false),
                None => (BTreeSet::new(), false, true),
            },
            Prop::FirstMatch(p) => {
                let (ends, empty, und) = p.match_ends2(rows, t);
                if empty {
                    // The empty match is the earliest.
                    (BTreeSet::new(), true, false)
                } else {
                    match ends.iter().next() {
                        Some(first) => {
                            (BTreeSet::from([*first]), false, und)
                        }
                        None => (ends, false, und),
                    }
                }
            }
            _ => (BTreeSet::new(), false, true),
        }
    }

    /// Three-valued exact match-end decision: Some(true)
    /// iff a match starting at `start` definitely ends
    /// at `end`, Some(false) iff it definitely does not,
    /// None if an operand at a cycle <= end is
    /// undecided. Mirrors `compile_match_end`; used by
    /// `.triggered`, whose verdict at t must not be
    /// undecided merely because a match may end after t.
    fn match_end_decided(
        &self,
        rows: &[BTreeMap<String, u128>],
        start: usize,
        end: usize,
    ) -> Option<bool> {
        fn and3(v: &[Option<bool>]) -> Option<bool> {
            let mut und = false;
            for x in v {
                match x {
                    Some(false) => return Some(false),
                    None => und = true,
                    Some(true) => {}
                }
            }
            if und {
                None
            } else {
                Some(true)
            }
        }
        fn or3(v: &[Option<bool>]) -> Option<bool> {
            let mut und = false;
            for x in v {
                match x {
                    Some(true) => return Some(true),
                    None => und = true,
                    Some(false) => {}
                }
            }
            if und {
                None
            } else {
                Some(false)
            }
        }
        // IEEE non-consecutive end: lo-th occurrence
        // strictly before `end`, count through `end`
        // within hi (Verilator-checked 2026-12-27).
        fn noncons_decided(
            p: &Prop,
            rows: &[BTreeMap<String, u128>],
            start: usize,
            end: usize,
            lo: u32,
            hi: Option<u32>,
        ) -> Option<bool> {
            let (mut kb, mut ub, mut kt, mut ut) = (0u32, 0u32, 0u32, 0u32);
            for j in start..=end {
                match p.eval(rows, j) {
                    Some(true) => {
                        kt += 1;
                        if j < end {
                            kb += 1;
                        }
                    }
                    Some(false) => {}
                    None => {
                        ut += 1;
                        if j < end {
                            ub += 1;
                        }
                    }
                }
            }
            if kb >= lo && hi.map(|h| kt + ut <= h).unwrap_or(true) {
                Some(true)
            } else if kb + ub < lo || hi.map(|h| kt > h).unwrap_or(false) {
                Some(false)
            } else {
                None
            }
        }
        fn count_eq(
            p: &Prop,
            rows: &[BTreeMap<String, u128>],
            lo: usize,
            hi: usize,
            target: u32,
        ) -> Option<bool> {
            let mut known = 0u32;
            let mut unknown = 0u32;
            for j in lo..hi {
                match p.eval(rows, j) {
                    Some(true) => known += 1,
                    Some(false) => {}
                    None => unknown += 1,
                }
            }
            if unknown == 0 {
                Some(known == target)
            } else if target < known || target > known + unknown {
                Some(false)
            } else {
                None
            }
        }
        match self {
            Prop::Leaf { .. }
            | Prop::ArithCmp { .. }
            | Prop::SysFn(..)
            | Prop::Triggered(_) => {
                if end == start {
                    self.eval(rows, start)
                } else {
                    Some(false)
                }
            }
            Prop::Not(p) => {
                if end != start {
                    Some(false)
                } else if p.window() == Some(0) && !p.admits_empty() {
                    self.eval(rows, start)
                } else {
                    None
                }
            }
            Prop::And(v) => {
                if v.is_empty() {
                    return Some(end == start);
                }
                if end < start {
                    return Some(false);
                }
                // Offset assignments with max == end-start;
                // a component may also take its empty
                // match (None), contributing no end.
                fn combos(
                    v: &[Prop],
                    span: usize,
                    idx: usize,
                    cur: &mut Vec<Option<usize>>,
                    out: &mut Vec<Vec<Option<usize>>>,
                ) -> bool {
                    if out.len() > 4096 {
                        return false;
                    }
                    if idx == v.len() {
                        if cur.iter().flatten().max().copied() == Some(span) {
                            out.push(cur.clone());
                        }
                        return true;
                    }
                    let w = v[idx].window().unwrap_or(0) as usize;
                    let mut options: Vec<Option<usize>> =
                        (0..=w.min(span)).map(Some).collect();
                    if v[idx].admits_empty() {
                        options.push(None);
                    }
                    for o in options {
                        cur.push(o);
                        if !combos(v, span, idx + 1, cur, out) {
                            return false;
                        }
                        cur.pop();
                    }
                    true
                }
                let mut assignments = Vec::new();
                if !combos(v, end - start, 0, &mut Vec::new(), &mut assignments) {
                    return None;
                }
                let terms: Vec<Option<bool>> = assignments
                    .iter()
                    .map(|assignment| {
                        and3(
                            &v.iter()
                                .zip(assignment.iter())
                                .map(|(p, o)| match o {
                                    // Empty match: structural.
                                    None => Some(true),
                                    Some(o) => p.match_end_decided(
                                        rows,
                                        start,
                                        start + o,
                                    ),
                                })
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect();
                or3(&terms)
            }
            Prop::Or(v) => or3(
                &v.iter()
                    .map(|p| p.match_end_decided(rows, start, end))
                    .collect::<Vec<_>>(),
            ),
            Prop::Next(p) => {
                Prop::Delay(1, p.clone()).match_end_decided(rows, start, end)
            }
            Prop::Delay(n, p) => {
                if end < start {
                    Some(false)
                } else if p.admits_empty()
                    && *n >= 1
                    && end == start + *n as usize - 1
                {
                    // ##n empty == ##(n-1) true.
                    Some(true)
                } else if end < start + *n as usize {
                    Some(false)
                } else {
                    p.match_end_decided(rows, start + *n as usize, end)
                }
            }
            Prop::DelayRange(m, n, p) => or3(
                &(*m..=*n)
                    .map(|k| {
                        Prop::Delay(k, p.clone())
                            .match_end_decided(rows, start, end)
                    })
                    .collect::<Vec<_>>(),
            ),
            Prop::Eventually(n, p) => {
                Prop::DelayRange(0, *n, p.clone())
                    .match_end_decided(rows, start, end)
            }
            Prop::Until(a, b, n) => {
                if end < start || end > start + *n as usize {
                    Some(false)
                } else {
                    let mut terms = vec![b.eval(rows, end)];
                    for j in start..end {
                        terms.push(a.eval(rows, j));
                    }
                    and3(&terms)
                }
            }
            Prop::Past(p) => {
                if end != start {
                    Some(false)
                } else if start == 0 {
                    None
                } else if p.window() == Some(0) {
                    p.eval(rows, start - 1)
                } else {
                    None
                }
            }
            Prop::PastEnabled(..) => {
                if end != start {
                    Some(false)
                } else {
                    self.eval(rows, start)
                }
            }
            Prop::Goto(p, count, bound) => {
                if end < start || end > start + *bound as usize {
                    Some(false)
                } else {
                    and3(&[
                        p.eval(rows, end),
                        count_eq(p, rows, start, end, count - 1),
                    ])
                }
            }
            Prop::NonConsecutive(p, count, bound) => {
                if end < start || end > start + *bound as usize {
                    Some(false)
                } else {
                    let (mut kb, mut ub, mut kt, mut ut) = (0u32, 0u32, 0u32, 0u32);
                    for j in start..=end {
                        match p.eval(rows, j) {
                            Some(true) => {
                                kt += 1;
                                if j < end { kb += 1; }
                            }
                            Some(false) => {}
                            None => {
                                ut += 1;
                                if j < end { ub += 1; }
                            }
                        }
                    }
                    // IEEE [=..]: lo-th occurrence strictly
                    // before the end; count through the
                    // end within hi.
                    if kb >= *count && Some(*count).map(|h| kt + ut <= h).unwrap_or(true) {
                        Some(true)
                    } else if kb + ub < *count
                        || Some(*count).map(|h| kt > h).unwrap_or(false)
                    {
                        Some(false)
                    } else {
                        None
                    }
                }
            }
            Prop::GotoUnbounded(p, count) => {
                if end < start {
                    Some(false)
                } else {
                    and3(&[
                        p.eval(rows, end),
                        count_eq(p, rows, start, end, count - 1),
                    ])
                }
            }
            Prop::GotoRange(p, lo, hi) => {
                if end < start {
                    Some(false)
                } else {
                    // p at end and lo-1..=hi-1 before it.
                    let before: Vec<Option<bool>> = (*lo..=*hi)
                        .map(|k| count_eq(p, rows, start, end, k - 1))
                        .collect();
                    and3(&[p.eval(rows, end), or3(&before)])
                }
            }
            Prop::NonConsecutiveRange(p, lo, hi) => {
                if end < start {
                    Some(false)
                } else {
                    noncons_decided(p, rows, start, end, *lo, Some(*hi))
                }
            }
            Prop::Intersect(a, b) => and3(&[
                a.match_end_decided(rows, start, end),
                b.match_end_decided(rows, start, end),
            ]),
            Prop::Throughout(e, seq) => {
                let mut terms = vec![seq.match_end_decided(rows, start, end)];
                if end >= start {
                    for j in start..=end {
                        terms.push(e.eval(rows, j));
                    }
                }
                and3(&terms)
            }
            Prop::Within(inner, outer) => {
                let mut contained = Vec::new();
                if inner.admits_empty() {
                    contained.push(Some(true));
                }
                if end >= start {
                    for s0 in start..=end {
                        for e0 in s0..=end {
                            contained
                                .push(inner.match_end_decided(rows, s0, e0));
                        }
                    }
                }
                and3(&[
                    outer.match_end_decided(rows, start, end),
                    or3(&contained),
                ])
            }
            Prop::FirstMatch(p) => {
                if p.admits_empty() {
                    // Empty match is earliest: no nonempty end.
                    return Some(false);
                }
                let here = p.match_end_decided(rows, start, end);
                if here == Some(false) {
                    return Some(false);
                }
                let earlier: Vec<Option<bool>> = (start..end)
                    .map(|j| p.match_end_decided(rows, start, j))
                    .collect();
                match or3(&earlier) {
                    Some(true) => Some(false),
                    Some(false) => here,
                    None => None,
                }
            }
            Prop::NonConsecutiveUnbounded(p, lo, hi) => {
                if end < start {
                    Some(false)
                } else {
                    noncons_decided(p, rows, start, end, *lo, *hi)
                }
            }
            Prop::Repeat(p, lo, hi) => {
                if end < start || *hi == Some(0) {
                    return Some(false);
                }
                if p.window() == Some(0) && !p.admits_empty() {
                    // Boolean operand: one repetition/cycle.
                    let count = (end - start + 1) as u32;
                    if count < *lo || hi.map(|h| count > h).unwrap_or(false) {
                        return Some(false);
                    }
                    return and3(
                        &(start..=end)
                            .map(|j| p.eval(rows, j))
                            .collect::<Vec<_>>(),
                    );
                }
                // Multi-cycle operand: DP over repetition
                // count and intermediate ends, memoized.
                let span = end - start + 1;
                let k_max = hi
                    .unwrap_or(span as u32)
                    .min(span as u32)
                    .min(64);
                if *lo > k_max {
                    return Some(false);
                }
                if (k_max as usize) * span * span > 262_144 {
                    return None;
                }
                fn exact(
                    p: &Prop,
                    rows: &[BTreeMap<String, u128>],
                    k: u32,
                    s0: usize,
                    e0: usize,
                    memo: &mut BTreeMap<(u32, usize, usize), Option<bool>>,
                ) -> Option<bool> {
                    if k == 0 || e0 < s0 {
                        return Some(false);
                    }
                    if let Some(v) = memo.get(&(k, s0, e0)) {
                        return *v;
                    }
                    let v = if k == 1 {
                        p.match_end_decided(rows, s0, e0)
                    } else {
                        let terms: Vec<Option<bool>> = (s0..e0)
                            .map(|mid| {
                                and3(&[
                                    p.match_end_decided(rows, s0, mid),
                                    exact(p, rows, k - 1, mid + 1, e0, memo),
                                ])
                            })
                            .collect();
                        or3(&terms)
                    };
                    memo.insert((k, s0, e0), v);
                    v
                }
                let mut memo = BTreeMap::new();
                let terms: Vec<Option<bool>> = ((*lo).max(1)..=k_max)
                    .map(|k| exact(p, rows, k, start, end, &mut memo))
                    .collect();
                or3(&terms)
            }
            Prop::SeqAnd(a, b) => {
                if end < start {
                    return Some(false);
                }
                let mut options_a: Vec<Option<usize>> =
                    (start..=end).map(Some).collect();
                if a.admits_empty() {
                    options_a.push(None);
                }
                let mut options_b: Vec<Option<usize>> =
                    (start..=end).map(Some).collect();
                if b.admits_empty() {
                    options_b.push(None);
                }
                let mut terms = Vec::new();
                for oa in &options_a {
                    for ob in &options_b {
                        let composite = match (oa, ob) {
                            (Some(x), Some(y)) => Some((*x).max(*y)),
                            (Some(x), None) => Some(*x),
                            (None, Some(y)) => Some(*y),
                            (None, None) => None,
                        };
                        if composite == Some(end) {
                            terms.push(and3(&[
                                match oa {
                                    Some(x) => {
                                        a.match_end_decided(rows, start, *x)
                                    }
                                    None => Some(true),
                                },
                                match ob {
                                    Some(y) => {
                                        b.match_end_decided(rows, start, *y)
                                    }
                                    None => Some(true),
                                },
                            ]));
                        }
                    }
                }
                or3(&terms)
            }
            Prop::SeqOr(a, b) => or3(&[
                a.match_end_decided(rows, start, end),
                b.match_end_decided(rows, start, end),
            ]),
            Prop::Concat(a, lo, hi, b) => {
                if end < start {
                    return Some(false);
                }
                let mut left_options: Vec<Option<usize>> =
                    (start..=end).map(Some).collect();
                if a.admits_empty() {
                    left_options.push(None);
                }
                let k_max = hi
                    .unwrap_or((end - start + 2) as u32)
                    .min((end - start + 2) as u32);
                let mut terms = Vec::new();
                for left in &left_options {
                    let len_left = match left {
                        None => 0usize,
                        Some(e) => e - start + 1,
                    };
                    let left_term = match left {
                        None => Some(true),
                        Some(e) => a.match_end_decided(rows, start, *e),
                    };
                    for k in *lo..=k_max.max(*lo) {
                        if len_left == 0 && k == 0 {
                            continue;
                        }
                        if len_left + k as usize >= 1 {
                            let s0 = start + len_left + k as usize - 1;
                            if s0 <= end
                                && len_left + k as usize + (end - s0 + 1) - 1
                                    == end - start + 1
                            {
                                terms.push(and3(&[
                                    left_term,
                                    b.match_end_decided(rows, s0, end),
                                ]));
                            }
                        }
                        if b.admits_empty() && k >= 1 {
                            let total = len_left + k as usize - 1;
                            if total >= 1 && start + total - 1 == end {
                                terms.push(left_term);
                            }
                        }
                    }
                }
                or3(&terms)
            }
            _ => None,
        }
    }


    /// Bind leaf widths: spell IEEE 1800 expression
    /// sizing as `Typed` contexts (comparison sides sized
    /// to the wider operand, signed only when both sides
    /// are signed; case scrutinee/items likewise;
    /// self-determined positions inside expressions via
    /// `PropExpr::bind_widths`). Expressions over leaves
    /// with no bound width (Int-sorted) are unchanged and
    /// keep mathematical arithmetic. Idempotent; every
    /// bound route (SMT compile, monitor/native emission,
    /// `eval_with_widths`) applies it so all routes
    /// evaluate the same bits.
    pub fn bind_leaf_widths(&self, widths: &LeafWidths) -> Prop {
        fn typed(e: PropExpr, size: (bool, u32)) -> PropExpr {
            if matches!(&e, PropExpr::Typed(_, s, w) if *s == size.0 && *w == size.1) {
                e
            } else {
                PropExpr::Typed(Box::new(e), size.0, size.1)
            }
        }
        match self {
            Prop::Leaf { name, op, value } => match widths.get(name) {
                // In-range leaf comparison is already
                // width-exact on every route; an
                // out-of-range / negative constant takes
                // the unsized-constant width.
                Some((_, w))
                    if *value < 0
                        || (*w < 128 && *value as u128 >= (1u128 << w)) =>
                {
                    let ctx = (false, (*w).max(32));
                    Prop::ArithCmp {
                        lhs: typed(PropExpr::Leaf(name.clone()), ctx),
                        op,
                        rhs: typed(PropExpr::Const(*value), ctx),
                    }
                }
                _ => self.clone(),
            },
            Prop::ArithCmp { lhs, op, rhs } => {
                match (lhs.sv_size(widths), rhs.sv_size(widths)) {
                    (Some((sl, wl)), Some((sr, wr))) => {
                        let ctx = (sl && sr, wl.max(wr));
                        Prop::ArithCmp {
                            lhs: typed(lhs.bind_widths(widths), ctx),
                            op,
                            rhs: typed(rhs.bind_widths(widths), ctx),
                        }
                    }
                    _ => self.clone(),
                }
            }
            Prop::Case(e, items, default) => {
                let mut sizes = vec![e.sv_size(widths)];
                for (vs, _) in items {
                    for v in vs {
                        sizes.push(v.sv_size(widths));
                    }
                }
                let bound_default = default
                    .as_ref()
                    .map(|q| Box::new(q.bind_leaf_widths(widths)));
                if sizes.iter().all(|x| x.is_some()) {
                    let ctx = (
                        sizes.iter().all(|x| x.unwrap().0),
                        sizes.iter().map(|x| x.unwrap().1).max().unwrap_or(32),
                    );
                    Prop::Case(
                        typed(e.bind_widths(widths), ctx),
                        items
                            .iter()
                            .map(|(vs, p)| {
                                (
                                    vs.iter()
                                        .map(|v| typed(v.bind_widths(widths), ctx))
                                        .collect(),
                                    p.bind_leaf_widths(widths),
                                )
                            })
                            .collect(),
                        bound_default,
                    )
                } else {
                    Prop::Case(
                        e.clone(),
                        items
                            .iter()
                            .map(|(vs, p)| (vs.clone(), p.bind_leaf_widths(widths)))
                            .collect(),
                        bound_default,
                    )
                }
            }
            Prop::Not(p) => Prop::Not(Box::new(p.bind_leaf_widths(widths))),
            Prop::Next(p) => Prop::Next(Box::new(p.bind_leaf_widths(widths))),
            Prop::Always(p) => Prop::Always(Box::new(p.bind_leaf_widths(widths))),
            Prop::StrongEventually(p) => Prop::StrongEventually(Box::new(p.bind_leaf_widths(widths))),
            Prop::StrongAlways(p) => Prop::StrongAlways(Box::new(p.bind_leaf_widths(widths))),
            Prop::Past(p) => Prop::Past(Box::new(p.bind_leaf_widths(widths))),
            Prop::FirstMatch(p) => Prop::FirstMatch(Box::new(p.bind_leaf_widths(widths))),
            Prop::Triggered(p) => Prop::Triggered(Box::new(p.bind_leaf_widths(widths))),
            Prop::Delay(n, p) => Prop::Delay(*n, Box::new(p.bind_leaf_widths(widths))),
            Prop::Eventually(n, p) => Prop::Eventually(*n, Box::new(p.bind_leaf_widths(widths))),
            Prop::GotoUnbounded(p, n) => Prop::GotoUnbounded(Box::new(p.bind_leaf_widths(widths)), *n),
            Prop::DelayRange(lo, hi, p) => Prop::DelayRange(*lo, *hi, Box::new(p.bind_leaf_widths(widths))),
            Prop::Overlap(a, b) => Prop::Overlap(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::NonOverlap(a, b) => Prop::NonOverlap(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::DisableIf(a, b) => Prop::DisableIf(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::StrongUntil(a, b) => Prop::StrongUntil(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::WeakUntil(a, b) => Prop::WeakUntil(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::UntilWith(a, b) => Prop::UntilWith(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::StrongUntilWith(a, b) => Prop::StrongUntilWith(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::Implies(a, b) => Prop::Implies(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::Iff(a, b) => Prop::Iff(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::Intersect(a, b) => Prop::Intersect(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::Throughout(a, b) => Prop::Throughout(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::Within(a, b) => Prop::Within(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::SeqAnd(a, b) => Prop::SeqAnd(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::SeqOr(a, b) => Prop::SeqOr(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::Until(a, b, n) => Prop::Until(Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths)), *n),
            Prop::Abort(kind, a, b) => Prop::Abort(*kind, Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::SeqStrength(x, p) => Prop::SeqStrength(*x, Box::new(p.bind_leaf_widths(widths))),
            Prop::RangedAlways(m, n, x, p) => Prop::RangedAlways(*m, *n, *x, Box::new(p.bind_leaf_widths(widths))),
            Prop::RangedEventually(m, n, x, p) => Prop::RangedEventually(*m, *n, *x, Box::new(p.bind_leaf_widths(widths))),
            Prop::If(c, p, q) => Prop::If(Box::new(c.bind_leaf_widths(widths)), Box::new(p.bind_leaf_widths(widths)), q.as_ref().map(|q| Box::new(q.bind_leaf_widths(widths)))),
            Prop::NextTime(n, x, p) => Prop::NextTime(*n, *x, Box::new(p.bind_leaf_widths(widths))),
            Prop::PastEnabled(p, n, en) => Prop::PastEnabled(Box::new(p.bind_leaf_widths(widths)), *n, Box::new(en.bind_leaf_widths(widths))),
            Prop::SysFn(kind, e) => {
                let bound = e.bind_widths(widths);
                let bound = match e.sv_size(widths) {
                    Some((signed, w))
                        if !matches!(&bound, PropExpr::Typed(_, s, x) if *s == signed && *x == w) =>
                    {
                        PropExpr::Typed(Box::new(bound), signed, w)
                    }
                    _ => bound,
                };
                Prop::SysFn(*kind, Box::new(bound))
            }
            Prop::Goto(p, a, b) => Prop::Goto(Box::new(p.bind_leaf_widths(widths)), *a, *b),
            Prop::GotoRange(p, a, b) => Prop::GotoRange(Box::new(p.bind_leaf_widths(widths)), *a, *b),
            Prop::NonConsecutive(p, a, b) => Prop::NonConsecutive(Box::new(p.bind_leaf_widths(widths)), *a, *b),
            Prop::NonConsecutiveRange(p, a, b) => Prop::NonConsecutiveRange(Box::new(p.bind_leaf_widths(widths)), *a, *b),
            Prop::Repeat(p, lo, hi) => Prop::Repeat(Box::new(p.bind_leaf_widths(widths)), *lo, *hi),
            Prop::NonConsecutiveUnbounded(p, lo, hi) => Prop::NonConsecutiveUnbounded(Box::new(p.bind_leaf_widths(widths)), *lo, *hi),
            Prop::Concat(a, lo, hi, b) => Prop::Concat(Box::new(a.bind_leaf_widths(widths)), *lo, *hi, Box::new(b.bind_leaf_widths(widths))),
            Prop::And(v) => Prop::And(v.iter().map(|p| p.bind_leaf_widths(widths)).collect()),
            Prop::Or(v) => Prop::Or(v.iter().map(|p| p.bind_leaf_widths(widths)).collect()),
            Prop::FollowedBy(x, a, b) => Prop::FollowedBy(*x, Box::new(a.bind_leaf_widths(widths)), Box::new(b.bind_leaf_widths(widths))),
            Prop::Clocked(ev, p) => Prop::Clocked(ev.clone(), Box::new(p.bind_leaf_widths(widths))),
            Prop::Matched(p) => Prop::Matched(Box::new(p.bind_leaf_widths(widths))),
            Prop::InChecker(name, p) => Prop::InChecker(name.clone(), Box::new(p.bind_leaf_widths(widths))),
        }
    }

    /// Evaluate over a whole trace: first violating attempt
    /// cycle, if any. Attempts whose window runs past the trace
    /// end are undecided, not passes (reported separately by
    /// `undecided_attempts`).
    pub fn check_trace(&self, rows: &[BTreeMap<String, u128>]) -> Option<usize> {
        for t in 0..rows.len() {
            if self.eval(rows, t) == Some(false) {
                return Some(t);
            }
        }
        None
    }
    /// `check_trace` at a leaf-width binding.
    pub fn check_trace_with_widths(
        &self,
        rows: &[BTreeMap<String, u128>],
        widths: &LeafWidths,
    ) -> Option<usize> {
        self.bind_leaf_widths(widths).check_trace(rows)
    }
    /// Evaluator route with the named refusal:
    /// multi-clock / `.matched` / checker-packaged
    /// properties refuse by name instead of returning
    /// undecided (`eval` alone stays three-valued).
    pub fn eval_checked(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
    ) -> Result<Option<bool>, String> {
        if let Some(e) = self.native_only_error() {
            return Err(format!("evaluator: {e}"));
        }
        Ok(self.eval(rows, t))
    }

    /// `check_trace` with the named native-only refusal.
    pub fn check_trace_checked(
        &self,
        rows: &[BTreeMap<String, u128>],
    ) -> Result<Option<usize>, String> {
        if let Some(e) = self.native_only_error() {
            return Err(format!("evaluator: {e}"));
        }
        Ok(self.check_trace(rows))
    }

    pub fn undecided_attempts(&self, rows: &[BTreeMap<String, u128>]) -> usize {
        (0..rows.len())
            .filter(|&t| self.eval(rows, t).is_none())
            .count()
    }

    /// Deciding cycle of attempt `t` over a trace: the
    /// first cycle whose trace prefix decides the
    /// attempt, with the verdict. End-of-time verdicts
    /// (weak/strong `nexttime` past the trace end,
    /// trace-bounded `always` true) decide at the last
    /// cycle. None = undecided (still in flight, or
    /// aborted by `disable iff` -- an aborted attempt
    /// executes no action block).
    pub fn decision_cycle(
        &self,
        rows: &[BTreeMap<String, u128>],
        t: usize,
    ) -> Option<(usize, bool)> {
        if t >= rows.len() {
            return None;
        }
        // A disable-aborted attempt is undecided in eval
        // but its body may decide on a prefix; the abort
        // check must run before reporting a decision.
        if self.contains_disable() && self.eval(rows, t).is_none() {
            // Distinguish abort from still-in-flight only
            // by the full-trace verdict: both execute no
            // action, so no decision is reported either
            // way unless the full trace decides.
            return None;
        }
        for d in t..rows.len() {
            if let Some(v) = self.eval_inner(&rows[..=d], t, false) {
                return Some((d, v));
            }
        }
        self.eval(rows, t).map(|v| (rows.len() - 1, v))
    }

    /// Leaf widths of a transition-system census (Bool =
    /// 1 bit unsigned, BV = its width unsigned, Int
    /// absent: mathematical arithmetic).
    pub fn ts_leaf_widths(ts: &TransitionSystem) -> LeafWidths {
        ts.leaves
            .iter()
                        .filter_map(|(name, e)| match e.sort() {
                crate::smt::Sort::Bool => Some((name.clone(), (false, 1))),
                crate::smt::Sort::Bv(w) => Some((name.clone(), (false, w))),
                crate::smt::Sort::Int | crate::smt::Sort::Data(_) => None,
            })
            .collect()
    }

    /// Census validation against a transition system's leaves.
    pub fn validate(&self, ts: &TransitionSystem) -> Result<(), String> {
        let mut leaves = BTreeSet::new();
        self.leaves(&mut leaves);
        for leaf in leaves {
            if !ts.leaves.contains_key(&leaf) {
                return Err(format!(
                    "property leaf `{leaf}` is not in the census of {} (leaves: {})",
                    ts.name,
                    ts.leaves.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        Ok(())
    }

    /// Monitor compilation: boolean SMT expression meaning
    /// "property holds for the attempt starting at cycle t",
    /// over the unrolled transition system. `always` compiles
    /// to the conjunction over attempts t..depth-window.
    /// With `disable iff`, this is the not-false form: an
    /// aborted attempt satisfies it (assert/assume do not
    /// fail on abort), so `compile_at(..).not()` is the bad
    /// condition. Cover hits use `compile_hit_at`, where an
    /// aborted attempt is not a hit.
    pub fn compile_at(
        &self,
        ts: &TransitionSystem,
        t: usize,
        depth: usize,
    ) -> Result<Expr, String> {
        if let Some(e) = self.native_only_error() {
            return Err(format!("SMT compilation: {e}"));
        }
        self.validate(ts)?;
        let bound = self.bind_leaf_widths(&Self::ts_leaf_widths(ts));
        // A top-level arithmetic/system-function form
        // containing $past(expr, n, enable) compiles
        // through the decided pair: compile_inner alone
        // would substitute a default value on attempts
        // with insufficient enabled history, where the
        // evaluator is undecided. Other forms route
        // inside compile_inner.
        if bound.contains_past_enabled()
            && matches!(bound, Prop::ArithCmp { .. } | Prop::SysFn(..))
        {
            if let Some(e) = bound.breadth_error() {
                return Err(e);
            }
            let (_, false_e) =
                bound.compile_decided(ts, t, t, depth)?;
            return Ok(false_e.not());
        }
        bound.compile_inner(ts, t, depth)
    }

    /// SMT expression meaning "the attempt starting at cycle
    /// t is decided true" -- the cover-hit condition. For
    /// properties without `disable iff` this is logically
    /// `compile_at`; with disable, an aborted attempt is
    /// neither hit nor bad, so the hit form additionally
    /// requires no abort through the deciding cycle.
    /// Liveness/`always` cover has no finite hit cycle and
    /// refuses by name here (monitor/native unwraps
    /// top-level `always` per attempt instead).
    pub fn compile_hit_at(
        &self,
        ts: &TransitionSystem,
        t: usize,
        depth: usize,
    ) -> Result<Expr, String> {
        if let Some(e) = self.native_only_error() {
            return Err(format!("SMT compilation: {e}"));
        }
        self.validate(ts)?;
        if let Some(e) = self.breadth_error() {
            return Err(e);
        }
        let bound = self.bind_leaf_widths(&Self::ts_leaf_widths(ts));
        match &bound {
            Prop::Always(inner) => return inner.compile_hit_at(ts, t, depth),
            Prop::DisableIf(c, p) => {
                if let Prop::Always(inner) = p.as_ref() {
                    return Prop::DisableIf(c.clone(), inner.clone())
                        .compile_hit_at(ts, t, depth);
                }
            }
            Prop::Abort(kind, c, p) => {
                if let Prop::Always(inner) = p.as_ref() {
                    return Prop::Abort(*kind, c.clone(), inner.clone())
                        .compile_hit_at(ts, t, depth);
                }
            }
            _ => {}
        }
        let w = bound.window().ok_or_else(|| {
            "liveness property (s_eventually/s_always/s_until/weak_until/unbounded goto [->n] / unbounded non-consecutive [=n]/[=n:$] / unbounded repetition [*m:$]/[*]/[+] / unbounded delay ##[*]/##[+]/##[m:$]) has no finite cover-hit window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                .to_string()
        })?;
        Ok(bound.compile_decided(ts, t, t + w as usize, depth)?.0)
    }

    /// Selection expressions for `$past(_, n, enable)`
    /// evaluated at cycle `t`: entry `k` (for `k < t`)
    /// holds exactly when `k` is the n-th enabled tick
    /// strictly before `t` under the evaluator's scan
    /// -- enable decided-true at `k`, exactly `n - 1`
    /// decided-true enable ticks in `(k, t)`, and the
    /// enable decided at every tick in `(k, t)` (an
    /// undecided enable encountered before the n-th
    /// enabled tick makes the attempt undecided).
    /// At most one entry holds; none holding is the
    /// undecided case. The search width is the attempt
    /// cycle itself, capped by name at 128 like the
    /// other SMT expansions.
    fn past_enabled_selection(
        en: &Prop,
        n: u32,
        ts: &TransitionSystem,
        t: usize,
        depth: usize,
    ) -> Result<Vec<Expr>, String> {
        if t > 128 {
            return Err(format!(
                "$past(expr, {n}, enable) history search width {t} exceeds the named cap 128 (refused by name; evaluator/native SVA have no cap)"
            ));
        }
        let mut pairs = Vec::with_capacity(t);
        for k in 0..t {
            pairs.push(en.compile_decided(ts, k, k, depth)?);
        }
        let mut out = Vec::with_capacity(t);
        for k in 0..t {
            let mut conj = vec![pairs[k].0.clone()];
            let mut count = Expr::int(0);
            for j in k + 1..t {
                count = Expr::add(
                    count,
                    Expr::ite(
                        pairs[j].0.clone(),
                        Expr::int(1),
                        Expr::int(0),
                    ),
                );
                conj.push(Expr::or(vec![
                    pairs[j].0.clone(),
                    pairs[j].1.clone(),
                ]));
            }
            conj.push(Expr::eq(
                count,
                Expr::int(n as i128 - 1),
            ));
            out.push(Expr::and(conj));
        }
        Ok(out)
    }

    /// Definedness of an arithmetic expression at cycle
    /// `t` with respect to `$past(expr, n, enable)`
    /// subexpressions: every enabled-past occurrence
    /// selects a tick in the unroll and its operand is
    /// defined there. Other history forms keep their
    /// existing compile-time refusals (the raw
    /// compilation runs first and refuses by name).
    fn expr_defined(
        e: &PropExpr,
        ts: &TransitionSystem,
        t: usize,
        depth: usize,
    ) -> Result<Expr, String> {
        Ok(match e {
            PropExpr::PastEnabled(x, n, en) => {
                let sel =
                    Self::past_enabled_selection(en, *n, ts, t, depth)?;
                let mut terms = Vec::new();
                for (k, sel_k) in sel.into_iter().enumerate() {
                    terms.push(Expr::and(vec![
                        sel_k,
                        Self::expr_defined(x, ts, k, depth)?,
                    ]));
                }
                Expr::or(terms)
            }
            PropExpr::Past(x, n) => match t.checked_sub(*n as usize) {
                Some(back) => Self::expr_defined(x, ts, back, depth)?,
                None => Expr::Bool(false),
            },
            PropExpr::Ternary(c, a, b) => {
                let (ct, cf) = c.compile_decided(ts, t, t, depth)?;
                Expr::or(vec![
                    Expr::and(vec![
                        ct,
                        Self::expr_defined(a, ts, t, depth)?,
                    ]),
                    Expr::and(vec![
                        cf,
                        Self::expr_defined(b, ts, t, depth)?,
                    ]),
                ])
            }
            PropExpr::Neg(x)
            | PropExpr::Typed(x, ..)
            | PropExpr::BitNot(x)
            | PropExpr::Reduce(_, x)
            | PropExpr::CountOnes(x) => {
                Self::expr_defined(x, ts, t, depth)?
            }
            PropExpr::Select(base, lo, _) => Expr::and(vec![
                Self::expr_defined(base, ts, t, depth)?,
                Self::expr_defined(lo, ts, t, depth)?,
            ]),
            PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
                Expr::and(
                    v.iter()
                        .map(|x| Self::expr_defined(x, ts, t, depth))
                        .collect::<Result<_, _>>()?,
                )
            }
            PropExpr::Bin(_, a, b) => Expr::and(vec![
                Self::expr_defined(a, ts, t, depth)?,
                Self::expr_defined(b, ts, t, depth)?,
            ]),
            PropExpr::Leaf(_)
            | PropExpr::Const(_)
            | PropExpr::SizedConst(..) => Expr::Bool(true),
        })
    }

    /// Three-valued decided pair at attempt cycle `t` as of
    /// `horizon`: (decided-true-by-horizon,
    /// decided-false-by-horizon) SMT expressions. Both
    /// false means undecided as of the horizon -- still in
    /// flight, or aborted by `disable iff`. Bounded forms
    /// only; liveness refuses by name.
    fn compile_decided(
        &self,
        ts: &TransitionSystem,
        t: usize,
        horizon: usize,
        depth: usize,
    ) -> Result<(Expr, Expr), String> {
        if t > horizon {
            return Ok((Expr::Bool(false), Expr::Bool(false)));
        }
        if let Some(e) = self.breadth_error() {
            return Err(e);
        }
        let pair_and = |v: Vec<(Expr, Expr)>| -> (Expr, Expr) {
            (
                Expr::and(v.iter().map(|(a, _)| a.clone()).collect()),
                Expr::or(v.iter().map(|(_, b)| b.clone()).collect()),
            )
        };
        let pair_or = |v: Vec<(Expr, Expr)>| -> (Expr, Expr) {
            (
                Expr::or(v.iter().map(|(a, _)| a.clone()).collect()),
                Expr::and(v.iter().map(|(_, b)| b.clone()).collect()),
            )
        };
        Ok(match self {
            Prop::Leaf { .. } => {
                let e = self.compile_inner(ts, t, depth)?;
                (e.clone(), e.not())
            }
            Prop::ArithCmp { lhs, rhs, .. } => {
                let e = match self.compile_inner(ts, t, depth) {
                    Ok(e) => e,
                    // $past deeper than the attempt cycle
                    // is undecided in decided-pair
                    // contexts (evaluator); the plain
                    // compile_at route still refuses by
                    // name in compile_inner.
                    Err(e) if e.contains("has no history") => {
                        return Ok((
                            Expr::Bool(false),
                            Expr::Bool(false),
                        ))
                    }
                    Err(e) => return Err(e),
                };
                if self.contains_past_enabled() {
                    // Undefined on attempts whose enabled
                    // history is insufficient: neither
                    // decided true nor decided false.
                    let defined = Expr::and(vec![
                        Self::expr_defined(lhs, ts, t, depth)?,
                        Self::expr_defined(rhs, ts, t, depth)?,
                    ]);
                    (
                        Expr::and(vec![defined.clone(), e.clone()]),
                        Expr::and(vec![defined, e.not()]),
                    )
                } else {
                    (e.clone(), e.not())
                }
            }
            Prop::SysFn(kind, operand) => {
                if kind.needs_history() && t == 0 {
                    // Undecided at cycle 0 in decided-pair
                    // contexts (evaluator); plain
                    // compile_at still refuses by name.
                    return Ok((Expr::Bool(false), Expr::Bool(false)));
                }
                let e = match self.compile_inner(ts, t, depth) {
                    Ok(e) => e,
                    Err(e) if e.contains("has no history") => {
                        return Ok((
                            Expr::Bool(false),
                            Expr::Bool(false),
                        ))
                    }
                    Err(e) => return Err(e),
                };
                if self.contains_past_enabled() {
                    let mut defined =
                        Self::expr_defined(operand, ts, t, depth)?;
                    if kind.needs_history() && t > 0 {
                        defined = Expr::and(vec![
                            defined,
                            Self::expr_defined(
                                operand,
                                ts,
                                t - 1,
                                depth,
                            )?,
                        ]);
                    }
                    (
                        Expr::and(vec![defined.clone(), e.clone()]),
                        Expr::and(vec![defined, e.not()]),
                    )
                } else {
                    (e.clone(), e.not())
                }
            }
            Prop::Triggered(seq) => {
                if let Some(e) = self.breadth_error() {
                    return Err(e);
                }
                let w = seq.window().unwrap() as usize;
                if w > 128 {
                    return Err(format!(
                        ".triggered sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                if t < w {
                    return Err(format!(
                        ".triggered at attempt cycle {t} before sequence window {w} has pre-trace match starts (named refusal; attempts start at cycle {w})"
                    ));
                }
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for k in 0..=w {
                    let (a, b) = seq.compile_match_end_decided(
                        ts,
                        t - k,
                        t,
                        horizon,
                        depth,
                    )?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (Expr::or(true_terms), Expr::and(false_terms))
            }
            Prop::Clocked(ev, p) if ev.is_single_tick() => {
                p.compile_decided(ts, t, horizon, depth)?
            }
            Prop::Clocked(_, _) | Prop::Matched(_) | Prop::InChecker(_, _) => {
                return Err(format!(
                    "SMT compilation: {}",
                    self.native_only_error().unwrap()
                ));
            }
            Prop::Not(p) => {
                let (a, b) = p.compile_decided(ts, t, horizon, depth)?;
                (b, a)
            }
            Prop::And(v) => pair_and(
                v.iter()
                    .map(|p| p.compile_decided(ts, t, horizon, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Or(v) => pair_or(
                v.iter()
                    .map(|p| p.compile_decided(ts, t, horizon, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Next(p) => p.compile_decided(ts, t + 1, horizon, depth)?,
            Prop::Delay(n, p) => {
                p.compile_decided(ts, t + *n as usize, horizon, depth)?
            }
            Prop::DelayRange(m, n, p) => pair_or(
                (*m..=*n)
                    .map(|k| p.compile_decided(ts, t + k as usize, horizon, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Eventually(n, p) => Prop::DelayRange(0, *n, p.clone())
                .compile_decided(ts, t, horizon, depth)?,
            Prop::Until(a, b, n) => {
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for k in 0..=*n {
                    let (bt, bf) =
                        b.compile_decided(ts, t + k as usize, horizon, depth)?;
                    let mut conj = vec![bt];
                    let mut block = vec![bf];
                    for j in 0..k {
                        let (at, af) =
                            a.compile_decided(ts, t + j as usize, horizon, depth)?;
                        conj.push(at);
                        block.push(af);
                    }
                    true_terms.push(Expr::and(conj));
                    false_terms.push(Expr::or(block));
                }
                (Expr::or(true_terms), Expr::and(false_terms))
            }
            Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
                let shift = if matches!(self, Prop::NonOverlap(..)) {
                    1
                } else {
                    0
                };
                if a.is_sequence_form() {
                    // Consequent starts at each antecedent
                    // match end (IEEE 1800), not at t.
                    let w = a.window().ok_or_else(|| {
                        "sequence implication antecedent is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite SMT window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                            .to_string()
                    })?;
                    if w > 128 {
                        return Err(format!(
                            "sequence implication antecedent window {w} exceeds the named expansion cap 128 (refused by name)"
                        ));
                    }
                    let mut terms = Vec::new();
                    for o in 0..=w {
                        let (et, ef) = a.compile_match_end_decided(
                            ts,
                            t,
                            t + o as usize,
                            horizon,
                            depth,
                        )?;
                        let (bt, bf) = b.compile_decided(
                            ts,
                            t + o as usize + shift,
                            horizon,
                            depth,
                        )?;
                        terms.push((
                            Expr::or(vec![ef, bt]), // Kleene: true consequent decides offset
                            Expr::and(vec![et, bf]),
                        ));
                    }
                    pair_and(terms)
                } else {
                    let (at, af) = a.compile_decided(ts, t, horizon, depth)?;
                    let (bt, bf) =
                        b.compile_decided(ts, t + shift, horizon, depth)?;
                    (
                        Expr::or(vec![af, bt]), // Kleene implication
                        Expr::and(vec![at, bf]),
                    )
                }
            }
            Prop::FollowedBy(overlap, a, b) => {
                // Existential dual of the implication pair
                // above: decided true iff some match end
                // has p decided true there; decided false
                // iff every offset is decided no-match or
                // p decided false there.
                let op = if *overlap { "#-#" } else { "#=#" };
                let shift = if *overlap { 0 } else { 1 };
                let w = a.window().ok_or_else(|| {
                    format!(
                        "followed-by {op} sequence is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite SMT window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                    )
                })?;
                if w > 128 {
                    return Err(format!(
                        "followed-by {op} sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let mut terms = Vec::new();
                for o in 0..=w {
                    let (et, ef) = a.compile_match_end_decided(
                        ts,
                        t,
                        t + o as usize,
                        horizon,
                        depth,
                    )?;
                    let (bt, bf) = b.compile_decided(
                        ts,
                        t + o as usize + shift,
                        horizon,
                        depth,
                    )?;
                    terms.push((
                        Expr::and(vec![et, bt]),
                        Expr::or(vec![ef, bf]),
                    ));
                }
                pair_or(terms)
            }
            Prop::Implies(a, b) => {
                let (at, af) = a.compile_decided(ts, t, horizon, depth)?;
                let (bt, bf) = b.compile_decided(ts, t, horizon, depth)?;
                (
                    Expr::or(vec![af, bt]), // Kleene implication
                    Expr::and(vec![at, bf]),
                )
            }
            Prop::Iff(a, b) => {
                let (at, af) = a.compile_decided(ts, t, horizon, depth)?;
                let (bt, bf) = b.compile_decided(ts, t, horizon, depth)?;
                (
                    Expr::or(vec![
                        Expr::and(vec![at.clone(), bt.clone()]),
                        Expr::and(vec![af.clone(), bf.clone()]),
                    ]),
                    Expr::or(vec![
                        Expr::and(vec![at, bf]),
                        Expr::and(vec![af, bt]),
                    ]),
                )
            }
            Prop::If(c, p, q) => {
                let (ct, cf) = c.compile_decided(ts, t, horizon, depth)?;
                let (pt, pf) = p.compile_decided(ts, t, horizon, depth)?;
                let (qt, qf) = match q {
                    Some(q) => q.compile_decided(ts, t, horizon, depth)?,
                    None => (Expr::Bool(true), Expr::Bool(false)),
                };
                (
                    Expr::or(vec![
                        Expr::and(vec![ct.clone(), pt.clone()]),
                        Expr::and(vec![cf.clone(), qt.clone()]),
                        Expr::and(vec![pt, qt]),
                    ]),
                    Expr::or(vec![
                        Expr::and(vec![ct, pf.clone()]),
                        Expr::and(vec![cf, qf.clone()]),
                        Expr::and(vec![pf, qf]),
                    ]),
                )
            }
            Prop::Case(e, items, default) => {
                // First-match decided pair: item i decides
                // when it matches, every earlier item is
                // decided non-matching, and its branch
                // decides; the default/no-match arm when
                // every item is decided non-matching.
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                let mut earlier_false: Vec<Expr> = Vec::new();
                for (values, p) in items {
                    let mut match_true = Vec::new();
                    let mut match_false = Vec::new();
                    for v in values {
                        let eq = Prop::ArithCmp {
                            lhs: e.clone(),
                            op: "==",
                            rhs: v.clone(),
                        };
                        let (a, b) =
                            eq.compile_decided(ts, t, horizon, depth)?;
                        match_true.push(a);
                        match_false.push(b);
                    }
                    let (pt, pf) =
                        p.compile_decided(ts, t, horizon, depth)?;
                    let mut conj_t = vec![Expr::or(match_true)];
                    conj_t.extend(earlier_false.iter().cloned());
                    conj_t.push(pt);
                    true_terms.push(Expr::and(conj_t));
                    let mut conj_f = vec![Expr::or(
                        values
                            .iter()
                            .map(|v| {
                                Prop::ArithCmp {
                                    lhs: e.clone(),
                                    op: "==",
                                    rhs: v.clone(),
                                }
                                .compile_decided(ts, t, horizon, depth)
                                .map(|(a, _)| a)
                            })
                            .collect::<Result<_, _>>()?,
                    )];
                    conj_f.extend(earlier_false.iter().cloned());
                    conj_f.push(pf);
                    false_terms.push(Expr::and(conj_f));
                    earlier_false.push(Expr::and(match_false));
                }
                let (dt, df) = match default {
                    Some(q) => q.compile_decided(ts, t, horizon, depth)?,
                    None => (Expr::Bool(true), Expr::Bool(false)),
                };
                let mut conj_t = earlier_false.clone();
                conj_t.push(dt);
                true_terms.push(Expr::and(conj_t));
                let mut conj_f = earlier_false;
                conj_f.push(df);
                false_terms.push(Expr::and(conj_f));
                (Expr::or(true_terms), Expr::or(false_terms))
            }
            Prop::NextTime(n, _, p) => {
                // Within the unroll the tick exists, so
                // weak and strong agree; past the horizon
                // the pair is undecided (the recursive
                // call returns both-false), never the
                // end-of-time verdict.
                p.compile_decided(ts, t + *n as usize, horizon, depth)?
            }
            Prop::DisableIf(c, p) => {
                let scan_end = match p.window() {
                    Some(w) => {
                        if w > 128 {
                            return Err(format!(
                                "disable iff body window {w} exceeds the named expansion cap 128 (refused by name; evaluator/native SVA have no cap)"
                            ));
                        }
                        horizon.min(t + w as usize)
                    }
                    None => {
                        if !matches!(p.as_ref(), Prop::Always(_)) {
                            return Err(
                                "liveness property (s_eventually/s_always/s_until/weak_until/unbounded goto [->n] / unbounded non-consecutive [=n]/[=n:$] / unbounded repetition [*m:$]/[*]/[+] / unbounded delay ##[*]/##[+]/##[m:$]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                                    .to_string(),
                            );
                        }
                        if horizon - t > 128 {
                            return Err(format!(
                                "disable iff over always scan width {} exceeds the named expansion cap 128 (refused by name)",
                                horizon - t
                            ));
                        }
                        horizon
                    }
                };
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for d in t..=scan_end {
                    let (pt, pf) = p.compile_decided(ts, t, d, depth)?;
                    let (pt_prev, pf_prev) = if d == t {
                        (Expr::Bool(false), Expr::Bool(false))
                    } else {
                        p.compile_decided(ts, t, d - 1, depth)?
                    };
                    let mut no_abort = Vec::new();
                    for k in t..=d {
                        no_abort.push(c.compile_decided(ts, k, k, depth)?.1);
                    }
                    let first = Expr::and(vec![
                        pt_prev.not(),
                        pf_prev.not(),
                        Expr::and(no_abort),
                    ]);
                    true_terms.push(Expr::and(vec![pt, first.clone()]));
                    false_terms.push(Expr::and(vec![pf, first]));
                }
                (Expr::or(true_terms), Expr::or(false_terms))
            }
            Prop::Abort(kind, c, p) => {
                // Abort with a verdict, decision-time
                // exact: the abort verdict decides at the
                // first cycle k where c holds and p had
                // not decided before k; p's own verdict
                // decides at its first decision cycle d
                // only if c is false on every cycle t..=d.
                let w = p.window().ok_or_else(|| {
                    "liveness property inside abort operator has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                        .to_string()
                })?;
                if w > 128 {
                    return Err(format!(
                        "{} body window {w} exceeds the named expansion cap 128 (refused by name; evaluator/native SVA have no cap)",
                        kind.name()
                    ));
                }
                let scan_end = horizon.min(t + w as usize);
                let mut abort_terms = Vec::new();
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for d in t..=scan_end {
                    let (pt, pf) = p.compile_decided(ts, t, d, depth)?;
                    let (pt_prev, pf_prev) = if d == t {
                        (Expr::Bool(false), Expr::Bool(false))
                    } else {
                        p.compile_decided(ts, t, d - 1, depth)?
                    };
                    let mut no_abort = Vec::new();
                    for k in t..=d {
                        no_abort.push(c.compile_decided(ts, k, k, depth)?.1);
                    }
                    let first = Expr::and(vec![
                        pt_prev.clone().not(),
                        pf_prev.clone().not(),
                        Expr::and(no_abort),
                    ]);
                    true_terms.push(Expr::and(vec![pt, first.clone()]));
                    false_terms.push(Expr::and(vec![pf, first]));
                    // Abort at cycle d: c holds there and
                    // p had not decided before d.
                    let ct = c.compile_decided(ts, d, d, depth)?.0;
                    abort_terms.push(Expr::and(vec![
                        ct,
                        pt_prev.not(),
                        pf_prev.not(),
                    ]));
                }
                let abort_e = Expr::or(abort_terms);
                if kind.verdict() {
                    true_terms.push(abort_e);
                } else {
                    false_terms.push(abort_e);
                }
                (Expr::or(true_terms), Expr::or(false_terms))
            }
            Prop::SeqStrength(_, seq) => {
                // Inside the unroll the sequence either
                // matches or not; weak/strong differ only
                // at trace end. A liveness sequence
                // refuses by name in the recursion.
                seq.compile_decided(ts, t, horizon, depth)?
            }
            Prop::RangedAlways(m, n, _, p) => match n {
                Some(n) => pair_and(
                    (*m..=*n)
                        .map(|k| {
                            p.compile_decided(ts, t + k as usize, horizon, depth)
                        })
                        .collect::<Result<_, _>>()?,
                ),
                None => {
                    return Err(
                        "liveness property (always [m:$]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                            .to_string(),
                    )
                }
            },
            Prop::RangedEventually(m, n, _, p) => match n {
                Some(n) => pair_or(
                    (*m..=*n)
                        .map(|k| {
                            p.compile_decided(ts, t + k as usize, horizon, depth)
                        })
                        .collect::<Result<_, _>>()?,
                ),
                None => {
                    return Err(
                        "liveness property (s_eventually [m:$]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                            .to_string(),
                    )
                }
            },
            Prop::Past(p) => {
                if t == 0 {
                    // Undecided in decided-pair contexts
                    // (evaluator); plain compile_at still
                    // refuses by name in compile_inner.
                    (Expr::Bool(false), Expr::Bool(false))
                } else {
                    p.compile_decided(ts, t - 1, horizon, depth)?
                }
            }
            Prop::PastEnabled(p, n, en) => {
                // Exact over the unroll: the n-th enabled
                // tick strictly before t, if the scan
                // finds it; otherwise undecided.
                let sel =
                    Self::past_enabled_selection(en, *n, ts, t, depth)?;
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for (k, sel_k) in sel.into_iter().enumerate() {
                    let (pt, pf) =
                        p.compile_decided(ts, k, k, depth)?;
                    true_terms
                        .push(Expr::and(vec![sel_k.clone(), pt]));
                    false_terms.push(Expr::and(vec![sel_k, pf]));
                }
                (Expr::or(true_terms), Expr::or(false_terms))
            }
            Prop::Always(p) => {
                let w = p.window().ok_or_else(|| {
                    "liveness property inside always has no finite monitor/SMT window (refused by name)"
                        .to_string()
                })? as usize;
                if depth <= w {
                    return Err("always: unroll depth within property window".into());
                }
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for tt in t..depth - w {
                    let (a, b) = p.compile_decided(ts, tt, horizon, depth)?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (
                    if horizon + 1 >= depth {
                        Expr::and(true_terms)
                    } else {
                        Expr::Bool(false)
                    },
                    Expr::or(false_terms),
                )
            }
            Prop::StrongEventually(_)
            | Prop::StrongAlways(_)
            | Prop::StrongUntil(..)
            | Prop::WeakUntil(..)
            | Prop::UntilWith(..)
            | Prop::StrongUntilWith(..)
            | Prop::GotoRange(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::NonConsecutiveUnbounded(..)
            | Prop::GotoUnbounded(..)
            | Prop::Repeat(_, _, None)
            | Prop::Concat(_, _, None, _) => {
                return Err(
                    "liveness property (s_eventually/s_always/s_until/weak_until/until_with/s_until_with/unbounded goto [->n] / occurrence-range [->lo:hi]/[=lo:hi] / unbounded non-consecutive [=n]/[=n:$] / unbounded repetition [*m:$]/[*]/[+] / unbounded delay ##[*]/##[+]/##[m:$]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                        .to_string(),
                )
            }
            Prop::Goto(..)
            | Prop::NonConsecutive(..)
            | Prop::Repeat(..)
            | Prop::SeqAnd(..)
            | Prop::SeqOr(..)
            | Prop::Concat(..)
            | Prop::Intersect(..)
            | Prop::Throughout(..)
            | Prop::Within(..)
            | Prop::FirstMatch(_) => {
                let w = self.window().ok_or_else(|| {
                    "sequence is liveness (unbounded repetition/delay/goto/non-consecutive operand) with no finite monitor/SMT window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                        .to_string()
                })?;
                if w > 128 {
                    return Err(format!(
                        "sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                if self.admits_empty() {
                    true_terms.push(Expr::Bool(true));
                }
                for o in 0..=w {
                    let (a, b) = self.compile_match_end_decided(
                        ts,
                        t,
                        t + o as usize,
                        horizon,
                        depth,
                    )?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (
                    Expr::or(true_terms),
                    if self.admits_empty() {
                        Expr::Bool(false)
                    } else {
                        Expr::and(false_terms)
                    },
                )
            }
        })
    }

    /// Three-valued match-end pair: (a match starting at
    /// `start` definitely ends at `end` as of `horizon`,
    /// it definitely does not). Mirrors the evaluator's
    /// `match_end_decided` with horizon-limited operand
    /// pairs, so an end after the horizon can already be
    /// decided false (operand facts known) but never
    /// decided true.
    fn compile_match_end_decided(
        &self,
        ts: &TransitionSystem,
        start: usize,
        end: usize,
        horizon: usize,
        depth: usize,
    ) -> Result<(Expr, Expr), String> {
        if end >= start && end - start > 128 {
            return Err(format!(
                "sequence match-end expansion offset {} exceeds the named cap 128 (refused by name)",
                end - start
            ));
        }
        fn count_eq(
            p: &Prop,
            ts: &TransitionSystem,
            lo: usize,
            hi: usize,
            horizon: usize,
            depth: usize,
            target: u32,
        ) -> Result<(Expr, Expr), String> {
            let mut known = Expr::int(0);
            let mut unknown = Expr::int(0);
            for j in lo..hi {
                let (a, b) = p.compile_decided(ts, j, horizon, depth)?;
                known = Expr::add(
                    known,
                    Expr::ite(a.clone(), Expr::int(1), Expr::int(0)),
                );
                unknown = Expr::add(
                    unknown,
                    Expr::ite(
                        Expr::and(vec![a.not(), b.not()]),
                        Expr::int(1),
                        Expr::int(0),
                    ),
                );
            }
            let tgt = Expr::int(target as i128);
            Ok((
                Expr::and(vec![
                    Expr::eq(known.clone(), tgt.clone()),
                    Expr::eq(unknown.clone(), Expr::int(0)),
                ]),
                Expr::or(vec![
                    Expr::ugt(known.clone(), tgt.clone()),
                    Expr::ult(Expr::add(known, unknown), tgt),
                ]),
            ))
        }
        fn pair_and(v: Vec<(Expr, Expr)>) -> (Expr, Expr) {
            (
                Expr::and(v.iter().map(|(a, _)| a.clone()).collect()),
                Expr::or(v.iter().map(|(_, b)| b.clone()).collect()),
            )
        }
        fn pair_or(v: Vec<(Expr, Expr)>) -> (Expr, Expr) {
            (
                Expr::or(v.iter().map(|(a, _)| a.clone()).collect()),
                Expr::and(v.iter().map(|(_, b)| b.clone()).collect()),
            )
        }
        Ok(match self {
            Prop::Leaf { .. }
            | Prop::ArithCmp { .. }
            | Prop::SysFn(..)
            | Prop::Triggered(_) => {
                let (a, b) = self.compile_decided(ts, start, horizon, depth)?;
                if end == start {
                    (
                        if end <= horizon { a } else { Expr::Bool(false) },
                        b,
                    )
                } else {
                    (Expr::Bool(false), Expr::Bool(true))
                }
            }
            Prop::Not(p) => {
                if end != start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else if p.window() == Some(0) && !p.admits_empty() {
                    let (a, b) = self.compile_decided(ts, start, horizon, depth)?;
                    (
                        if end <= horizon { a } else { Expr::Bool(false) },
                        b,
                    )
                } else {
                    return Err(
                        "negation of a temporal/empty-match sequence as sequence operand (named refusal)"
                            .into(),
                    );
                }
            }
            Prop::And(v) => {
                if v.is_empty() {
                    // `true` sequence (the `##n` leading
                    // operand): length 1, ends at start,
                    // decided once start is within the
                    // horizon. Mirrors the evaluator,
                    // compile_match_end, and the monitor
                    // seq-end pair; without this the combo
                    // expansion below yields no assignment
                    // (max of no ends) and the decided pair
                    // reads decided-false, so
                    // `disable iff (c) a |-> ##1 b` compiled
                    // bad/hit wrong in SMT.
                    return Ok(if end == start {
                        (
                            if end <= horizon {
                                Expr::Bool(true)
                            } else {
                                Expr::Bool(false)
                            },
                            Expr::Bool(false),
                        )
                    } else {
                        (Expr::Bool(false), Expr::Bool(true))
                    });
                }
                if end < start {
                    return Ok((Expr::Bool(false), Expr::Bool(true)));
                }
                fn combos(
                    v: &[Prop],
                    span: usize,
                    idx: usize,
                    cur: &mut Vec<Option<usize>>,
                    out: &mut Vec<Vec<Option<usize>>>,
                ) -> Result<(), String> {
                    if out.len() > 4096 {
                        return Err(
                            "sequence `and` match-end expansion exceeds the named cap 4096 (refused by name)"
                                .into(),
                        );
                    }
                    if idx == v.len() {
                        if cur.iter().filter_map(|o| *o).max() == Some(span) {
                            out.push(cur.clone());
                        }
                        return Ok(());
                    }
                    let w = v[idx].window().unwrap_or(0) as usize;
                    for o in 0..=w.min(span) {
                        cur.push(Some(o));
                        combos(v, span, idx + 1, cur, out)?;
                        cur.pop();
                    }
                    if v[idx].admits_empty() {
                        cur.push(None);
                        combos(v, span, idx + 1, cur, out)?;
                        cur.pop();
                    }
                    Ok(())
                }
                let mut assignments = Vec::new();
                combos(v, end - start, 0, &mut Vec::new(), &mut assignments)?;
                let mut terms = Vec::new();
                for assignment in assignments {
                    let mut conj = Vec::new();
                    for (p, o) in v.iter().zip(assignment.iter()) {
                        conj.push(match o {
                            Some(o) => p.compile_match_end_decided(
                                ts,
                                start,
                                start + o,
                                horizon,
                                depth,
                            )?,
                            None => (Expr::Bool(true), Expr::Bool(false)),
                        });
                    }
                    terms.push(pair_and(conj));
                }
                pair_or(terms)
            }
            Prop::Or(v) => {
                let mut terms = Vec::new();
                for p in v {
                    terms.push(
                        p.compile_match_end_decided(ts, start, end, horizon, depth)?,
                    );
                }
                pair_or(terms)
            }
            Prop::Next(p) => {
                if end <= start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    p.compile_match_end_decided(ts, start + 1, end, horizon, depth)?
                }
            }
            Prop::Delay(n, p) => {
                if end < start + *n as usize {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    p.compile_match_end_decided(
                        ts,
                        start + *n as usize,
                        end,
                        horizon,
                        depth,
                    )?
                }
            }
            Prop::DelayRange(m, n, p) => {
                let mut terms = Vec::new();
                for k in *m..=*n {
                    terms.push(p.compile_match_end_decided(
                        ts,
                        start + k as usize,
                        end,
                        horizon,
                        depth,
                    )?);
                }
                pair_or(terms)
            }
            Prop::Eventually(n, p) => Prop::DelayRange(0, *n, p.clone())
                .compile_match_end_decided(ts, start, end, horizon, depth)?,
            Prop::Until(a, b, n) => {
                if end < start || end > start + *n as usize {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let (bt, bf) = b.compile_decided(ts, end, horizon, depth)?;
                    let mut conj = vec![bt];
                    let mut block = vec![bf];
                    for j in start..end {
                        let (at, af) = a.compile_decided(ts, j, horizon, depth)?;
                        conj.push(at);
                        block.push(af);
                    }
                    (
                        if end <= horizon {
                            Expr::and(conj)
                        } else {
                            Expr::Bool(false)
                        },
                        Expr::or(block),
                    )
                }
            }
                        Prop::PastEnabled(..) => {
                if end != start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let (a, b) =
                        self.compile_decided(ts, start, horizon, depth)?;
                    (
                        if end <= horizon {
                            a
                        } else {
                            Expr::Bool(false)
                        },
                        b,
                    )
                }
            }
            Prop::Past(p) => {
                if end != start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else if start == 0 {
                    (Expr::Bool(false), Expr::Bool(false))
                } else if p.window() == Some(0) && !p.admits_empty() {
                    let (a, b) =
                        p.compile_decided(ts, start - 1, horizon, depth)?;
                    (
                        if end <= horizon { a } else { Expr::Bool(false) },
                        b,
                    )
                } else {
                    return Err(
                        "temporal/empty-match $past as sequence operand (named refusal)".into(),
                    );
                }
            }
            Prop::Goto(p, count, bound) => {
                if end < start || end > start + *bound as usize {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let (pt, pf) = p.compile_decided(ts, end, horizon, depth)?;
                    let (ct, cf) =
                        count_eq(p, ts, start, end, horizon, depth, count - 1)?;
                    (
                        if end <= horizon {
                            Expr::and(vec![pt, ct])
                        } else {
                            Expr::Bool(false)
                        },
                        Expr::or(vec![pf, cf]),
                    )
                }
            }
            Prop::GotoUnbounded(p, count) => {
                if end < start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let (pt, pf) = p.compile_decided(ts, end, horizon, depth)?;
                    let (ct, cf) =
                        count_eq(p, ts, start, end, horizon, depth, count - 1)?;
                    (
                        if end <= horizon {
                            Expr::and(vec![pt, ct])
                        } else {
                            Expr::Bool(false)
                        },
                        Expr::or(vec![pf, cf]),
                    )
                }
            }
            Prop::NonConsecutive(p, count, bound) => {
                if end < start || end > start + *bound as usize {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let (mut kb, mut ub, mut kt, mut ut) =
                        (Expr::int(0), Expr::int(0), Expr::int(0), Expr::int(0));
                    for j in start..=end {
                        let (a, b) = p.compile_decided(ts, j, horizon, depth)?;
                        let known = Expr::ite(a.clone(), Expr::int(1), Expr::int(0));
                        let unknown = Expr::ite(
                            Expr::and(vec![a.not(), b.not()]),
                            Expr::int(1),
                            Expr::int(0),
                        );
                        kt = Expr::add(kt, known.clone());
                        ut = Expr::add(ut, unknown.clone());
                        if j < end {
                            kb = Expr::add(kb, known);
                            ub = Expr::add(ub, unknown);
                        }
                    }
                    let lo_e = Expr::int(*count as i128);
                    let before_total = Expr::add(kb.clone(), ub);
                    let through_total = Expr::add(kt.clone(), ut);
                    let true_e = match Some(*count) {
                        Some(h) => Expr::and(vec![
                            Expr::uge(kb, lo_e.clone()),
                            Expr::ule(through_total, Expr::int(h as i128)),
                        ]),
                        None => Expr::uge(kb, lo_e.clone()),
                    };
                    let false_e = match Some(*count) {
                        Some(h) => Expr::or(vec![
                            Expr::ult(before_total, lo_e),
                            Expr::ugt(kt, Expr::int(h as i128)),
                        ]),
                        None => Expr::ult(before_total, lo_e),
                    };
                    (
                        if end <= horizon { true_e } else { Expr::Bool(false) },
                        false_e,
                    )
                }
            }
            Prop::Intersect(a, b) => {
                let (at, af) =
                    a.compile_match_end_decided(ts, start, end, horizon, depth)?;
                let (bt, bf) =
                    b.compile_match_end_decided(ts, start, end, horizon, depth)?;
                (
                    Expr::and(vec![at, bt]),
                    Expr::or(vec![af, bf]),
                )
            }
            Prop::Throughout(e, seq) => {
                let (st, sf) =
                    seq.compile_match_end_decided(ts, start, end, horizon, depth)?;
                let mut conj = vec![st];
                let mut block = vec![sf];
                if end >= start {
                    for j in start..=end {
                        let (et, ef) = e.compile_decided(ts, j, horizon, depth)?;
                        conj.push(et);
                        block.push(ef);
                    }
                }
                (Expr::and(conj), Expr::or(block))
            }
            Prop::Within(inner, outer) => {
                let (ot, of) =
                    outer.compile_match_end_decided(ts, start, end, horizon, depth)?;
                let mut contained_t = Vec::new();
                let mut contained_f = Vec::new();
                if inner.admits_empty() {
                    contained_t.push(Expr::Bool(true));
                    contained_f.push(Expr::Bool(false));
                }
                if end >= start {
                    for s0 in start..=end {
                        for e0 in s0..=end {
                            let (a, b) = inner.compile_match_end_decided(
                                ts, s0, e0, horizon, depth,
                            )?;
                            contained_t.push(a);
                            contained_f.push(b);
                        }
                    }
                }
                (
                    Expr::and(vec![ot, Expr::or(contained_t)]),
                    Expr::or(vec![of, Expr::and(contained_f)]),
                )
            }
            Prop::FirstMatch(p) => {
                if p.admits_empty() {
                    // Empty match is earliest: no nonempty end.
                    return Ok((Expr::Bool(false), Expr::Bool(true)));
                }
                let (ht, hf) =
                    p.compile_match_end_decided(ts, start, end, horizon, depth)?;
                let mut earlier_t = Vec::new();
                let mut earlier_f = Vec::new();
                for j in start..end {
                    let (a, b) =
                        p.compile_match_end_decided(ts, start, j, horizon, depth)?;
                    earlier_t.push(a);
                    earlier_f.push(b);
                }
                (
                    Expr::and(vec![ht, Expr::and(earlier_f)]),
                    Expr::or(vec![hf, Expr::or(earlier_t)]),
                )
            }
            Prop::GotoRange(p, lo, hi) => {
                if end < start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let mut terms = Vec::new();
                    for k in *lo..=*hi {
                        if k == 0 {
                            continue;
                        }
                        let (pt, pf) =
                            p.compile_decided(ts, end, horizon, depth)?;
                        let (ct, cf) = count_eq(
                            p,
                            ts,
                            start,
                            end,
                            horizon,
                            depth,
                            k - 1,
                        )?;
                        terms.push((
                            if end <= horizon {
                                Expr::and(vec![pt, ct])
                            } else {
                                Expr::Bool(false)
                            },
                            Expr::or(vec![pf, cf]),
                        ));
                    }
                    pair_or(terms)
                }
            }
            Prop::NonConsecutiveRange(p, lo, hi) => {
                if end < start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let (mut kb, mut ub, mut kt, mut ut) =
                        (Expr::int(0), Expr::int(0), Expr::int(0), Expr::int(0));
                    for j in start..=end {
                        let (a, b) = p.compile_decided(ts, j, horizon, depth)?;
                        let known = Expr::ite(a.clone(), Expr::int(1), Expr::int(0));
                        let unknown = Expr::ite(
                            Expr::and(vec![a.not(), b.not()]),
                            Expr::int(1),
                            Expr::int(0),
                        );
                        kt = Expr::add(kt, known.clone());
                        ut = Expr::add(ut, unknown.clone());
                        if j < end {
                            kb = Expr::add(kb, known);
                            ub = Expr::add(ub, unknown);
                        }
                    }
                    let lo_e = Expr::int(*lo as i128);
                    let before_total = Expr::add(kb.clone(), ub);
                    let through_total = Expr::add(kt.clone(), ut);
                    let true_e = match Some(*hi) {
                        Some(h) => Expr::and(vec![
                            Expr::uge(kb, lo_e.clone()),
                            Expr::ule(through_total, Expr::int(h as i128)),
                        ]),
                        None => Expr::uge(kb, lo_e.clone()),
                    };
                    let false_e = match Some(*hi) {
                        Some(h) => Expr::or(vec![
                            Expr::ult(before_total, lo_e),
                            Expr::ugt(kt, Expr::int(h as i128)),
                        ]),
                        None => Expr::ult(before_total, lo_e),
                    };
                    (
                        if end <= horizon { true_e } else { Expr::Bool(false) },
                        false_e,
                    )
                }
            }
            Prop::NonConsecutiveUnbounded(p, lo, hi) => {
                if end < start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let (mut kb, mut ub, mut kt, mut ut) =
                        (Expr::int(0), Expr::int(0), Expr::int(0), Expr::int(0));
                    for j in start..=end {
                        let (a, b) = p.compile_decided(ts, j, horizon, depth)?;
                        let known = Expr::ite(a.clone(), Expr::int(1), Expr::int(0));
                        let unknown = Expr::ite(
                            Expr::and(vec![a.not(), b.not()]),
                            Expr::int(1),
                            Expr::int(0),
                        );
                        kt = Expr::add(kt, known.clone());
                        ut = Expr::add(ut, unknown.clone());
                        if j < end {
                            kb = Expr::add(kb, known);
                            ub = Expr::add(ub, unknown);
                        }
                    }
                    let lo_e = Expr::int(*lo as i128);
                    let before_total = Expr::add(kb.clone(), ub);
                    let through_total = Expr::add(kt.clone(), ut);
                    let true_e = match *hi {
                        Some(h) => Expr::and(vec![
                            Expr::uge(kb, lo_e.clone()),
                            Expr::ule(through_total, Expr::int(h as i128)),
                        ]),
                        None => Expr::uge(kb, lo_e.clone()),
                    };
                    let false_e = match *hi {
                        Some(h) => Expr::or(vec![
                            Expr::ult(before_total, lo_e),
                            Expr::ugt(kt, Expr::int(h as i128)),
                        ]),
                        None => Expr::ult(before_total, lo_e),
                    };
                    (
                        if end <= horizon { true_e } else { Expr::Bool(false) },
                        false_e,
                    )
                }
            }
            Prop::Repeat(p, lo, hi) => {
                if end < start || *hi == Some(0) {
                    (Expr::Bool(false), Expr::Bool(true))
                } else if p.window() == Some(0) && !p.admits_empty() {
                    // Boolean operand: one repetition/cycle.
                    let count = (end - start + 1) as u32;
                    if count < *lo || hi.map(|h| count > h).unwrap_or(false) {
                        (Expr::Bool(false), Expr::Bool(true))
                    } else {
                        let mut terms = Vec::new();
                        for j in start..=end {
                            terms.push(p.compile_decided(ts, j, horizon, depth)?);
                        }
                        pair_and(terms)
                    }
                } else {
                    // Multi-cycle operand: memoized DP over
                    // repetition count / intermediate ends.
                    let span = end - start + 1;
                    let k_max = hi
                        .unwrap_or(span as u32)
                        .min(span as u32)
                        .min(64);
                    if *lo > k_max {
                        (Expr::Bool(false), Expr::Bool(true))
                    } else if (k_max as usize) * span * span > 262_144 {
                        return Err(
                            "consecutive repetition match-end expansion exceeds the named cap 262144 (refused by name)"
                                .into(),
                        );
                    } else {
                        fn exact(
                            p: &Prop,
                            ts: &TransitionSystem,
                            k: u32,
                            s0: usize,
                            e0: usize,
                            horizon: usize,
                            depth: usize,
                            memo: &mut BTreeMap<
                                (u32, usize, usize),
                                (Expr, Expr),
                            >,
                        ) -> Result<(Expr, Expr), String> {
                            if k == 0 || e0 < s0 {
                                return Ok((Expr::Bool(false), Expr::Bool(true)));
                            }
                            if let Some(v) = memo.get(&(k, s0, e0)) {
                                return Ok(v.clone());
                            }
                            let v = if k == 1 {
                                p.compile_match_end_decided(
                                    ts, s0, e0, horizon, depth,
                                )?
                            } else {
                                let mut terms = Vec::new();
                                for mid in s0..e0 {
                                    let a = p.compile_match_end_decided(
                                        ts, s0, mid, horizon, depth,
                                    )?;
                                    let b = exact(
                                        p,
                                        ts,
                                        k - 1,
                                        mid + 1,
                                        e0,
                                        horizon,
                                        depth,
                                        memo,
                                    )?;
                                    terms.push(pair_and(vec![a, b]));
                                }
                                pair_or(terms)
                            };
                            memo.insert((k, s0, e0), v.clone());
                            Ok(v)
                        }
                        let mut memo = BTreeMap::new();
                        let mut terms = Vec::new();
                        for k in (*lo).max(1)..=k_max {
                            terms.push(exact(
                                p, ts, k, start, end, horizon, depth,
                                &mut memo,
                            )?);
                        }
                        pair_or(terms)
                    }
                }
            }
            Prop::SeqAnd(a, b) => {
                if end < start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let mut options_a: Vec<Option<usize>> =
                        (start..=end).map(Some).collect();
                    if a.admits_empty() {
                        options_a.push(None);
                    }
                    let mut options_b: Vec<Option<usize>> =
                        (start..=end).map(Some).collect();
                    if b.admits_empty() {
                        options_b.push(None);
                    }
                    let mut terms = Vec::new();
                    for x in &options_a {
                        for y in &options_b {
                            let max_end = match (x, y) {
                                (Some(u), Some(v)) => Some((*u).max(*v)),
                                (Some(u), None) => Some(*u),
                                (None, Some(v)) => Some(*v),
                                (None, None) => None,
                            };
                            if max_end != Some(end) {
                                continue;
                            }
                            let ta = match x {
                                None => (Expr::Bool(true), Expr::Bool(false)),
                                Some(u) => a.compile_match_end_decided(
                                    ts, start, *u, horizon, depth,
                                )?,
                            };
                            let tb = match y {
                                None => (Expr::Bool(true), Expr::Bool(false)),
                                Some(v) => b.compile_match_end_decided(
                                    ts, start, *v, horizon, depth,
                                )?,
                            };
                            terms.push(pair_and(vec![ta, tb]));
                        }
                    }
                    pair_or(terms)
                }
            }
            Prop::SeqOr(a, b) => pair_or(vec![
                a.compile_match_end_decided(ts, start, end, horizon, depth)?,
                b.compile_match_end_decided(ts, start, end, horizon, depth)?,
            ]),
            Prop::Concat(a, lo, hi, b) => {
                if end < start {
                    (Expr::Bool(false), Expr::Bool(true))
                } else {
                    let mut left_options: Vec<Option<usize>> =
                        (start..=end).map(Some).collect();
                    if a.admits_empty() {
                        left_options.push(None);
                    }
                    let k_max = hi
                        .unwrap_or((end - start + 2) as u32)
                        .min((end - start + 2) as u32);
                    let mut terms = Vec::new();
                    for left in &left_options {
                        let len_left = match left {
                            None => 0usize,
                            Some(e) => e - start + 1,
                        };
                        for k in *lo..=k_max.max(*lo) {
                            if len_left == 0 && k == 0 {
                                continue;
                            }
                            let s0 = start + len_left + k as usize - 1;
                            let left_term = match left {
                                None => (Expr::Bool(true), Expr::Bool(false)),
                                Some(e) => a.compile_match_end_decided(
                                    ts, start, *e, horizon, depth,
                                )?,
                            };
                            if s0 <= end {
                                let total = len_left + k as usize
                                    + (end - s0 + 1) - 1;
                                if start + total - 1 == end {
                                    let right = b
                                        .compile_match_end_decided(
                                            ts, s0, end, horizon, depth,
                                        )?;
                                    terms.push(pair_and(vec![
                                        left_term.clone(),
                                        right,
                                    ]));
                                }
                            }
                            if b.admits_empty() && k >= 1 {
                                let total = len_left + k as usize - 1;
                                if total >= 1 && start + total - 1 == end {
                                    // Right empty: composite end
                                    // is structural given left.
                                    let (lt, lf) = left_term;
                                    terms.push((
                                        if end <= horizon {
                                            lt
                                        } else {
                                            Expr::Bool(false)
                                        },
                                        lf,
                                    ));
                                }
                            }
                        }
                    }
                    pair_or(terms)
                }
            }
            _ => {
                return Err(format!(
                    "property form {self:?} is not a bounded sequence operand (named refusal; no match end)"
                ))
            }
        })
    }

    /// SMT expression: this sequence has a match starting
    /// at cycle `t` and ending exactly at `t + offset`.
    /// Expansion cap: offset/window past 128 refuses.
    fn compile_match_end(
        &self,
        ts: &TransitionSystem,
        t: usize,
        offset: u32,
        depth: usize,
    ) -> Result<Expr, String> {
        if offset > 128 {
            return Err(format!(
                "sequence match-end expansion offset {offset} exceeds the named cap 128 (refused by name)"
            ));
        }
        Ok(match self {
            Prop::Leaf { .. } | Prop::ArithCmp { .. } => {
                if offset == 0 {
                    if self.contains_past_enabled() {
                        // A match exists only on a decided
                        // attempt; insufficient enabled
                        // history is no match, not a
                        // default-valued one.
                        self.compile_decided(ts, t, t, depth)?.0
                    } else {
                        self.compile_inner(ts, t, depth)?
                    }
                } else {
                    Expr::Bool(false)
                }
            }
            Prop::Not(p) => {
                if offset == 0 && p.window() == Some(0) && !p.admits_empty() {
                    self.compile_inner(ts, t, depth)?
                } else if offset == 0 {
                    return Err(
                        "negation of a temporal sequence as sequence operand (named refusal)"
                            .into(),
                    );
                } else {
                    Expr::Bool(false)
                }
            }
            Prop::And(v) => {
                if v.is_empty() {
                    return Ok(if offset == 0 {
                        Expr::Bool(true)
                    } else {
                        Expr::Bool(false)
                    });
                }
                // Offset assignments, max == offset; a
                // component may take its empty match.
                fn combos(
                    v: &[Prop],
                    offset: u32,
                    idx: usize,
                    cur: &mut Vec<Option<u32>>,
                    out: &mut Vec<Vec<Option<u32>>>,
                ) -> Result<(), String> {
                    if out.len() > 4096 {
                        return Err(
                            "sequence `and` match-end expansion exceeds the named cap 4096 (refused by name)"
                                .into(),
                        );
                    }
                    if idx == v.len() {
                        if cur.iter().flatten().max().copied() == Some(offset) {
                            out.push(cur.clone());
                        }
                        return Ok(());
                    }
                    let w = v[idx].window().unwrap_or(0).min(offset);
                    let mut options: Vec<Option<u32>> =
                        (0..=w).map(Some).collect();
                    if v[idx].admits_empty() {
                        options.push(None);
                    }
                    for o in options {
                        cur.push(o);
                        combos(v, offset, idx + 1, cur, out)?;
                        cur.pop();
                    }
                    Ok(())
                }
                let mut assignments = Vec::new();
                combos(v, offset, 0, &mut Vec::new(), &mut assignments)?;
                let mut terms = Vec::new();
                for assignment in assignments {
                    let mut conj = Vec::new();
                    for (p, o) in v.iter().zip(assignment.iter()) {
                        conj.push(match o {
                            None => Expr::Bool(true),
                            Some(o) => {
                                p.compile_match_end(ts, t, *o, depth)?
                            }
                        });
                    }
                    terms.push(Expr::and(conj));
                }
                Expr::or(terms)
            }
            Prop::Or(v) => Expr::or(
                v.iter()
                    .map(|p| p.compile_match_end(ts, t, offset, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Next(p) => {
                Prop::Delay(1, p.clone()).compile_match_end(ts, t, offset, depth)?
            }
            Prop::Delay(n, p) => {
                if p.admits_empty() && *n >= 1 && offset == n - 1 {
                    Expr::Bool(true)
                } else if offset < *n {
                    Expr::Bool(false)
                } else {
                    p.compile_match_end(ts, t + *n as usize, offset - n, depth)?
                }
            }
            Prop::DelayRange(m, n, p) => {
                let mut terms = Vec::new();
                for k in *m..=*n {
                    terms.push(
                        Prop::Delay(k, p.clone())
                            .compile_match_end(ts, t, offset, depth)?,
                    );
                }
                Expr::or(terms)
            }
            Prop::Eventually(n, p) => {
                Prop::DelayRange(0, *n, p.clone()).compile_match_end(ts, t, offset, depth)?
            }
            Prop::Until(a, b, n) => {
                if offset > *n {
                    Expr::Bool(false)
                } else {
                    let mut conj = vec![b.compile_inner(ts, t + offset as usize, depth)?];
                    for j in 0..offset {
                        conj.push(a.compile_inner(ts, t + j as usize, depth)?);
                    }
                    Expr::and(conj)
                }
            }
                        Prop::PastEnabled(..) => {
                if offset != 0 {
                    Expr::Bool(false)
                } else {
                    self.compile_decided(ts, t, t, depth)?.0
                }
            }
            Prop::Past(p) => {
                if offset != 0 {
                    Expr::Bool(false)
                } else if t == 0 {
                    return Err("$past at attempt cycle 0 has no history".into());
                } else {
                    // Match of p ending at t-1, reported at t:
                    // p holds as a sequence from t-1 with any
                    // end <= t-1 is the boolean form; the
                    // breadth fragment only admits $past of a
                    // boolean in sequence position.
                    if p.window() == Some(0) {
                        p.compile_inner(ts, t - 1, depth)?
                    } else {
                        return Err(
                            "temporal $past as sequence operand (named refusal)".into(),
                        );
                    }
                }
            }
            Prop::Goto(p, count, bound) => {
                if offset > *bound {
                    Expr::Bool(false)
                } else {
                    let mut sum = Expr::int(0);
                    for j in 0..offset {
                        let occ = p.compile_inner(ts, t + j as usize, depth)?;
                        sum = Expr::add(
                            sum,
                            Expr::ite(occ, Expr::int(1), Expr::int(0)),
                        );
                    }
                    Expr::and(vec![
                        p.compile_inner(ts, t + offset as usize, depth)?,
                        Expr::eq(sum, Expr::int(*count as i128 - 1)),
                    ])
                }
            }
            Prop::GotoUnbounded(p, count) => {
                // A fixed match end is finite even though
                // the window is not: p at the end and
                // count-1 occurrences before it.
                let mut sum = Expr::int(0);
                for j in 0..offset {
                    let occ = p.compile_inner(ts, t + j as usize, depth)?;
                    sum = Expr::add(
                        sum,
                        Expr::ite(occ, Expr::int(1), Expr::int(0)),
                    );
                }
                Expr::and(vec![
                    p.compile_inner(ts, t + offset as usize, depth)?,
                    Expr::eq(sum, Expr::int(*count as i128 - 1)),
                ])
            }
            Prop::GotoRange(p, lo, hi) => {
                // Fixed end is finite: p at end and
                // lo-1..=hi-1 occurrences before it.
                let mut sum = Expr::int(0);
                for j in 0..offset {
                    let occ = p.compile_inner(ts, t + j as usize, depth)?;
                    sum = Expr::add(
                        sum,
                        Expr::ite(occ, Expr::int(1), Expr::int(0)),
                    );
                }
                Expr::and(vec![
                    p.compile_inner(ts, t + offset as usize, depth)?,
                    Expr::sge(sum.clone(), Expr::int(*lo as i128 - 1)),
                    Expr::sle(sum, Expr::int(*hi as i128 - 1)),
                ])
            }
            Prop::NonConsecutiveRange(p, lo, hi) => {
                let mut sum = Expr::int(0);
                for j in 0..=offset {
                    let occ = p.compile_inner(ts, t + j as usize, depth)?;
                    sum = Expr::add(
                        sum,
                        Expr::ite(occ, Expr::int(1), Expr::int(0)),
                    );
                }
                Expr::and(vec![
                    Expr::sge(sum.clone(), Expr::int(*lo as i128)),
                    Expr::sle(sum, Expr::int(*hi as i128)),
                ])
            }
            Prop::NonConsecutive(p, count, bound) => {
                if offset > *bound {
                    Expr::Bool(false)
                } else {
                let mut before = Expr::int(0);
                let mut through = Expr::int(0);
                for j in 0..=offset {
                    let occ = p.compile_inner(ts, t + j as usize, depth)?;
                    let term = Expr::ite(occ, Expr::int(1), Expr::int(0));
                    through = Expr::add(through, term.clone());
                    if j < offset {
                        before = Expr::add(before, term);
                    }
                }
                match Some(*count) {
                    Some(h) => Expr::and(vec![
                        Expr::sge(before, Expr::int(*count as i128)),
                        Expr::sle(through, Expr::int(h as i128)),
                    ]),
                    None => Expr::sge(before, Expr::int(*count as i128)),
                }
            }
            }
            Prop::Intersect(a, b) => Expr::and(vec![
                a.compile_match_end(ts, t, offset, depth)?,
                b.compile_match_end(ts, t, offset, depth)?,
            ]),
            Prop::Throughout(e, seq) => {
                let mut conj = vec![seq.compile_match_end(ts, t, offset, depth)?];
                for j in 0..=offset {
                    conj.push(e.compile_inner(ts, t + j as usize, depth)?);
                }
                Expr::and(conj)
            }
            Prop::Within(inner, outer) => {
                let mut contained = Vec::new();
                for start in 0..=offset {
                    for end in start..=offset {
                        contained.push(inner.compile_match_end(
                            ts,
                            t + start as usize,
                            end - start,
                            depth,
                        )?);
                    }
                }
                Expr::and(vec![
                    outer.compile_match_end(ts, t, offset, depth)?,
                    Expr::or(contained),
                ])
            }
            Prop::SysFn(..) | Prop::Triggered(_) => {
                if offset == 0 {
                    self.compile_inner(ts, t, depth)?
                } else {
                    Expr::Bool(false)
                }
            }
            Prop::FirstMatch(p) => {
                if p.admits_empty() {
                    // Empty match is earliest: no nonempty end.
                    return Ok(Expr::Bool(false));
                }
                let mut conj = vec![p.compile_match_end(ts, t, offset, depth)?];
                for j in 0..offset {
                    conj.push(p.compile_match_end(ts, t, j, depth)?.not());
                }
                Expr::and(conj)
            }
            Prop::NonConsecutiveUnbounded(p, lo, hi) => {
                let mut sum = Expr::int(0);
                for j in 0..=offset {
                    let occ = p.compile_inner(ts, t + j as usize, depth)?;
                    sum = Expr::add(
                        sum,
                        Expr::ite(occ, Expr::int(1), Expr::int(0)),
                    );
                }
                match hi {
                    Some(h) => Expr::and(vec![
                        Expr::sge(sum.clone(), Expr::int(*lo as i128)),
                        Expr::sle(sum, Expr::int(*h as i128)),
                    ]),
                    None => Expr::sge(sum, Expr::int(*lo as i128)),
                }
            }
            Prop::Repeat(p, lo, hi) => {
                if *hi == Some(0) {
                    Expr::Bool(false)
                } else if p.window() == Some(0) && !p.admits_empty() {
                    let count = offset + 1;
                    if count < *lo || hi.map(|h| count > h).unwrap_or(false) {
                        Expr::Bool(false)
                    } else {
                        Expr::and(
                            (0..=offset)
                                .map(|j| {
                                    p.compile_inner(ts, t + j as usize, depth)
                                })
                                .collect::<Result<_, _>>()?,
                        )
                    }
                } else {
                    let span = (offset + 1) as usize;
                    let k_max = hi
                        .unwrap_or(offset + 1)
                        .min(offset + 1)
                        .min(64);
                    if *lo > k_max {
                        Expr::Bool(false)
                    } else if (k_max as usize) * span * span > 262_144 {
                        return Err(
                            "consecutive repetition match-end expansion exceeds the named cap 262144 (refused by name)"
                                .into(),
                        );
                    } else {
                        fn exact(
                            p: &Prop,
                            ts: &TransitionSystem,
                            k: u32,
                            s0: usize,
                            e0: usize,
                            depth: usize,
                            memo: &mut BTreeMap<(u32, usize, usize), Expr>,
                        ) -> Result<Expr, String> {
                            if k == 0 || e0 < s0 {
                                return Ok(Expr::Bool(false));
                            }
                            if let Some(v) = memo.get(&(k, s0, e0)) {
                                return Ok(v.clone());
                            }
                            let v = if k == 1 {
                                p.compile_match_end(
                                    ts,
                                    s0,
                                    (e0 - s0) as u32,
                                    depth,
                                )?
                            } else {
                                let mut terms = Vec::new();
                                for mid in s0..e0 {
                                    terms.push(Expr::and(vec![
                                        p.compile_match_end(
                                            ts,
                                            s0,
                                            (mid - s0) as u32,
                                            depth,
                                        )?,
                                        exact(
                                            p,
                                            ts,
                                            k - 1,
                                            mid + 1,
                                            e0,
                                            depth,
                                            memo,
                                        )?,
                                    ]));
                                }
                                Expr::or(terms)
                            };
                            memo.insert((k, s0, e0), v.clone());
                            Ok(v)
                        }
                        let mut memo = BTreeMap::new();
                        let mut terms = Vec::new();
                        for k in (*lo).max(1)..=k_max {
                            terms.push(exact(
                                p,
                                ts,
                                k,
                                t,
                                t + offset as usize,
                                depth,
                                &mut memo,
                            )?);
                        }
                        Expr::or(terms)
                    }
                }
            }
            Prop::SeqAnd(a, b) => {
                let end = t + offset as usize;
                let mut options_a: Vec<Option<usize>> =
                    (t..=end).map(Some).collect();
                if a.admits_empty() {
                    options_a.push(None);
                }
                let mut options_b: Vec<Option<usize>> =
                    (t..=end).map(Some).collect();
                if b.admits_empty() {
                    options_b.push(None);
                }
                let mut terms = Vec::new();
                for x in &options_a {
                    for y in &options_b {
                        let max_end = match (x, y) {
                            (Some(u), Some(v)) => Some((*u).max(*v)),
                            (Some(u), None) => Some(*u),
                            (None, Some(v)) => Some(*v),
                            (None, None) => None,
                        };
                        if max_end != Some(end) {
                            continue;
                        }
                        let ta = match x {
                            None => Expr::Bool(true),
                            Some(u) => a.compile_match_end(
                                ts,
                                t,
                                (u - t) as u32,
                                depth,
                            )?,
                        };
                        let tb = match y {
                            None => Expr::Bool(true),
                            Some(v) => b.compile_match_end(
                                ts,
                                t,
                                (v - t) as u32,
                                depth,
                            )?,
                        };
                        terms.push(Expr::and(vec![ta, tb]));
                    }
                }
                Expr::or(terms)
            }
            Prop::SeqOr(a, b) => Expr::or(vec![
                a.compile_match_end(ts, t, offset, depth)?,
                b.compile_match_end(ts, t, offset, depth)?,
            ]),
            Prop::Concat(a, lo, hi, b) => {
                let end = t + offset as usize;
                let mut left_options: Vec<Option<usize>> =
                    (t..=end).map(Some).collect();
                if a.admits_empty() {
                    left_options.push(None);
                }
                let k_max = hi
                    .unwrap_or(offset + 2)
                    .min(offset + 2);
                let mut terms = Vec::new();
                for left in &left_options {
                    let len_left = match left {
                        None => 0usize,
                        Some(e) => e - t + 1,
                    };
                    for k in *lo..=k_max.max(*lo) {
                        if len_left == 0 && k == 0 {
                            continue;
                        }
                        let s0 = t + len_left + k as usize - 1;
                        let left_term = match left {
                            None => Expr::Bool(true),
                            Some(e) => a.compile_match_end(
                                ts,
                                t,
                                (e - t) as u32,
                                depth,
                            )?,
                        };
                        if s0 <= end {
                            let total = len_left + k as usize
                                + (end - s0 + 1) - 1;
                            if t + total - 1 == end {
                                terms.push(Expr::and(vec![
                                    left_term.clone(),
                                    b.compile_match_end(
                                        ts,
                                        s0,
                                        (end - s0) as u32,
                                        depth,
                                    )?,
                                ]));
                            }
                        }
                        if b.admits_empty() && k >= 1 {
                            let total = len_left + k as usize - 1;
                            if total >= 1 && t + total - 1 == end {
                                terms.push(left_term);
                            }
                        }
                    }
                }
                Expr::or(terms)
            }
            _ => {
                return Err(format!(
                    "property form {self:?} is not a bounded sequence operand (named refusal; no match end)"
                ))
            }
        })
    }

    fn compile_inner(
        &self,
        ts: &TransitionSystem,
        t: usize,
        depth: usize,
    ) -> Result<Expr, String> {
        // Disable/abort/$past-enable-containing forms
        // compile through the three-valued decided
        // pair: compile_at is the
        // not-false arm (aborted attempts do not fail
        // assert/assume), which stays exact under
        // Not/And/Or/temporal nesting where a boolean
        // `c or p` spelling would not.
        if self.contains_disable()
            || self.contains_abort()
            || (self.contains_past_enabled()
                && !matches!(
                    self,
                    Prop::ArithCmp { .. }
                        | Prop::SysFn(..)
                        | Prop::Triggered(_)
                ))
        {
            match self {
                // Top-level always unwraps per attempt in
                // the match below.
                Prop::Always(_) => {}
                Prop::DisableIf(c, p) => {
                    if let Prop::Always(inner) = p.as_ref() {
                        // disable iff over always: every
                        // attempt in the unroll is aborted
                        // by c during its own window.
                        let w = inner.window().ok_or_else(|| {
                            "liveness property inside always has no finite monitor/SMT window (refused by name)"
                                .to_string()
                        })? as usize;
                        if depth <= w {
                            return Err(
                                "always: unroll depth within property window".into()
                            );
                        }
                        return Ok(Expr::and(
                            (t..depth - w)
                                .map(|tt| {
                                    Prop::DisableIf(c.clone(), inner.clone())
                                        .compile_inner(ts, tt, depth)
                                })
                                .collect::<Result<_, _>>()?,
                        ));
                    }
                    if let Some(e) = self.breadth_error() {
                        return Err(e);
                    }
                    let w = self.window().ok_or_else(|| {
                        "liveness property (s_eventually/s_always/s_until/weak_until/unbounded goto [->n]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                            .to_string()
                    })?;
                    let (_, false_e) =
                        self.compile_decided(ts, t, t + w as usize, depth)?;
                    return Ok(false_e.not());
                }
                Prop::Abort(kind, c, p) => {
                    if let Prop::Always(inner) = p.as_ref() {
                        let w = inner.window().ok_or_else(|| {
                            "liveness property inside always has no finite monitor/SMT window (refused by name)"
                                .to_string()
                        })? as usize;
                        if depth <= w {
                            return Err(
                                "always: unroll depth within property window".into()
                            );
                        }
                        return Ok(Expr::and(
                            (t..depth - w)
                                .map(|tt| {
                                    Prop::Abort(*kind, c.clone(), inner.clone())
                                        .compile_inner(ts, tt, depth)
                                })
                                .collect::<Result<_, _>>()?,
                        ));
                    }
                    if let Some(e) = self.breadth_error() {
                        return Err(e);
                    }
                    let w = self.window().ok_or_else(|| {
                        "liveness property inside abort operator has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                            .to_string()
                    })?;
                    let (_, false_e) =
                        self.compile_decided(ts, t, t + w as usize, depth)?;
                    return Ok(false_e.not());
                }
                _ => {
                    if let Some(e) = self.breadth_error() {
                        return Err(e);
                    }
                    let w = self.window().ok_or_else(|| {
                        "liveness property (s_eventually/s_always/s_until/weak_until/unbounded goto [->n]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                            .to_string()
                    })?;
                    let (_, false_e) =
                        self.compile_decided(ts, t, t + w as usize, depth)?;
                    return Ok(false_e.not());
                }
            }
        }
        let leaf_expr = |name: &str, op: &str, value: i128, tt: usize| -> Expr {
            let e = ts.at_cycle(&ts.leaves[name], tt);
            match e.sort() {
                crate::smt::Sort::Bool => {
                    // Bool leaf as 0/1 compared against value:
                    // a bare leaf compiles from leaf != 0, and
                    // its negation from leaf == 0.
                    match (op, value) {
                        ("==", 0) | ("!=", 1) | ("<", 1) | ("<=", 0) => e.not(),
                        ("==", 1) | ("!=", 0) | (">", 0) | (">=", 1) => e,
                        ("!=", _) | ("<=", _) if value > 1 => Expr::Bool(true),
                        (">=", 0) => Expr::Bool(true),
                        ("<", _) if value > 1 => Expr::Bool(true),
                        _ => Expr::Bool(false),
                    }
                }
                crate::smt::Sort::Int => {
                    let c = Expr::int(value);
                    match op {
                        "==" => Expr::eq(e, c),
                        "!=" => Expr::eq(e, c).not(),
                        "<" => Expr::ult(e, c),
                        "<=" => Expr::ule(e, c),
                        ">" => Expr::ugt(e, c),
                        ">=" => Expr::uge(e, c),
                        _ => unreachable!(),
                    }
                }
                crate::smt::Sort::Bv(w) => {
                    let c = Expr::bv(value as u128, w);
                    match op {
                        "==" => Expr::eq(e, c),
                        "!=" => Expr::eq(e, c).not(),
                        "<" => Expr::ult(e, c),
                        "<=" => Expr::ule(e, c),
                        ">" => Expr::ugt(e, c),
                        ">=" => Expr::uge(e, c),
                                                _ => unreachable!(),
                    }
                }
                crate::smt::Sort::Data(name) => {
                    panic!("property leaf `{name}` is datatype-sorted (named refusal; property leaves are scalar)")
                }
            }
        };
        // Arithmetic-expression compilation (Tier 2): leaves
        // at their census sort, constants resized to the
        // sibling width, division truncating (BV bvsdiv/
        // bvudiv by signedness context; Int via div_trunc so
        // Euclidean SMT div never leaks). Signed INT_MIN/-1
        // wraps in BV on this surface (named totalization;
        // contract/spec predicates raise an obligation
        // instead).
        fn compile_arith(
            e: &PropExpr,
            ts: &TransitionSystem,
            t: usize,
            ctx: Option<(bool, u32)>,
            depth: usize,
        ) -> Result<(Expr, Option<(bool, u32)>), String> {
            use crate::smt::Sort;
            // Bool-sorted leaf as a 1-bit BV (bitwise ops
            // over boolean leaves: req & grant).
            fn bool_to_bv(e: Expr) -> Expr {
                if e.sort() == Sort::Bool {
                    Expr::ite(e, Expr::bv(1, 1), Expr::bv(0, 1))
                } else {
                    e
                }
            }
            // A signed sized literal sign-extends to the
            // sibling width; the generic literal resize in
            // coerce_pair would zero-extend its bits.
            fn adjust_sized(e: Expr, ast: &PropExpr, sibling: &Expr) -> Expr {
                if let PropExpr::SizedConst(v, w, true) = ast {
                    if let Sort::Bv(sw) = sibling.sort() {
                        if sw > *w {
                            return Expr::bv(*v as u128, sw);
                        }
                    }
                }
                e
            }
            match e {
                PropExpr::Leaf(name) => {
                    let expr = ts
                        .leaves
                        .get(name)
                        .map(|leaf| ts.at_cycle(leaf, t))
                        .ok_or_else(|| {
                            format!("property leaf `{name}` is not in the census")
                        })?;
                    Ok((expr, ctx))
                }
                PropExpr::Const(v) => {
                    // A mathematical constant, not a sized
                    // literal: wrapped non-literal so width
                    // coercion extends the sibling instead
                    // of resizing the constant down to a
                    // leaf width (count == 20 on a 4-bit
                    // leaf is false, not count == 4).
                    let w = ctx.map(|(_, w)| w).unwrap_or(64);
                    let mask = if w >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << w) - 1
                    };
                    let expr = Expr::bvand(
                        Expr::bv(*v as u128, w),
                        Expr::bv(mask, w),
                    );
                    Ok((expr, ctx))
                }
                PropExpr::Neg(inner) => {
                    let (expr, c) = compile_arith(inner, ts, t, ctx, depth)?;
                    // Negation evaluates at the context
                    // width: widen the operand first
                    // (-count at 32 bits is not the 4-bit
                    // negation zero-extended).
                    let expr = match (expr.sort(), ctx) {
                        (Sort::Bv(xw), Some((signed, w))) if xw < w => {
                            if signed {
                                expr.sext(w)
                            } else {
                                expr.zext(w)
                            }
                        }
                        _ => expr,
                    };
                    let expr = match expr.sort() {
                        Sort::Int => Expr::sub(Expr::int(0), expr),
                        Sort::Bv(_) => Expr::BvNeg(Box::new(expr)),
                        Sort::Bool => {
                            return Err(
                                "negation of bool leaf in property arithmetic (named refusal)"
                                                                        .to_string(),
                            )
                        }
                        Sort::Data(name) => {
                            return Err(format!(
                                "bitwise ~ on datatype `{name}` leaf (named refusal; bit operations need a Bool/BV leaf)"
                            ))
                        }
                    };
                    Ok((expr, c))
                }
                PropExpr::Typed(inner, signed, w) => {
                    let (expr, _) =
                        compile_arith(inner, ts, t, Some((*signed, *w)), depth)?;
                    // Widening cast extension follows the
                    // operand's signedness, not the result
                    // type: an unsigned 4-bit leaf cast to
                    // i32 zero-extends (cap=8 stays 8).
                    fn operand_signed(e: &PropExpr) -> bool {
                        match e {
                            PropExpr::Leaf(_) => false,
                            PropExpr::Const(_) => true,
                            PropExpr::SizedConst(_, _, s) => *s,
                            PropExpr::Typed(_, s, _) => *s,
                            PropExpr::CountOnes(_) => true,
                            PropExpr::Select(..)
                            | PropExpr::Concat(_)
                            | PropExpr::StreamConcat(..)
                            | PropExpr::Reduce(..) => false,
                            PropExpr::Neg(x)
                            | PropExpr::BitNot(x)
                            | PropExpr::Past(x, _)
                            | PropExpr::PastEnabled(x, ..) => {
                                operand_signed(x)
                            }
                            PropExpr::Ternary(_, a, b) => {
                                operand_signed(a) && operand_signed(b)
                            }
                            PropExpr::Bin(op, a, b) => {
                                if matches!(*op, "<<" | ">>" | ">>>") {
                                    operand_signed(a)
                                } else {
                                    operand_signed(a) && operand_signed(b)
                                }
                            }
                        }
                    }
                    let expr = match expr.sort() {
                        Sort::Bv(xw) if xw > *w => {
                            Expr::Extract(Box::new(expr), w - 1, 0)
                        }
                        Sort::Bv(xw) if xw < *w => {
                            if operand_signed(inner) {
                                expr.sext(*w)
                            } else {
                                expr.zext(*w)
                            }
                        }
                        _ => expr,
                    };
                    Ok((expr, Some((*signed, *w))))
                }
                PropExpr::CountOnes(inner) => {
                    // Self-determined operand: no context
                    // width leaks in (the bound form wraps
                    // it in its Typed width).
                    let (expr, _) =
                        compile_arith(inner, ts, t, None, depth)?;
                    // SVA $countones returns a 32-bit integer;
                    // a typed context resizes (truncating sum,
                    // matching the evaluator's wrap).
                    let rw = ctx.map(|(_, w)| w).unwrap_or(32).max(1);
                    let one = Expr::bv(1, rw);
                    let zero = Expr::bv(0, rw);
                    let sum = match expr.sort() {
                        Sort::Bool => Expr::ite(expr, one, zero),
                        Sort::Bv(w) => {
                            let mut acc = zero.clone();
                            for k in 0..w {
                                let bit = Expr::Extract(
                                    Box::new(expr.clone()),
                                    k,
                                    k,
                                );
                                acc = Expr::add(
                                    acc,
                                    Expr::ite(
                                        Expr::eq(bit, Expr::bv(1, 1)),
                                        one.clone(),
                                        zero.clone(),
                                    ),
                                );
                            }
                            acc
                        }
                        Sort::Int => {
                            return Err(
                                "$countones on an Int-sorted operand has no width (named refusal; bit functions need a Bool/BV operand)"
                                                                        .to_string(),
                            )
                        }
                        Sort::Data(name) => {
                            return Err(format!(
                                "$countones on datatype `{name}` operand (named refusal; bit functions need a Bool/BV operand)"
                            ))
                        }
                    };
                    Ok((sum, ctx.or(Some((false, rw)))))
                }
                PropExpr::SizedConst(v, w, signed) => {
                    let width = match ctx {
                        Some((_, cw)) if cw > *w && *signed => cw,
                        _ => *w,
                    };
                    Ok((
                        Expr::bv(*v as u128, width),
                        ctx.or(Some((*signed, *w))),
                    ))
                }
                PropExpr::BitNot(inner) => {
                    let (expr, c) = compile_arith(inner, ts, t, ctx, depth)?;
                    // Bitwise not evaluates at the context
                    // width: widen the operand first
                    // (~count at 32 bits inverts the
                    // extended bits too).
                    let expr = match (expr.sort(), ctx) {
                        (Sort::Bv(xw), Some((signed, w))) if xw < w => {
                            if signed {
                                expr.sext(w)
                            } else {
                                expr.zext(w)
                            }
                        }
                        _ => expr,
                    };
                    let expr = match expr.sort() {
                        Sort::Bool => bool_to_bv(expr.not()),
                        Sort::Bv(_) => Expr::BvNot(Box::new(expr)),
                        Sort::Int => {
                            return Err(
                                "bitwise ~ on an Int-sorted leaf has no width (named refusal; bit operations need a Bool/BV leaf)"
                                                                        .to_string(),
                            )
                        }
                        Sort::Data(name) => {
                            return Err(format!(
                                "negation of datatype `{name}` in property arithmetic (named refusal)"
                            ))
                        }
                    };
                    Ok((expr, c))
                }
                PropExpr::Reduce(op, inner) => {
                    let (expr, _) = compile_arith(inner, ts, t, None, depth)?;
                    let bit = match expr.sort() {
                        Sort::Bool => match *op {
                            "&" | "|" | "^" => expr,
                            "~&" | "~|" | "~^" => expr.not(),
                            _ => unreachable!(),
                        },
                        Sort::Bv(w) => {
                            let all_ones = Expr::bv(
                                if w >= 128 {
                                    u128::MAX
                                } else {
                                    (1u128 << w) - 1
                                },
                                w,
                            );
                            match *op {
                                "&" => Expr::eq(expr, all_ones),
                                "~&" => Expr::eq(expr, all_ones).not(),
                                "|" => {
                                    Expr::eq(expr, Expr::bv(0, w)).not()
                                }
                                "~|" => Expr::eq(expr, Expr::bv(0, w)),
                                "^" | "~^" => {
                                    let mut parity = Expr::Bool(false);
                                    for k in 0..w {
                                        let b = Expr::Extract(
                                            Box::new(expr.clone()),
                                            k,
                                            k,
                                        );
                                        let is_one = Expr::eq(
                                            b,
                                            Expr::bv(1, 1),
                                        );
                                        parity = Expr::ite(
                                            is_one,
                                            parity.clone().not(),
                                            parity,
                                        );
                                    }
                                    if *op == "^" {
                                        parity
                                    } else {
                                        parity.not()
                                    }
                                }
                                _ => unreachable!(),
                            }
                        }
                        Sort::Int => {
                            return Err(format!(
                                                                "reduction {op} on an Int-sorted leaf has no width (named refusal; bit operations need a Bool/BV leaf)"
                            ))
                        }
                        Sort::Data(name) => {
                            return Err(format!(
                                "reduction {op} on datatype `{name}` leaf (named refusal; bit operations need a Bool/BV leaf)"
                            ))
                        }
                    };
                    Ok((bool_to_bv(bit), ctx.or(Some((false, 1)))))
                }
                PropExpr::Ternary(c, a, b) => {
                    if let Some(err) = c.breadth_error() {
                        return Err(err);
                    }
                    let cond = c.compile_inner(ts, t, depth)?;
                    let (x, cx) = compile_arith(a, ts, t, ctx, depth)?;
                    let (y, cy) = compile_arith(b, ts, t, ctx, depth)?;
                    let x = adjust_sized(bool_to_bv(x), a, &y);
                    let y = adjust_sized(bool_to_bv(y), b, &x);
                    // Widen branches so a mathematical
                    // constant branch is not resized down
                    // to a leaf width by ite coercion; a
                    // width context (cast / concat operand)
                    // is the widen target instead of 128.
                    let target = ctx.map(|(_, w)| w).unwrap_or(128);
                    let widen = |e: Expr, signed: bool| match e.sort() {
                        Sort::Bv(w) if w < target => {
                            if signed {
                                e.sext(target)
                            } else {
                                e.zext(target)
                            }
                        }
                        _ => e,
                    };
                    let x = widen(
                        x,
                        cx.map(|(s, _)| s).unwrap_or(false),
                    );
                    let y = widen(
                        y,
                        cy.map(|(s, _)| s).unwrap_or(false),
                    );
                    if x.sort() == Sort::Int || y.sort() == Sort::Int {
                        return Err(
                            "ternary ?: branch is Int-sorted (named refusal; branches need Bool/BV leaves)"
                                .to_string(),
                        );
                    }
                    let signed = cx.map(|(s, _)| s).unwrap_or(false)
                        && cy.map(|(s, _)| s).unwrap_or(false);
                    Ok((
                        Expr::ite(cond, x, y),
                        ctx.or(Some((signed, 1))),
                    ))
                }
                PropExpr::Select(base, lo, width) => {
                    if *width == 0 || *width > 128 {
                        return Err(format!(
                            "select width {width} outside 1..=128 (named refusal)"
                        ));
                    }
                    let (x, _) = compile_arith(base, ts, t, None, depth)?;
                    let (lo_e, _) = compile_arith(lo, ts, t, None, depth)?;
                    let x = bool_to_bv(x);
                    let lo_e = bool_to_bv(lo_e);
                    let (xw, low) = match (x.sort(), lo_e.sort()) {
                        (Sort::Bv(xw), Sort::Bv(low)) => (xw, low),
                        _ => {
                            return Err(
                                "select on an Int-sorted leaf/index has no width (named refusal; selects need Bool/BV leaves)"
                                    .to_string(),
                            )
                        }
                    };
                    let result_w = (*width).max(xw).max(low);
                    let x = if xw < result_w {
                        x.zext(result_w)
                    } else {
                        x
                    };
                    let lo_e = if low < result_w {
                        lo_e.zext(result_w)
                    } else {
                        lo_e
                    };
                    let mask = if *width >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << width) - 1
                    };
                    let shifted = Expr::ite(
                        Expr::slt(lo_e.clone(), Expr::bv(0, result_w)),
                        Expr::shl(
                            x.clone(),
                            Expr::sub(Expr::bv(0, result_w), lo_e.clone()),
                        ),
                        Expr::lshr(x, lo_e),
                    );
                    let masked =
                        Expr::bvand(shifted, Expr::bv(mask, result_w));
                    let expr = if result_w > *width {
                        Expr::Extract(Box::new(masked), width - 1, 0)
                    } else {
                        masked
                    };
                    Ok((expr, ctx.or(Some((false, *width)))))
                }
                PropExpr::PastEnabled(inner, n, en) => {
                    // Value at the selected enabled tick;
                    // the default (no selection: undecided
                    // attempt) is an arbitrary placeholder
                    // the decided pair's definedness gate
                    // excludes from both verdicts.
                    let sel = Prop::past_enabled_selection(
                        en, *n, ts, t, depth,
                    )?;
                    if sel.is_empty() {
                        return compile_arith(inner, ts, t, ctx, depth);
                    }
                    let mut acc: Option<(Expr, Option<(bool, u32)>)> =
                        None;
                    for (k, sel_k) in sel.into_iter().enumerate() {
                        let (value, c) =
                            compile_arith(inner, ts, k, ctx, depth)?;
                        acc = Some(match acc {
                            None => {
                                let default = match value.sort() {
                                    Sort::Bool => Expr::Bool(false),
                                    Sort::Int => Expr::int(0),
                                    Sort::Bv(w) => Expr::bv(0, w),
                                    Sort::Data(name) => {
                                        return Err(format!(
                                            "$past on datatype `{name}` operand (named refusal; property leaves are scalar)"
                                        ))
                                    }
                                };
                                (
                                    Expr::ite(sel_k, value, default),
                                    c,
                                )
                            }
                            Some((prev, pc)) => (
                                Expr::ite(sel_k, value, prev),
                                pc,
                            ),
                        });
                    }
                    Ok(acc.unwrap())
                }
                PropExpr::Past(inner, n) => {
                    let back = t.checked_sub(*n as usize).ok_or_else(|| {
                        format!(
                            "$past(expr, {n}) at attempt cycle {t} has no history (named refusal)"
                        )
                    })?;
                    compile_arith(inner, ts, back, ctx, depth)
                }
                PropExpr::Concat(v) => {
                    if v.is_empty() {
                        return Err(
                            "empty concatenation {} (named refusal)".to_string()
                        );
                    }
                    // Operand width at the binding: leaf
                    // sort width, else the static width
                    // algebra (max for arithmetic/bitwise,
                    // lhs for shifts). An unsized constant
                    // operand refuses by name (IEEE).
                    fn bound_width(
                        e: &PropExpr,
                        ts: &TransitionSystem,
                    ) -> Result<u32, String> {
                        if let Some(w) = e.static_width() {
                            return Ok(w);
                        }
                        match e {
                            PropExpr::Leaf(name) => {
                                let leaf = ts.leaves.get(name).ok_or_else(|| {
                                    format!(
                                        "property leaf `{name}` is not in the census"
                                    )
                                })?;
                                match leaf.sort() {
                                    Sort::Bool => Ok(1),
                                    Sort::Bv(w) => Ok(w),
                                                                        Sort::Int => Err(format!(
                                        "concatenation operand leaf `{name}` is Int-sorted and has no width (named refusal; concat needs Bool/BV leaves)"
                                    )),
                                    Sort::Data(dt) => Err(format!(
                                        "concatenation operand leaf `{name}` is datatype `{dt}`-sorted (named refusal; concat needs Bool/BV leaves)"
                                    )),
                                }
                            }
                            PropExpr::Const(_) => Err(
                                "unsized constant operand in concatenation {..} (IEEE requires sized operands; spell a sized literal; named refusal)"
                                    .to_string(),
                            ),
                            PropExpr::Neg(x)
                            | PropExpr::BitNot(x)
                            | PropExpr::Past(x, _)
                            | PropExpr::PastEnabled(x, ..) => {
                                bound_width(x, ts)
                            }
                            PropExpr::Ternary(_, a, b) => {
                                match (bound_width(a, ts), bound_width(b, ts)) {
                                    (Ok(x), Ok(y)) => Ok(x.max(y)),
                                    (Ok(x), Err(_))
                                        if sv_const_fold(b).is_some() =>
                                    {
                                        Ok(x)
                                    }
                                    (Err(_), Ok(y))
                                        if sv_const_fold(a).is_some() =>
                                    {
                                        Ok(y)
                                    }
                                    (Err(e), _) => Err(e),
                                    (_, Err(e)) => Err(e),
                                }
                            }
                            PropExpr::Bin(op, a, b) => match *op {
                                "<<" | ">>" | ">>>" => bound_width(a, ts),
                                _ => match (bound_width(a, ts), bound_width(b, ts)) {
                                    (Ok(x), Ok(y)) => Ok(x.max(y)),
                                    (Ok(x), Err(_))
                                        if sv_const_fold(b).is_some() =>
                                    {
                                        Ok(x)
                                    }
                                    (Err(_), Ok(y))
                                        if sv_const_fold(a).is_some() =>
                                    {
                                        Ok(y)
                                    }
                                    (Err(e), _) => Err(e),
                                    (_, Err(e)) => Err(e),
                                },
                            },
                            PropExpr::Concat(inner)
                            | PropExpr::StreamConcat(_, _, inner) => {
                                let mut total = 0u32;
                                for operand in inner {
                                    total += bound_width(operand, ts)?;
                                }
                                Ok(total)
                            }
                            other => other.static_width().ok_or_else(|| {
                                "concatenation operand has no known width (named refusal)"
                                    .to_string()
                            }),
                        }
                    }
                    let mut acc: Option<Expr> = None;
                    let mut total = 0u32;
                    for operand in v {
                        let w = bound_width(operand, ts)?;
                        if w == 0 || total + w > 128 {
                            return Err(format!(
                                "concatenation width {} exceeds 128 (named refusal)",
                                total + w
                            ));
                        }
                        let (expr, _) = compile_arith(
                            operand,
                            ts,
                            t,
                            Some((false, w)),
                            depth,
                        )?;
                        let expr = bool_to_bv(expr);
                        let expr = match expr.sort() {
                            Sort::Bv(xw) if xw > w => {
                                Expr::Extract(Box::new(expr), w - 1, 0)
                            }
                            Sort::Bv(xw) if xw < w => expr.zext(w),
                            Sort::Bv(_) => expr,
                            _ => {
                                return Err(
                                    "concatenation operand is Int-sorted and has no width (named refusal; concat needs Bool/BV leaves)"
                                        .to_string(),
                                )
                            }
                        };
                        total += w;
                        acc = Some(match acc {
                            None => expr,
                            Some(prev) => {
                                Expr::Concat(Box::new(prev), Box::new(expr))
                            }
                        });
                    }
                    Ok((acc.expect("non-empty"), ctx.or(Some((false, total)))))
                }
                PropExpr::StreamConcat(reverse, slice, v) => {
                    if *slice == 0 || *slice > 128 {
                        return Err(format!(
                            "streaming concatenation slice size {slice} outside 1..=128 (named refusal)"
                        ));
                    }
                    let (expr, _) = compile_arith(
                        &PropExpr::Concat(v.clone()),
                        ts,
                        t,
                        None,
                        depth,
                    )?;
                    let total = match expr.sort() {
                        Sort::Bv(w) => w,
                        _ => {
                            return Err(
                                "streaming concatenation operand is Int-sorted and has no width (named refusal; streaming needs Bool/BV leaves)"
                                    .to_string(),
                            )
                        }
                    };
                    if !*reverse {
                        return Ok((expr, ctx.or(Some((false, total)))));
                    }
                    // Reverse slice-block order: blocks
                    // sliced from the right, low block
                    // first in the result (IEEE).
                    let mut acc: Option<Expr> = None;
                    let mut lo = 0u32;
                    while lo < total {
                        let w = (*slice).min(total - lo);
                        let block = Expr::Extract(
                            Box::new(expr.clone()),
                            lo + w - 1,
                            lo,
                        );
                        acc = Some(match acc {
                            None => block,
                            Some(prev) => Expr::Concat(
                                Box::new(prev),
                                Box::new(block),
                            ),
                        });
                        lo += w;
                    }
                    Ok((
                        acc.expect("non-empty stream"),
                        ctx.or(Some((false, total))),
                    ))
                }
                PropExpr::Bin(op, a, b) => {
                    let (x, cx) = compile_arith(a, ts, t, ctx, depth)?;
                    let (y, cy) = compile_arith(b, ts, t, ctx, depth)?;
                    // IEEE signedness: signed only when
                    // every operand is signed; a known
                    // unsigned operand makes the whole
                    // expression unsigned (zero-extension).
                    // Unknown signedness (mathematical
                    // spec forms) is neutral.
                    let signed = [cx, cy, ctx]
                        .iter()
                        .filter_map(|c| c.map(|(s, _)| s))
                        .all(|x| x)
                        && [cx, cy, ctx]
                            .iter()
                            .any(|c| c.map(|(s, _)| s).unwrap_or(false));
                    let bitwise = matches!(*op, "&" | "|" | "^");
                    let shift = matches!(*op, "<<" | ">>" | ">>>");
                    let (x, y) = if bitwise {
                        (bool_to_bv(x), bool_to_bv(y))
                    } else {
                        (x, y)
                    };
                    let x = adjust_sized(x, a, &y);
                    let y = adjust_sized(y, b, &x);
                    if x.sort() == Sort::Bool || y.sort() == Sort::Bool {
                        return Err(
                            "bool leaf in property arithmetic (named refusal)".to_string()
                        );
                    }
                    // Mixed Int/BV: a constant side folds
                    // to Int (occ + 1); a BV leaf mixed
                    // with an Int leaf refuses by name
                    // instead of a sort-mismatch panic.
                    let (x, y) = match (x.sort(), y.sort()) {
                        (Sort::Int, Sort::Bv(_)) => {
                            match sv_const_fold(b) {
                                Some(v) => (x, Expr::int(v)),
                                None => {
                                    return Err(
                                        "mixed Int-sorted and BV operands in property arithmetic (named refusal; Int leaves keep mathematical arithmetic)"
                                            .to_string(),
                                    )
                                }
                            }
                        }
                        (Sort::Bv(_), Sort::Int) => {
                            match sv_const_fold(a) {
                                Some(v) => (Expr::int(v), y),
                                None => {
                                    return Err(
                                        "mixed BV and Int-sorted operands in property arithmetic (named refusal; Int leaves keep mathematical arithmetic)"
                                            .to_string(),
                                    )
                                }
                            }
                        }
                        _ => (x, y),
                    };
                    // Widen both operands to the context
                    // width: at a binding the comparison
                    // context is the IEEE sizing width
                    // (bind_leaf_widths Typed), so results
                    // truncate there; unbound mathematical
                    // forms widen to 128.
                    let (x, y) = match (x.sort(), y.sort()) {
                        (Sort::Bv(wx), Sort::Bv(wy)) => {
                            let target = ctx
                                .map(|(_, w)| w)
                                .unwrap_or(128)
                                .max(wx)
                                .max(wy);
                            let widen = |e: Expr,
                                         w: u32,
                                         signed: bool| {
                                if w < target {
                                    if signed {
                                        e.sext(target)
                                    } else {
                                        e.zext(target)
                                    }
                                } else {
                                    e
                                }
                            };
                            (
                                widen(
                                    x,
                                    wx,
                                    cx.map(|(s, _)| s).unwrap_or(false),
                                ),
                                widen(
                                    y,
                                    wy,
                                    cy.map(|(s, _)| s).unwrap_or(false),
                                ),
                            )
                        }
                        _ => (x, y),
                    };
                    if (bitwise || shift)
                        && (x.sort() == Sort::Int || y.sort() == Sort::Int)
                    {
                        return Err(format!(
                            "bitwise/shift `{op}` on an Int-sorted leaf has no width (named refusal; bit operations need Bool/BV leaves)"
                        ));
                    }
                    let expr = match *op {
                        "+" => Expr::add(x, y),
                        "-" => Expr::sub(x, y),
                        "*" => Expr::mul(x, y),
                        "/" => Expr::div_trunc(x, y, signed),
                        "%" => Expr::rem_trunc(x, y, signed),
                        "&" => Expr::bvand(x, y),
                        "|" => Expr::bvor(x, y),
                        "^" => Expr::bvxor(x, y),
                        "<<" => Expr::shl(x, y),
                        ">>" => Expr::lshr(x, y),
                        ">>>" => {
                            // Shift signedness is the left
                            // operand's alone.
                            if cx.map(|(s, _)| s).unwrap_or(false)
                                || (cx.is_none()
                                    && ctx.map(|(s, _)| s).unwrap_or(false))
                            {
                                Expr::ashr(x, y)
                            } else {
                                Expr::lshr(x, y)
                            }
                        }
                        _ => unreachable!(),
                    };
                    Ok((expr, ctx.or(cx).or(cy)))
                }
            }
        }
        Ok(match self {
            Prop::Leaf { name, op, value } => leaf_expr(name, op, *value, t),
            Prop::ArithCmp { lhs, op, rhs } => {
                let (x, cx) = compile_arith(lhs, ts, t, None, depth)?;
                let (y, cy) = compile_arith(rhs, ts, t, None, depth)?;
                // Signed sized literal sign-extends to the
                // sibling width (see adjust_sized).
                let x = if let PropExpr::SizedConst(v, w, true) = lhs {
                    match y.sort() {
                        crate::smt::Sort::Bv(sw) if sw > *w => {
                            Expr::bv(*v as u128, sw)
                        }
                        _ => x,
                    }
                } else {
                    x
                };
                let y = if let PropExpr::SizedConst(v, w, true) = rhs {
                    match x.sort() {
                        crate::smt::Sort::Bv(sw) if sw > *w => {
                            Expr::bv(*v as u128, sw)
                        }
                        _ => y,
                    }
                } else {
                    y
                };
                let signed = [cx, cy]
                    .iter()
                    .filter_map(|c| c.map(|(s, _)| s))
                    .all(|x| x)
                    && [cx, cy]
                        .iter()
                        .any(|c| c.map(|(s, _)| s).unwrap_or(false));
                // Bool leaves compare as booleans only under
                // ==/!= against a constant.
                if x.sort() == crate::smt::Sort::Bool
                    || y.sort() == crate::smt::Sort::Bool
                {
                    return Err(
                        "bool leaf in arithmetic comparison (named refusal)".to_string()
                    );
                }
                match *op {
                    "==" => Expr::eq(x, y),
                    "!=" => Expr::eq(x, y).not(),
                    "<" => {
                        if signed {
                            Expr::slt(x, y)
                        } else {
                            Expr::ult(x, y)
                        }
                    }
                    "<=" => {
                        if signed {
                            Expr::sle(x, y)
                        } else {
                            Expr::ule(x, y)
                        }
                    }
                    ">" => {
                        if signed {
                            Expr::sgt(x, y)
                        } else {
                            Expr::ugt(x, y)
                        }
                    }
                    ">=" => {
                        if signed {
                            Expr::sge(x, y)
                        } else {
                            Expr::uge(x, y)
                        }
                    }
                    _ => unreachable!(),
                }
            }
            Prop::Not(p) => p.compile_inner(ts, t, depth)?.not(),
            Prop::And(v) => Expr::and(
                v.iter()
                    .map(|p| p.compile_inner(ts, t, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Or(v) => Expr::or(
                v.iter()
                    .map(|p| p.compile_inner(ts, t, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Next(p) | Prop::Delay(_, p) | Prop::DelayRange(_, _, p) => {
                if p.admits_empty() {
                    return Err(
                        "delay of an empty-match sequence (named refusal; spell the empty branch inside a ## concatenation, e.g. ##1 seq[*0:hi])"
                            .into(),
                    );
                }
                match self {
                    Prop::Next(p) => p.compile_inner(ts, t + 1, depth)?,
                    Prop::Delay(n, p) => {
                        p.compile_inner(ts, t + *n as usize, depth)?
                    }
                    Prop::DelayRange(m, n, p) => Expr::or(
                        (*m..=*n)
                            .map(|k| p.compile_inner(ts, t + k as usize, depth))
                            .collect::<Result<_, _>>()?,
                    ),
                    _ => unreachable!(),
                }
            }
            Prop::Eventually(n, p) => {
                Prop::DelayRange(0, *n, p.clone()).compile_inner(ts, t, depth)?
            }
            Prop::Until(a, b, n) => {
                // exists k<=n: b@t+k and a on [t, t+k)
                let mut terms = Vec::new();
                for k in 0..=*n {
                    let mut conj = vec![b.compile_inner(ts, t + k as usize, depth)?];
                    for j in 0..k {
                        conj.push(a.compile_inner(ts, t + j as usize, depth)?);
                    }
                    terms.push(Expr::and(conj));
                }
                Expr::or(terms)
            }
            Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
                let shift = if matches!(self, Prop::NonOverlap(..)) {
                    1
                } else {
                    0
                };
                if a.is_sequence_form() {
                    if a.admits_empty() {
                        return Err(
                            "implication antecedent admits the empty match (named refusal; IEEE 1800 antecedent sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                                .into(),
                        );
                    }
                    let w = a.window().ok_or_else(|| {
                        "sequence implication antecedent is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite SMT window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                            .to_string()
                    })?;
                    if w > 128 {
                        return Err(format!(
                            "sequence implication antecedent window {w} exceeds the named expansion cap 128 (refused by name)"
                        ));
                    }
                    // Consequent at each antecedent match end.
                    let mut terms = Vec::new();
                    for o in 0..=w {
                        terms.push(Expr::implies(
                            a.compile_match_end(ts, t, o, depth)?,
                            b.compile_inner(ts, t + o as usize + shift, depth)?,
                        ));
                    }
                    Expr::and(terms)
                } else {
                    Expr::implies(
                        a.compile_inner(ts, t, depth)?,
                        b.compile_inner(ts, t + shift, depth)?,
                    )
                }
            }
            Prop::FollowedBy(overlap, a, b) => {
                let op = if *overlap { "#-#" } else { "#=#" };
                let shift = if *overlap { 0 } else { 1 };
                if a.admits_empty() {
                    return Err(format!(
                        "followed-by {op} sequence admits the empty match (named refusal; IEEE 1800 followed-by sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                    ));
                }
                let w = a.window().ok_or_else(|| {
                    format!(
                        "followed-by {op} sequence is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite SMT window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                    )
                })?;
                if w > 128 {
                    return Err(format!(
                        "followed-by {op} sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                // Some match end with p holding there.
                let mut terms = Vec::new();
                for o in 0..=w {
                    terms.push(Expr::and(vec![
                        a.compile_match_end(ts, t, o, depth)?,
                        b.compile_inner(ts, t + o as usize + shift, depth)?,
                    ]));
                }
                Expr::or(terms)
            }
            Prop::Implies(a, b) => Expr::implies(
                a.compile_inner(ts, t, depth)?,
                b.compile_inner(ts, t, depth)?,
            ),
            Prop::Iff(a, b) => Expr::and(vec![
                Expr::implies(
                    a.compile_inner(ts, t, depth)?,
                    b.compile_inner(ts, t, depth)?,
                ),
                Expr::implies(
                    b.compile_inner(ts, t, depth)?,
                    a.compile_inner(ts, t, depth)?,
                ),
            ]),
            Prop::If(c, p, q) => Expr::ite(
                c.compile_inner(ts, t, depth)?,
                p.compile_inner(ts, t, depth)?,
                match q {
                    Some(q) => q.compile_inner(ts, t, depth)?,
                    None => Expr::Bool(true),
                },
            ),
            Prop::Case(e, items, default) => {
                let mut out = match default {
                    Some(q) => q.compile_inner(ts, t, depth)?,
                    None => Expr::Bool(true),
                };
                for (values, p) in items.iter().rev() {
                    let cond = Expr::or(
                        values
                            .iter()
                            .map(|v| {
                                Prop::ArithCmp {
                                    lhs: e.clone(),
                                    op: "==",
                                    rhs: v.clone(),
                                }
                                .compile_inner(ts, t, depth)
                            })
                            .collect::<Result<_, _>>()?,
                    );
                    out = Expr::ite(
                        cond,
                        p.compile_inner(ts, t, depth)?,
                        out,
                    );
                }
                out
            }
            Prop::NextTime(n, _, p) => {
                p.compile_inner(ts, t + *n as usize, depth)?
            }
            Prop::DisableIf(..) => {
                // Routed through compile_decided above;
                // unreachable in practice.
                unreachable!("disable iff compiles via compile_decided")
            }
            Prop::Abort(..) => {
                unreachable!("abort operators compile via compile_decided")
            }
            Prop::SeqStrength(_, seq) => seq.compile_inner(ts, t, depth)?,
            Prop::RangedAlways(m, n, _, p) => match n {
                Some(n) => Expr::and(
                    (*m..=*n)
                        .map(|k| p.compile_inner(ts, t + k as usize, depth))
                        .collect::<Result<_, _>>()?,
                ),
                None => {
                    return Err(
                        "liveness property (always [m:$]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                            .to_string(),
                    )
                }
            },
            Prop::RangedEventually(m, n, _, p) => match n {
                Some(n) => Expr::or(
                    (*m..=*n)
                        .map(|k| p.compile_inner(ts, t + k as usize, depth))
                        .collect::<Result<_, _>>()?,
                ),
                None => {
                    return Err(
                        "liveness property (s_eventually [m:$]) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                            .to_string(),
                    )
                }
            },
                        Prop::PastEnabled(..) => {
                // Routed through compile_decided above;
                // kept exact if reached directly.
                let (_, false_e) =
                    self.compile_decided(ts, t, t, depth)?;
                false_e.not()
            }
            Prop::Past(p) => {
                if p.admits_empty() {
                    return Err(
                        "$past of an empty-match sequence (named refusal)"
                            .into(),
                    );
                }
                if t == 0 {
                    return Err("$past at attempt cycle 0 has no history".into());
                }
                p.compile_inner(ts, t - 1, depth)?
            }
            Prop::SysFn(kind, e) => {
                if *kind == SysFn::IsUnknown {
                    // Constant-false (below) without
                    // compiling the operand, so an
                    // Int-sorted operand stays exact; an
                    // unknown leaf still refuses by name.
                    let mut leaves = BTreeSet::new();
                    e.leaves(&mut leaves);
                    for name in &leaves {
                        if !ts.leaves.contains_key(name) {
                            return Err(format!(
                                "property leaf `{name}` is not in the census"
                            ));
                        }
                    }
                    return Ok(Expr::Bool(false));
                }
                let (cur, _) = compile_arith(e, ts, t, None, depth)?;
                let lsb = |e: &Expr| -> Expr {
                    match e.sort() {
                        crate::smt::Sort::Bool => e.clone(),
                        crate::smt::Sort::Bv(_) => Expr::eq(
                            Expr::Extract(Box::new(e.clone()), 0, 0),
                            Expr::bv(1, 1),
                        ),
                        // Int leaves are nonnegative count
                        // projections; Euclidean mod 2 is the LSB.
                                                crate::smt::Sort::Int => {
                            Expr::eq(Expr::urem(e.clone(), Expr::int(2)), Expr::int(1))
                        }
                        crate::smt::Sort::Data(name) => {
                            panic!("system function on datatype `{name}` operand (named refusal; bit functions need a Bool/BV operand)")
                        }
                    }
                };
                match kind {
                    // 2-state SMT sorts have no X/Z:
                    // constant false (named boundary).
                    SysFn::IsUnknown => Expr::Bool(false),
                    SysFn::OneHot | SysFn::OneHot0 => match cur.sort() {
                        crate::smt::Sort::Bool => {
                            if *kind == SysFn::OneHot {
                                cur
                            } else {
                                Expr::Bool(true)
                            }
                        }
                        crate::smt::Sort::Bv(w) => {
                            let cleared = Expr::eq(
                                Expr::bvand(
                                    cur.clone(),
                                    Expr::sub(cur.clone(), Expr::bv(1, w)),
                                ),
                                Expr::bv(0, w),
                            );
                            if *kind == SysFn::OneHot {
                                Expr::and(vec![
                                    Expr::eq(cur, Expr::bv(0, w)).not(),
                                    cleared,
                                ])
                            } else {
                                cleared
                            }
                        }
                        crate::smt::Sort::Int => {
                            return Err(format!(
                                "{} on an Int-sorted operand has no width (named refusal; bit functions need a Bool/BV operand)",
                                                                kind.name()
                            ))
                        }
                        crate::smt::Sort::Data(name) => {
                            return Err(format!(
                                "{} on datatype `{name}` operand (named refusal; bit functions need a Bool/BV operand)",
                                kind.name()
                            ))
                        }
                    },
                    SysFn::Rose | SysFn::Fell | SysFn::Stable | SysFn::Changed => {
                        if t == 0 {
                            return Err(format!(
                                "{} at attempt cycle 0 has no history",
                                kind.name()
                            ));
                        }
                        let (prev, _) = compile_arith(e, ts, t - 1, None, depth)?;
                        match kind {
                            SysFn::Rose => {
                                Expr::and(vec![lsb(&cur), lsb(&prev).not()])
                            }
                            SysFn::Fell => {
                                Expr::and(vec![lsb(&cur).not(), lsb(&prev)])
                            }
                            SysFn::Stable => Expr::eq(cur, prev),
                            SysFn::Changed => Expr::eq(cur, prev).not(),
                            _ => unreachable!(),
                        }
                    }
                }
            }
            Prop::StrongEventually(_)
            | Prop::StrongAlways(_)
            | Prop::StrongUntil(..)
            | Prop::WeakUntil(..)
            | Prop::UntilWith(..)
            | Prop::StrongUntilWith(..) => {
                return Err(
                    "liveness property (s_eventually/s_always/s_until/weak_until/until_with/s_until_with) has no finite monitor/SMT window (refused by name; discharge by ranking function in crate::ltl, Büchi product in crate::buchi for the LTL forms, or native SVA emission to an external formal tool)"
                        .to_string(),
                )
            }
            Prop::GotoUnbounded(..)
            | Prop::GotoRange(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::NonConsecutiveUnbounded(..) => {
                if let Some(e) = self.breadth_error() {
                    return Err(e);
                }
                return Err(
                    "unbounded goto [->n] / occurrence-range [->lo:hi]/[=lo:hi] / unbounded non-consecutive [=n]/[=n:$] is liveness with no finite monitor/SMT window (refused by name; discharge by ranking function prove_goto_ranked/prove_nonconsecutive_ranked in crate::ltl or native SVA emission to an external formal tool; cycle-bounded form spells [->n within bound])"
                        .to_string(),
                );
            }
            Prop::Repeat(_, _, None) | Prop::Concat(_, _, None, _) => {
                if let Some(e) = self.breadth_error() {
                    return Err(e);
                }
                return Err(
                    "liveness sequence (unbounded repetition [*m:$]/[*]/[+] or unbounded delay ##[*]/##[+]/##[m:$]) has no finite monitor/SMT window (refused by name; native SVA emission to an external formal tool, or ranking discharge for the eventually-shaped forms in crate::ltl)"
                        .to_string(),
                );
            }
            Prop::Goto(..)
            | Prop::NonConsecutive(..)
            | Prop::Repeat(..)
            | Prop::SeqAnd(..)
            | Prop::SeqOr(..)
            | Prop::Concat(..)
            | Prop::Intersect(..)
            | Prop::Throughout(..)
            | Prop::Within(..)
            | Prop::FirstMatch(_) => {
                if let Some(e) = self.breadth_error() {
                    return Err(e);
                }
                let w = self.window().ok_or_else(|| {
                    "sequence is liveness (unbounded repetition/delay/goto/non-consecutive operand) with no finite monitor/SMT window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                        .to_string()
                })?;
                if w > 128 {
                    return Err(format!(
                        "sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let mut terms: Vec<Expr> = (0..=w)
                    .map(|o| self.compile_match_end(ts, t, o, depth))
                    .collect::<Result<_, _>>()?;
                if self.admits_empty() {
                    terms.push(Expr::Bool(true));
                }
                Expr::or(terms)
            }
            Prop::Triggered(seq) => {
                if self.contains_past_enabled() {
                    // Match-end single expressions cannot
                    // represent an undecided operand; the
                    // decided pair is exact.
                    let (_, false_e) =
                        self.compile_decided(ts, t, t, depth)?;
                    return Ok(false_e.not());
                }
                if let Some(e) = self.breadth_error() {
                    return Err(e);
                }
                let w = seq.window().unwrap() as usize;
                if w > 128 {
                    return Err(format!(
                        ".triggered sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                if t < w {
                    return Err(format!(
                        ".triggered at attempt cycle {t} before sequence window {w} has pre-trace match starts (named refusal; attempts start at cycle {w})"
                    ));
                }
                Expr::or(
                    (0..=w)
                        .map(|k| seq.compile_match_end(ts, t - k, k as u32, depth))
                        .collect::<Result<_, _>>()?,
                )
            }
            Prop::Clocked(ev, p) if ev.is_single_tick() => {
                p.compile_inner(ts, t, depth)?
            }
            Prop::Clocked(_, _) | Prop::Matched(_) | Prop::InChecker(_, _) => {
                return Err(format!(
                    "SMT compilation: {}",
                    self.native_only_error().unwrap()
                ));
            }
            Prop::Always(p) => {
                let w = p.window().unwrap_or(0) as usize;
                if depth <= w {
                    return Err("always: unroll depth within property window".into());
                }
                Expr::and(
                    (t..depth - w)
                        .map(|tt| p.compile_inner(ts, tt, depth))
                        .collect::<Result<_, _>>()?,
                )
            }
        })
    }
}

/// Parse a property from a syn expression (attribute tokens).
pub fn parse_prop(e: &syn::Expr) -> Result<Prop, String> {
    parse_prop_guarded(e, &SpecRegistry::default())
}

/// Parse a property with Tier 1 `#[spec]` predicate helpers
/// visible: spec calls expand by parameter substitution
/// before property parsing, with the same recursion/depth
/// refusals as contract lowering.
pub fn parse_prop_with_specs(
    e: &syn::Expr,
    specs: &SpecRegistry,
) -> Result<Prop, String> {
    parse_prop_guarded(e, specs)
}

fn parse_prop_guarded(e: &syn::Expr, specs: &SpecRegistry) -> Result<Prop, String> {
    let guards = collect_prop_guards(e, specs, &mut Vec::new());
    parse_prop_inner(e, specs, &mut Vec::new(), &guards)
}

fn parse_prop_inner(
    e: &syn::Expr,
    specs: &SpecRegistry,
    spec_stack: &mut Vec<String>,
    guards: &[PropExpr],
) -> Result<Prop, String> {
    match e {
        // Bool literal (also the constant-folded form of a
        // bound-variable comparison after quantification
        // unrolling): empty conjunction/disjunction.
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Bool(b) => Ok(if b.value {
                Prop::And(vec![])
            } else {
                Prop::Or(vec![])
            }),
            _ => Err("literal in property".into()),
        },
        syn::Expr::Paren(p) => parse_prop_inner(&p.expr, specs, spec_stack, guards),
        syn::Expr::Group(g) => parse_prop_inner(&g.expr, specs, spec_stack, guards),
        syn::Expr::Path(p) => {
            let id = p.path.segments.last().unwrap().ident.to_string();
            Ok(Prop::leaf(&id))
        }
        syn::Expr::Field(f)
            if matches!(&f.member, syn::Member::Named(id)
                if id.to_string() == "triggered" || id.to_string() == "matched")
                && matches!(&*f.base, syn::Expr::Call(_) | syn::Expr::Paren(_)) =>
        {
            // seq-expr.triggered / .matched on the
            // combinator surface (call/paren base; a bare
            // `name.triggered` stays a field leaf path,
            // use triggered(name) there). .matched is
            // multi-clock authoring (native-SVA only).
            let member = match &f.member {
                syn::Member::Named(id) => id.to_string(),
                _ => unreachable!(),
            };
            let seq = parse_prop_inner(&f.base, specs, spec_stack, guards)?;
            let prop = if member == "matched" {
                Prop::Matched(Box::new(seq))
            } else {
                Prop::Triggered(Box::new(seq))
            };
            match prop.breadth_error() {
                Some(e) => Err(e),
                None => Ok(prop),
            }
        }
        syn::Expr::Field(_) | syn::Expr::Index(_) => {
            // self.count / count.valid / req[0].valid style
            // leaf names: join path (Tier 2 family leaves;
            // the index is a literal after quantification
            // unrolling).
            fn path_of(e: &syn::Expr) -> Option<String> {
                match e {
                    syn::Expr::Path(p) => {
                        Some(p.path.segments.last().unwrap().ident.to_string())
                    }
                    syn::Expr::Field(f) => {
                        let base = path_of(&f.base)?;
                        if let syn::Member::Named(id) = &f.member {
                            Some(format!("{base}.{}", id))
                        } else {
                            None
                        }
                    }
                    syn::Expr::Index(ix) => {
                        let base = path_of(&ix.expr)?;
                        let k = const_int(&ix.index).ok()?;
                        Some(format!("{base}[{k}]"))
                    }
                    syn::Expr::Paren(p) => path_of(&p.expr),
                    _ => None,
                }
            }
            let name = path_of(e).ok_or("leaf path form")?;
            let name = name.strip_prefix("self.").unwrap_or(&name).to_string();
            Ok(Prop::leaf(&name))
        }
        syn::Expr::MethodCall(mc) => {
            // seq.triggered / seq.matched (IEEE 1800
            // 16.13.6); .matched is multi-clock authoring
            // (native-SVA only).
            match mc.method.to_string().as_str() {
                "triggered" | "matched" if mc.args.is_empty() => {
                    let seq =
                        parse_prop_inner(&mc.receiver, specs, spec_stack, guards)?;
                    let prop = if mc.method.to_string() == "matched" {
                        Prop::Matched(Box::new(seq))
                    } else {
                        Prop::Triggered(Box::new(seq))
                    };
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                other => Err(format!(
                    "method `.{other}` in property outside fragment (named refusal)"
                )),
            }
        }
        syn::Expr::Unary(u) => {
            let inner = parse_prop_inner(&u.expr, specs, spec_stack, guards)?;
            match u.op {
                syn::UnOp::Not(_) => Ok(Prop::Not(Box::new(inner))),
                _ => Err("unary op in property".into()),
            }
        }
        syn::Expr::Binary(b) => {
            use syn::BinOp::*;
            match b.op {
                And(_) => Ok(Prop::And(vec![parse_prop_inner(&b.left, specs, spec_stack, guards)?, parse_prop_inner(&b.right, specs, spec_stack, guards)?])),
                Or(_) => Ok(Prop::Or(vec![parse_prop_inner(&b.left, specs, spec_stack, guards)?, parse_prop_inner(&b.right, specs, spec_stack, guards)?])),
                Eq(_) | Ne(_) | Lt(_) | Le(_) | Gt(_) | Ge(_) => {
                    // Constant comparison (bound variable
                    // substituted by a literal): fold.
                    if let (Ok(l), Ok(r)) =
                        (const_int(&b.left), const_int(&b.right))
                    {
                        let v = match b.op {
                            Eq(_) => l == r,
                            Ne(_) => l != r,
                            Lt(_) => l < r,
                            Le(_) => l <= r,
                            Gt(_) => l > r,
                            _ => l >= r,
                        };
                        return Ok(if v {
                            Prop::And(vec![])
                        } else {
                            Prop::Or(vec![])
                        });
                    }
                    let op = match b.op {
                        Eq(_) => "==",
                        Ne(_) => "!=",
                        Lt(_) => "<",
                        Le(_) => "<=",
                        Gt(_) => ">",
                        _ => ">=",
                    };
                    // Arithmetic comparison (Tier 2): value
                    // specs, ghost/state leaf arithmetic, and
                    // guarded division on either side. The
                    // leaf-vs-const form keeps its existing
                    // AST node.
                    let lhs = parse_prop_expr(&b.left, specs, spec_stack, guards)?;
                    let rhs = parse_prop_expr(&b.right, specs, spec_stack, guards)?;
                    match (&lhs, &rhs) {
                        (PropExpr::Leaf(name), PropExpr::Const(value)) => {
                            Ok(Prop::cmp(name, op, *value))
                        }
                        _ => Ok(Prop::ArithCmp { lhs, op, rhs }),
                    }
                }
                Div(_) | Rem(_) => Err(
                    "unguarded division in property predicate: division is admitted only inside an arithmetic comparison with a const divisor or a syntactic nonzero guard (d != 0 && x / d == q), or in a contract/spec predicate with a named guard obligation (named refusal)"
                        .to_string(),
                ),
                Add(_) | Sub(_) | Mul(_) | BitAnd(_) | BitOr(_)
                | BitXor(_) | Shl(_) | Shr(_) => {
                    // Bare arithmetic/bitwise/shift
                    // expression as a boolean: nonzero,
                    // self-determined SV reading (the
                    // 1-bit zero keeps the expression at
                    // its own width at a binding).
                    let lhs = parse_prop_expr(e, specs, spec_stack, guards)?;
                    Ok(Prop::ArithCmp {
                        lhs,
                        op: "!=",
                        rhs: PropExpr::SizedConst(0, 1, false),
                    })
                }
                _other => Err("binary op in property".to_string()),
            }
        }
        syn::Expr::Call(c) => {
            let fname = match &*c.func {
                syn::Expr::Path(p) => {
                    p.path.segments.last().unwrap().ident.to_string()
                }
                _ => return Err("property combinator form".into()),
            };
            let args: Vec<&syn::Expr> = c.args.iter().collect();
            let mut prop_arg = |i: usize| -> Result<Box<Prop>, String> {
                Ok(Box::new(parse_prop_inner(
                    args.get(i).ok_or("combinator arity")?,
                    specs,
                    spec_stack,
                    guards,
                )?))
            };
            let int_arg = |i: usize| -> Result<u32, String> {
                Ok(const_int(args.get(i).ok_or("combinator arity")?)? as u32)
            };
            match fname.as_str() {
                "next" => Ok(Prop::Next(prop_arg(0)?)),
                "delay" => Ok(Prop::Delay(int_arg(0)?, prop_arg(1)?)),
                "delay_range" => {
                    Ok(Prop::DelayRange(int_arg(0)?, int_arg(1)?, prop_arg(2)?))
                }
                "eventually" => Ok(Prop::Eventually(int_arg(0)?, prop_arg(1)?)),
                "until" => Ok(Prop::Until(prop_arg(0)?, prop_arg(1)?, int_arg(2)?)),
                "overlap" => Ok(Prop::Overlap(prop_arg(0)?, prop_arg(1)?)),
                "nonoverlap" => Ok(Prop::NonOverlap(prop_arg(0)?, prop_arg(1)?)),
                "disable_if" => Ok(Prop::DisableIf(prop_arg(0)?, prop_arg(1)?)),
                "followed_by" | "followed_by_next" => {
                    let prop = Prop::FollowedBy(
                        fname == "followed_by",
                        prop_arg(0)?,
                        prop_arg(1)?,
                    );
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "accept_on" | "reject_on" | "sync_accept_on"
                | "sync_reject_on" => {
                    let kind = match fname.as_str() {
                        "accept_on" => AbortKind::AcceptOn,
                        "reject_on" => AbortKind::RejectOn,
                        "sync_accept_on" => AbortKind::SyncAcceptOn,
                        _ => AbortKind::SyncRejectOn,
                    };
                    let prop = Prop::Abort(kind, prop_arg(0)?, prop_arg(1)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "strong_seq" | "weak_seq" => {
                    let prop =
                        Prop::SeqStrength(fname == "strong_seq", prop_arg(0)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "ranged_always" | "ranged_eventually" => {
                    // ranged_always(m, n, strong, p) with
                    // strong a 0/1 literal; n = -1 spells
                    // the unbounded [m:$] range.
                    if args.len() != 4 {
                        return Err(format!(
                            "{fname}(m, n, strong, p) takes 4 arguments, got {} (named refusal)",
                            args.len()
                        ));
                    }
                    let m = const_int(args[0])?;
                    let n = const_int(args[1])?;
                    let strong = const_int(args[2])? != 0;
                    if m < 0 || n < -1 {
                        return Err(format!(
                            "{fname} range [{m}:{n}] is negative (named refusal; n = -1 spells [m:$])"
                        ));
                    }
                    let n = if n < 0 { None } else { Some(n as u32) };
                    let prop = if fname == "ranged_always" {
                        Prop::RangedAlways(m as u32, n, strong, prop_arg(3)?)
                    } else {
                        Prop::RangedEventually(m as u32, n, strong, prop_arg(3)?)
                    };
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "always" => Ok(Prop::Always(prop_arg(0)?)),
                "s_eventually" => Ok(Prop::StrongEventually(prop_arg(0)?)),
                "s_always" => Ok(Prop::StrongAlways(prop_arg(0)?)),
                "s_until" => Ok(Prop::StrongUntil(prop_arg(0)?, prop_arg(1)?)),
                "weak_until" => Ok(Prop::WeakUntil(prop_arg(0)?, prop_arg(1)?)),
                "until_with" => {
                    Ok(Prop::UntilWith(prop_arg(0)?, prop_arg(1)?))
                }
                "s_until_with" => {
                    Ok(Prop::StrongUntilWith(prop_arg(0)?, prop_arg(1)?))
                }
                "pnot" => Ok(Prop::Not(prop_arg(0)?)),
                "pand" => Ok(Prop::And(vec![
                    *prop_arg(0)?,
                    *prop_arg(1)?,
                ])),
                "por" => Ok(Prop::Or(vec![
                    *prop_arg(0)?,
                    *prop_arg(1)?,
                ])),
                "implies" => Ok(Prop::Implies(prop_arg(0)?, prop_arg(1)?)),
                "iff" => Ok(Prop::Iff(prop_arg(0)?, prop_arg(1)?)),
                "pif" => {
                    let prop = Prop::If(
                        prop_arg(0)?,
                        prop_arg(1)?,
                        if args.len() > 2 {
                            Some(prop_arg(2)?)
                        } else {
                            None
                        },
                    );
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "nexttime" | "s_nexttime" => {
                    // nexttime(p) = 1 tick; nexttime(n, p).
                    let (n, p) = if args.len() == 1 {
                        (1, prop_arg(0)?)
                    } else if args.len() == 2 {
                        let n = const_int(args[0])?;
                        if n < 0 {
                            return Err(format!(
                                "{fname} tick count {n} is negative (named refusal)"
                            ));
                        }
                        (n as u32, prop_arg(1)?)
                    } else {
                        return Err(format!(
                            "{fname}(p) / {fname}(n, p) takes 1 or 2 arguments, got {} (named refusal)",
                            args.len()
                        ));
                    };
                    Ok(Prop::NextTime(n, fname == "s_nexttime", p))
                }
                "rose" | "fell" | "stable" | "changed" | "onehot" | "onehot0"
                | "isunknown" => {
                    if args.len() != 1 {
                        return Err(format!(
                            "{fname}(expr) takes 1 argument, got {} (named refusal)",
                            args.len()
                        ));
                    }
                    // Leaf or arbitrary expression operand
                    // (self-determined width); temporal /
                    // boolean-operator forms refuse by name
                    // in the arithmetic parser.
                    let expr = match prop_leaf_path(args[0]) {
                        Some(leaf) => PropExpr::Leaf(leaf),
                        None => parse_prop_expr(
                            args[0],
                            specs,
                            spec_stack,
                            guards,
                        )
                        .map_err(|e| {
                            format!(
                                "{fname} argument is not an expression operand (named refusal; sampled-value functions take an expression, not a temporal property): {e}"
                            )
                        })?,
                    };
                    let kind = match fname.as_str() {
                        "rose" => SysFn::Rose,
                        "fell" => SysFn::Fell,
                        "stable" => SysFn::Stable,
                        "changed" => SysFn::Changed,
                        "onehot" => SysFn::OneHot,
                        "onehot0" => SysFn::OneHot0,
                        _ => SysFn::IsUnknown,
                    };
                    Ok(Prop::SysFn(kind, Box::new(expr)))
                }
                "goto_range" | "nonconsecutive_range" => {
                    let p = prop_arg(0)?;
                    let lo = int_arg(1)?;
                    let hi = int_arg(2)?;
                    let prop = if fname == "goto_range" {
                        Prop::GotoRange(p, lo, hi)
                    } else {
                        Prop::NonConsecutiveRange(p, lo, hi)
                    };
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "goto" | "goto_within" | "nonconsecutive" | "non_consecutive"
                | "nonconsecutive_within" => {
                    let p = prop_arg(0)?;
                    let count = int_arg(1)?;
                    let bound = int_arg(2)?;
                    let prop = if fname.starts_with("goto") {
                        Prop::Goto(p, count, bound)
                    } else {
                        Prop::NonConsecutive(p, count, bound)
                    };
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "goto_unbounded" => {
                    let prop = Prop::GotoUnbounded(prop_arg(0)?, int_arg(1)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "intersect" => {
                    let prop = Prop::Intersect(prop_arg(0)?, prop_arg(1)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "throughout" => {
                    let prop = Prop::Throughout(prop_arg(0)?, prop_arg(1)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "within" => {
                    let prop = Prop::Within(prop_arg(0)?, prop_arg(1)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "triggered" => {
                    if args.len() != 1 {
                        return Err(format!(
                            "triggered(seq) takes 1 argument, got {} (named refusal)",
                            args.len()
                        ));
                    }
                    let prop = Prop::Triggered(prop_arg(0)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "first_match" => {
                    let prop = Prop::FirstMatch(prop_arg(0)?);
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "repeat" | "repeat_range" | "repeat_unbounded"
                | "nonconsecutive_unbounded" | "nonconsecutive_at_least"
                | "seq_and" | "seq_or" | "concat" | "concat_range"
                | "concat_unbounded" | "delay_unbounded" => {
                    // Repetition completion (2026-12-27):
                    // repeat(p, n) = p[*n],
                    // repeat_range(p, lo, hi) = p[*lo:hi],
                    // repeat_unbounded(p, lo) = p[*lo:$]
                    // (lo 0 = [*], lo 1 = [+]),
                    // nonconsecutive_unbounded(p, n) =
                    // p[=n], nonconsecutive_at_least(p, n)
                    // = p[=n:$], seq_and/seq_or = sequence
                    // and/or, concat(a, delay, b) =
                    // a ##delay b, concat_range(a, lo, hi,
                    // b) = a ##[lo:hi] b,
                    // concat_unbounded(a, lo, b) =
                    // a ##[lo:$] b, delay_unbounded(lo, p)
                    // = ##[lo:$] p.
                    let prop = match fname.as_str() {
                        "repeat" => {
                            let n = int_arg(1)?;
                            Prop::Repeat(prop_arg(0)?, n, Some(n))
                        }
                        "repeat_range" => Prop::Repeat(
                            prop_arg(0)?,
                            int_arg(1)?,
                            Some(int_arg(2)?),
                        ),
                        "repeat_unbounded" => {
                            Prop::Repeat(prop_arg(0)?, int_arg(1)?, None)
                        }
                        "nonconsecutive_unbounded" => {
                            let n = int_arg(1)?;
                            Prop::NonConsecutiveUnbounded(
                                prop_arg(0)?,
                                n,
                                Some(n),
                            )
                        }
                        "nonconsecutive_at_least" => {
                            Prop::NonConsecutiveUnbounded(
                                prop_arg(0)?,
                                int_arg(1)?,
                                None,
                            )
                        }
                        "seq_and" => {
                            Prop::SeqAnd(prop_arg(0)?, prop_arg(1)?)
                        }
                        "seq_or" => Prop::SeqOr(prop_arg(0)?, prop_arg(1)?),
                        "concat" => {
                            let delay = int_arg(1)?;
                            Prop::Concat(
                                prop_arg(0)?,
                                delay,
                                Some(delay),
                                prop_arg(2)?,
                            )
                        }
                        "concat_range" => Prop::Concat(
                            prop_arg(0)?,
                            int_arg(1)?,
                            Some(int_arg(2)?),
                            prop_arg(3)?,
                        ),
                        "concat_unbounded" => Prop::Concat(
                            prop_arg(0)?,
                            int_arg(1)?,
                            None,
                            prop_arg(2)?,
                        ),
                        _ => Prop::Concat(
                            Box::new(Prop::And(vec![])),
                            int_arg(0)?,
                            None,
                            prop_arg(1)?,
                        ),
                    };
                    match prop.breadth_error() {
                        Some(e) => Err(e),
                        None => Ok(prop),
                    }
                }
                "forall" | "exists" => {
                    expand_prop_quantifier(fname.as_str(), &args, specs, spec_stack, guards)
                }
                "lean_spec" => Err(
                    "lean_spec(..) in sva! property: the property surface has \
                     no application node and no Lean discharge for temporal \
                     properties yet (named refusal; reference Lean specs from \
                     #[requires]/#[ensures])"
                        .to_string(),
                ),
                other if specs.get(other).is_some() => {
                    expand_prop_spec(other, &args, specs, spec_stack, guards)
                }
                other => Err(format!(
                    "unknown property combinator `{other}` (refused, never dropped)"
                )),
            }
        }
        other => Err(format!(
            "property form outside surface: {}",
            quote::ToTokens::to_token_stream(other)
        )),
    }
}

fn const_int(e: &syn::Expr) -> Result<i128, String> {
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => i.base10_parse::<i128>().map_err(|e| e.to_string()),
            syn::Lit::Bool(b) => Ok(b.value as i128),
            _ => Err("const form in property".into()),
        },
        syn::Expr::Unary(u) => Ok(-const_int(&u.expr)?),
        syn::Expr::Paren(p) => const_int(&p.expr),
        _ => Err("expected constant in property".into()),
    }
}

/// `#[invariant(<prop>)]`
pub fn parse_prop_attr(a: &syn::Attribute) -> Result<Prop, String> {
    parse_prop_attr_with_specs(a, &SpecRegistry::default())
}

pub fn parse_prop_attr_with_specs(
    a: &syn::Attribute,
    specs: &SpecRegistry,
) -> Result<Prop, String> {
    let expr: syn::Expr = a
        .parse_args()
        .map_err(|e| format!("invariant attribute: {e}"))?;
    parse_prop_with_specs(&expr, specs)
}

/// `#[assert_prop(name, <prop>)]` — also accepts an
/// `events(a, b)` declaration between name and property,
/// naming interface-event leaves for census purposes.
pub fn parse_named_prop_attr(a: &syn::Attribute) -> Result<(String, Prop), String> {
    parse_named_prop_attr_with_specs(a, &SpecRegistry::default())
}

pub fn parse_named_prop_attr_with_specs(
    a: &syn::Attribute,
    specs: &SpecRegistry,
) -> Result<(String, Prop), String> {
    let args: syn::punctuated::Punctuated<syn::Expr, syn::Token![,]> = a
        .parse_args_with(syn::punctuated::Punctuated::parse_terminated)
        .map_err(|e| format!("property attribute: {e}"))?;
    let args: Vec<syn::Expr> = args.into_iter().collect();
    if args.len() < 2 {
        return Err("property attribute needs (name, property)".into());
    }
    let name = match &args[0] {
        syn::Expr::Path(p) => p.path.segments.last().unwrap().ident.to_string(),
        _ => return Err("property name must be an identifier".into()),
    };
    let prop = parse_prop_with_specs(args.last().unwrap(), specs)?;
    Ok((name, prop))
}

/// Assertion directive kind (IEEE 1800 statement forms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropKind {
    Assert,
    Assume,
    Cover,
    /// `restrict property`: formal-only directive. In
    /// simulation it is ignored (never a violation, no
    /// action); in formal routes it is a legality
    /// constraint exactly like `assume`.
    Restrict,
    /// `expect (property_spec) action_block`: single
    /// blocking attempt at cycle 0 (the declarative
    /// sva! block has no procedural execution point, so
    /// the expect attempt starts at the first cycle).
    Expect,
}

impl PropKind {
    /// SVA directive spelling.
    pub fn name(&self) -> &'static str {
        match self {
            PropKind::Assert => "assert",
            PropKind::Assume => "assume",
            PropKind::Cover => "cover",
            PropKind::Restrict => "restrict",
            PropKind::Expect => "expect",
        }
    }
    /// Cover-like kinds report hits, never violations.
    pub fn is_cover(&self) -> bool {
        matches!(self, PropKind::Cover)
    }
}

/// Statement form of a named property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StmtForm {
    /// `assert/assume/cover/restrict property (..)` and
    /// `expect (..)`: concurrent property_spec.
    Property,
    /// `cover sequence (..)`: hit at sequence match end.
    Sequence,
    /// Immediate `assert/assume/cover (expr)`: boolean
    /// window-0 expression, attempted every cycle.
    Immediate,
    /// Deferred `assert #0 (expr)` (Observed region;
    /// in the cycle model the settled cycle value,
    /// exactly the immediate verdict).
    DeferredZero,
    /// Deferred `assert final (expr)` (Reactive
    /// region of the same timestep; cycle verdict as
    /// immediate).
    DeferredFinal,
}

impl StmtForm {
    pub fn is_immediate(&self) -> bool {
        matches!(
            self,
            StmtForm::Immediate | StmtForm::DeferredZero | StmtForm::DeferredFinal
        )
    }
}

/// Display/severity/termination call in an action
/// block. Multiple calls may appear in a `begin .. end`
/// pass/fail statement list, optionally guarded by an
/// action `if`/`case`; assignments, user task calls,
/// loops, and continuous `$monitor` refuse by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionSeverity {
    Display,
    DisplayB,
    DisplayH,
    DisplayO,
    Write,
    WriteB,
    WriteH,
    WriteO,
    Strobe,
    StrobeB,
    StrobeH,
    StrobeO,
    Info,
    Warning,
    Error,
    Fatal,
    Finish,
    Stop,
}

impl ActionSeverity {
    pub fn name(&self) -> &'static str {
        match self {
            ActionSeverity::Display => "$display",
            ActionSeverity::DisplayB => "$displayb",
            ActionSeverity::DisplayH => "$displayh",
            ActionSeverity::DisplayO => "$displayo",
            ActionSeverity::Write => "$write",
            ActionSeverity::WriteB => "$writeb",
            ActionSeverity::WriteH => "$writeh",
            ActionSeverity::WriteO => "$writeo",
            ActionSeverity::Strobe => "$strobe",
            ActionSeverity::StrobeB => "$strobeb",
            ActionSeverity::StrobeH => "$strobeh",
            ActionSeverity::StrobeO => "$strobeo",
            ActionSeverity::Info => "$info",
            ActionSeverity::Warning => "$warning",
            ActionSeverity::Error => "$error",
            ActionSeverity::Fatal => "$fatal",
            ActionSeverity::Finish => "$finish",
            ActionSeverity::Stop => "$stop",
        }
    }
    pub fn from_name(name: &str) -> Option<ActionSeverity> {
        Some(match name {
            "display" => ActionSeverity::Display,
            "displayb" => ActionSeverity::DisplayB,
            "displayh" => ActionSeverity::DisplayH,
            "displayo" => ActionSeverity::DisplayO,
            "write" => ActionSeverity::Write,
            "writeb" => ActionSeverity::WriteB,
            "writeh" => ActionSeverity::WriteH,
            "writeo" => ActionSeverity::WriteO,
            "strobe" => ActionSeverity::Strobe,
            "strobeb" => ActionSeverity::StrobeB,
            "strobeh" => ActionSeverity::StrobeH,
            "strobeo" => ActionSeverity::StrobeO,
            "info" => ActionSeverity::Info,
            "warning" => ActionSeverity::Warning,
            "error" => ActionSeverity::Error,
            "fatal" => ActionSeverity::Fatal,
            "finish" => ActionSeverity::Finish,
            "stop" => ActionSeverity::Stop,
            _ => return None,
        })
    }
    pub fn is_termination(&self) -> bool {
        matches!(
            self,
            ActionSeverity::Fatal | ActionSeverity::Finish | ActionSeverity::Stop
        )
    }
}

/// One format argument of an action call, evaluated at
/// the deciding cycle. `$time`/`$realtime` render the
/// deciding cycle in the concrete evaluator (the cycle
/// model has no finer time; native/monitor spell the
/// real system function / cycle counter).
#[derive(Clone, Debug, PartialEq)]
pub enum ActionArg {
    Expr(PropExpr),
    String(String),
    Time,
    Realtime,
}

impl ActionArg {
    pub fn leaves(&self, out: &mut BTreeSet<String>) {
        if let ActionArg::Expr(e) = self {
            e.leaves(out);
        }
    }
    fn bind_leaf_widths(&self, widths: &LeafWidths) -> ActionArg {
        match self {
            ActionArg::Expr(e) => ActionArg::Expr(e.bind_widths(widths)),
            other => other.clone(),
        }
    }
    fn value(&self, rows: &[BTreeMap<String, u128>], cycle: usize) -> Option<i128> {
        match self {
            ActionArg::Expr(e) => e.eval_hist(rows, cycle, None),
            ActionArg::Time | ActionArg::Realtime => Some(cycle as i128),
            ActionArg::String(_) => None,
        }
    }
}

/// One action-block statement: `$error("count=%0d",
/// count)`, `$fatal(1, "msg")`, `$finish`, ... An
/// action `if`/`case` guard is flattened onto each
/// statement it controls (evaluated at the deciding
/// cycle).
#[derive(Clone, Debug, PartialEq)]
pub struct ActionStmt {
    pub severity: ActionSeverity,
    pub message: Option<String>,
    pub args: Vec<ActionArg>,
    /// `$fatal`/`$finish`/`$stop` finish number
    /// (0/1/2); None otherwise.
    pub finish: Option<u32>,
    pub guard: Option<Prop>,
}

impl ActionStmt {
    pub fn new(severity: ActionSeverity, message: Option<String>) -> ActionStmt {
        ActionStmt {
            severity,
            message,
            args: Vec::new(),
            finish: None,
            guard: None,
        }
    }
    pub fn with_args(mut self, args: Vec<ActionArg>) -> ActionStmt {
        self.args = args;
        self
    }
    pub fn leaves(&self, out: &mut BTreeSet<String>) {
        for arg in &self.args {
            arg.leaves(out);
        }
        if let Some(guard) = &self.guard {
            guard.leaves(out);
        }
    }
    fn bind_leaf_widths(&self, widths: &LeafWidths) -> ActionStmt {
        ActionStmt {
            severity: self.severity,
            message: self.message.clone(),
            args: self
                .args
                .iter()
                .map(|a| a.bind_leaf_widths(widths))
                .collect(),
            finish: self.finish,
            guard: self.guard.as_ref().map(|g| g.bind_leaf_widths(widths)),
        }
    }
    /// Format specifications in the message, in order:
    /// (width, zero-pad, conversion). `%%` consumes no
    /// argument and is not returned.
    fn format_specs(&self) -> Result<Vec<(usize, bool, char)>, String> {
        let mut specs = Vec::new();
        let Some(message) = &self.message else {
            return Ok(specs);
        };
        let chars: Vec<char> = message.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '%' {
                i += 1;
                continue;
            }
            i += 1;
            if i >= chars.len() {
                return Err(
                    "action block format string ends with a bare `%` (named refusal)".into(),
                );
            }
            if chars[i] == '%' {
                i += 1;
                continue;
            }
            let mut zero = false;
            if chars[i] == '0' {
                zero = true;
                i += 1;
            }
            let mut width = 0usize;
            while i < chars.len() && chars[i].is_ascii_digit() {
                width = width * 10 + chars[i] as usize - '0' as usize;
                i += 1;
            }
            if i >= chars.len() {
                return Err(
                    "action block format specification has no conversion (named refusal)".into(),
                );
            }
            let conv = chars[i];
            i += 1;
            if !"bBhHdDoOxXcCsStT".contains(conv) {
                return Err(format!(
                    "action block format conversion `%{conv}` (named refusal; supported %d %b %h %x %o %c %s %t and %%)"
                ));
            }
            specs.push((width, zero, conv));
        }
        Ok(specs)
    }
    pub fn validate(&self) -> Result<(), String> {
        if let Some(f) = self.finish {
            if f > 2 {
                return Err(format!(
                    "action block {} finish number {f} above 2 (named refusal; 0, 1, or 2 only)",
                    self.severity.name()
                ));
            }
            if !self.severity.is_termination() {
                return Err(format!(
                    "action block {} finish number (named refusal; only $fatal/$finish/$stop take one)",
                    self.severity.name()
                ));
            }
        }
        if matches!(self.severity, ActionSeverity::Finish | ActionSeverity::Stop)
            && (self.message.is_some() || !self.args.is_empty())
        {
            return Err(format!(
                "action block {} message/format arguments (named refusal; {} takes only an optional finish number)",
                self.severity.name(),
                self.severity.name()
            ));
        }
        let specs = self.format_specs()?;
        if specs.len() > self.args.len() {
            return Err(format!(
                "action block {} format string takes {} argument(s), got {} (named refusal)",
                self.severity.name(),
                specs.len(),
                self.args.len()
            ));
        }
        if let Some(guard) = &self.guard {
            if guard.window() != Some(0)
                || guard.is_liveness()
                || guard.contains_disable()
                || guard.contains_abort()
                || guard.native_only_error().is_some()
            {
                return Err(
                    "action block if/case guard is not a boolean window-0 expression (named refusal)"
                        .into(),
                );
            }
        }
        Ok(())
    }
    /// Render the message with format arguments at the
    /// deciding cycle, as the concrete evaluator's
    /// executed text. Undecided argument values render
    /// `x` (the 2-state trace has no value there).
    pub fn render(&self, rows: &[BTreeMap<String, u128>], cycle: usize) -> Option<String> {
        if matches!(self.severity, ActionSeverity::Finish | ActionSeverity::Stop) {
            return None;
        }
        fn pad(text: String, width: usize, zero: bool) -> String {
            if text.len() >= width {
                return text;
            }
            let fill = if zero && !text.starts_with('-') {
                "0"
            } else {
                " "
            };
            format!("{}{text}", fill.repeat(width - text.len()))
        }
        fn convert(
            arg: &ActionArg,
            conv: char,
            rows: &[BTreeMap<String, u128>],
            cycle: usize,
        ) -> String {
            if let ActionArg::String(text) = arg {
                return text.clone();
            }
            let Some(v) = arg.value(rows, cycle) else {
                return "x".to_string();
            };
            match conv {
                'b' | 'B' => {
                    if v < 0 {
                        format!("-{:b}", v.unsigned_abs())
                    } else {
                        format!("{v:b}")
                    }
                }
                'h' | 'H' | 'x' | 'X' => {
                    if v < 0 {
                        format!("-{:x}", v.unsigned_abs())
                    } else {
                        format!("{v:x}")
                    }
                }
                'o' | 'O' => {
                    if v < 0 {
                        format!("-{:o}", v.unsigned_abs())
                    } else {
                        format!("{v:o}")
                    }
                }
                'c' | 'C' => char::from_u32(v as u32)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "?".to_string()),
                _ => v.to_string(),
            }
        }
        let default_conv = match self.severity {
            ActionSeverity::DisplayB | ActionSeverity::WriteB | ActionSeverity::StrobeB => 'b',
            ActionSeverity::DisplayH | ActionSeverity::WriteH | ActionSeverity::StrobeH => 'h',
            ActionSeverity::DisplayO | ActionSeverity::WriteO | ActionSeverity::StrobeO => 'o',
            _ => 'd',
        };
        let Some(message) = &self.message else {
            if self.args.is_empty() {
                return None;
            }
            return Some(
                self.args
                    .iter()
                    .map(|a| convert(a, default_conv, rows, cycle))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        };
        let specs = self.format_specs().unwrap_or_default();
        let chars: Vec<char> = message.chars().collect();
        let mut out = String::new();
        let mut argi = 0usize;
        let mut speci = 0usize;
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '%' {
                out.push(chars[i]);
                i += 1;
                continue;
            }
            i += 1;
            if i < chars.len() && chars[i] == '%' {
                out.push('%');
                i += 1;
                continue;
            }
            while i < chars.len() && (chars[i].is_ascii_digit()) {
                i += 1;
            }
            i += 1; // conversion
            let (width, zero, conv) = specs[speci];
            speci += 1;
            out.push_str(&pad(
                convert(&self.args[argi], conv, rows, cycle),
                width,
                zero,
            ));
            argi += 1;
        }
        for arg in &self.args[argi..] {
            out.push(' ');
            out.push_str(&convert(arg, default_conv, rows, cycle));
        }
        Some(out)
    }
}

/// Action block: pass statement list and/or `else`
/// fail statement list. Cover takes pass only;
/// restrict none; deferred immediate takes a single
/// unguarded call per side (validated by
/// `NamedProp::validate_form`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActionBlock {
    pub pass: Vec<ActionStmt>,
    pub fail: Vec<ActionStmt>,
}

impl ActionBlock {
    pub fn leaves(&self, out: &mut BTreeSet<String>) {
        for stmt in self.pass.iter().chain(self.fail.iter()) {
            stmt.leaves(out);
        }
    }
    pub fn bind_leaf_widths(&self, widths: &LeafWidths) -> ActionBlock {
        ActionBlock {
            pass: self
                .pass
                .iter()
                .map(|s| s.bind_leaf_widths(widths))
                .collect(),
            fail: self
                .fail
                .iter()
                .map(|s| s.bind_leaf_widths(widths))
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionOutcome {
    Pass,
    Fail,
}

/// One executed action statement over a trace.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionEvent {
    pub attempt: usize,
    /// Deciding cycle the action executes at.
    pub cycle: usize,
    pub outcome: ActionOutcome,
    pub stmt: ActionStmt,
    /// Message rendered with format arguments at the
    /// deciding cycle (`$finish`/`$stop`: None).
    pub rendered: Option<String>,
}

/// One named property from the `sva!` surface (or built
/// programmatically through the combinator API).
#[derive(Clone, Debug)]
pub struct NamedProp {
    pub kind: PropKind,
    pub form: StmtForm,
    pub name: Option<String>,
    pub prop: Prop,
    pub action: Option<ActionBlock>,
}

impl NamedProp {
    pub fn new(kind: PropKind, name: Option<String>, prop: Prop) -> NamedProp {
        NamedProp {
            kind,
            form: StmtForm::Property,
            name,
            prop,
            action: None,
        }
    }

    /// Every census leaf the statement reads, including
    /// action format arguments and if/case guards.
    pub fn leaves(&self, out: &mut BTreeSet<String>) {
        self.prop.leaves(out);
        if let Some(action) = &self.action {
            action.leaves(out);
        }
    }

    /// IEEE expression sizing applied to the property
    /// and to action arguments/guards alike.
    pub fn bind_leaf_widths(&self, widths: &LeafWidths) -> NamedProp {
        NamedProp {
            prop: self.prop.bind_leaf_widths(widths),
            action: self.action.as_ref().map(|a| a.bind_leaf_widths(widths)),
            ..self.clone()
        }
    }

    /// Validate kind/form/action combination and the
    /// form's operand fragment. Refusals name the
    /// construct; the sva! macro runs the same checks
    /// at expansion time, and emission routes run this
    /// for programmatically built properties.
    pub fn validate_form(&self) -> Result<(), String> {
        let kind = self.kind.name();
        match (self.kind, self.form) {
            (PropKind::Restrict, StmtForm::Property) => {
                if self.action.is_some() {
                    return Err(
                        "restrict property takes no action block (named refusal)".to_string()
                    );
                }
            }
            (PropKind::Expect, StmtForm::Property) => {}
            (PropKind::Cover, StmtForm::Sequence) => {}
            (PropKind::Assert | PropKind::Assume | PropKind::Cover, StmtForm::Property) => {}
            (PropKind::Assert | PropKind::Assume | PropKind::Cover, f) if f.is_immediate() => {
                if self.prop.window() != Some(0) || self.prop.is_liveness() {
                    return Err(format!(
                        "immediate/deferred {kind} expression is temporal (named refusal; immediate assertions take a boolean window-0 expression -- use {kind} property (@(posedge clk) ...) for temporal forms)"
                    ));
                }
                if self.prop.contains_disable() {
                    return Err(format!(
                        "disable iff in immediate/deferred {kind} expression (named refusal; disable iff is a concurrent property_spec form)"
                    ));
                }
                if self.prop.contains_abort() {
                    return Err(format!(
                        "abort operator (accept_on/reject_on/sync_*) in immediate/deferred {kind} expression (named refusal; abort operators are concurrent property forms)"
                    ));
                }
                fn has_triggered(p: &Prop) -> bool {
                    match p {
                        Prop::Triggered(_)
                        | Prop::Matched(_)
                        | Prop::Clocked(_, _)
                        | Prop::InChecker(_, _) => true,
                        Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => false,
                        Prop::Not(q)
                        | Prop::Next(q)
                        | Prop::Delay(_, q)
                        | Prop::DelayRange(_, _, q)
                        | Prop::Eventually(_, q)
                        | Prop::Always(q)
                        | Prop::StrongEventually(q)
                        | Prop::StrongAlways(q)
                        | Prop::Past(q)
                        | Prop::Goto(q, ..)
                        | Prop::GotoRange(q, ..)
                        | Prop::GotoUnbounded(q, ..)
                        | Prop::NonConsecutive(q, ..)
                        | Prop::NonConsecutiveRange(q, ..)
                        | Prop::Repeat(q, ..)
                        | Prop::NonConsecutiveUnbounded(q, ..)
                        | Prop::FirstMatch(q)
                        | Prop::SeqStrength(_, q)
                        | Prop::RangedAlways(_, _, _, q)
                        | Prop::RangedEventually(_, _, _, q)
                        | Prop::NextTime(_, _, q) => has_triggered(q),
                        Prop::And(v) | Prop::Or(v) => v.iter().any(has_triggered),
                        Prop::PastEnabled(a, _, b)
                        | Prop::Until(a, b, _)
                        | Prop::StrongUntil(a, b)
                        | Prop::WeakUntil(a, b)
                        | Prop::UntilWith(a, b)
                        | Prop::StrongUntilWith(a, b)
                        | Prop::Implies(a, b)
                        | Prop::Iff(a, b)
                        | Prop::Overlap(a, b)
                        | Prop::NonOverlap(a, b)
                        | Prop::FollowedBy(_, a, b)
                        | Prop::DisableIf(a, b)
                        | Prop::Abort(_, a, b)
                        | Prop::Intersect(a, b)
                        | Prop::Throughout(a, b)
                        | Prop::Within(a, b)
                        | Prop::SeqAnd(a, b)
                        | Prop::SeqOr(a, b)
                        | Prop::Concat(a, _, _, b) => has_triggered(a) || has_triggered(b),
                        Prop::If(c, p, q) => {
                            has_triggered(c)
                                || has_triggered(p)
                                || q.as_ref().is_some_and(|q| has_triggered(q))
                        }
                        Prop::Case(_, items, default) => {
                            items.iter().any(|(_, p)| has_triggered(p))
                                || default.as_ref().is_some_and(|q| has_triggered(q))
                        }
                    }
                }
                if has_triggered(&self.prop) {
                    return Err(format!(
                        "sequence .triggered in immediate/deferred {kind} expression (named refusal; .triggered is a concurrent sequence form)"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "{kind} with statement form {:?} is not an IEEE 1800 assertion statement (named refusal)",
                    self.form
                ));
            }
        }
        if let Some(a) = &self.action {
            for stmt in a.pass.iter().chain(a.fail.iter()) {
                stmt.validate()?;
            }
            if matches!(self.form, StmtForm::DeferredZero | StmtForm::DeferredFinal)
                && (a.pass.len() > 1
                    || a.fail.len() > 1
                    || a.pass
                        .iter()
                        .chain(a.fail.iter())
                        .any(|stmt| stmt.guard.is_some()))
            {
                return Err(
                    "deferred immediate action block with multiple or guarded statements (named refusal; IEEE 1800 deferred assertions take a single subroutine call per side)"
                        .to_string(),
                );
            }
        }
        if self.kind.is_cover() {
            if let Some(a) = &self.action {
                if !a.fail.is_empty() {
                    return Err(
                        "cover action block takes a pass statement only, no else fail statement (named refusal)"
                            .to_string(),
                    );
                }
            }
        }
        if self.form == StmtForm::Sequence {
            // cover sequence operand must be a sequence,
            // not a property form.
            fn property_form(p: &Prop) -> Option<&'static str> {
                match p {
                    Prop::Overlap(..) => Some("|-> implication"),
                    Prop::NonOverlap(..) => Some("|=> implication"),
                    Prop::FollowedBy(true, ..) => Some("#-# followed-by"),
                    Prop::FollowedBy(false, ..) => Some("#=# followed-by"),
                    Prop::Implies(..) => Some("implies"),
                    Prop::Iff(..) => Some("iff"),
                    Prop::If(..) => Some("property if"),
                    Prop::Case(..) => Some("property case"),
                    Prop::DisableIf(..) => Some("disable iff"),
                    Prop::Abort(kind, ..) => Some(kind.name()),
                    Prop::SeqStrength(true, _) => Some("strong(sequence)"),
                    Prop::SeqStrength(false, _) => Some("weak(sequence)"),
                    Prop::RangedAlways(_, _, true, _) => Some("s_always [m:n]"),
                    Prop::RangedAlways(..) => Some("always [m:n]"),
                    Prop::RangedEventually(_, _, true, _) => Some("s_eventually [m:n]"),
                    Prop::RangedEventually(..) => Some("eventually [m:n]"),
                    Prop::Always(_) | Prop::StrongAlways(_) => Some("always"),
                    Prop::StrongEventually(_) => Some("s_eventually"),
                    Prop::StrongUntil(..) => Some("s_until"),
                    Prop::WeakUntil(..) => Some("until"),
                    Prop::UntilWith(..) | Prop::StrongUntilWith(..) => Some("until_with"),
                    Prop::NextTime(..) => Some("nexttime"),
                    Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => None,
                    Prop::Not(q)
                    | Prop::Next(q)
                    | Prop::Delay(_, q)
                    | Prop::DelayRange(_, _, q)
                    | Prop::Eventually(_, q)
                    | Prop::Past(q)
                    | Prop::Goto(q, ..)
                    | Prop::GotoRange(q, ..)
                    | Prop::GotoUnbounded(q, ..)
                    | Prop::NonConsecutive(q, ..)
                    | Prop::NonConsecutiveRange(q, ..)
                    | Prop::Repeat(q, ..)
                    | Prop::NonConsecutiveUnbounded(q, ..)
                    | Prop::FirstMatch(q)
                    | Prop::Triggered(q)
                    | Prop::Clocked(_, q)
                    | Prop::InChecker(_, q) => property_form(q),
                    Prop::Matched(_) => None,
                    Prop::And(v) | Prop::Or(v) => v.iter().find_map(property_form),
                    Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
                    | Prop::Intersect(a, b)
                    | Prop::Throughout(a, b)
                    | Prop::Within(a, b)
                    | Prop::SeqAnd(a, b)
                    | Prop::SeqOr(a, b)
                    | Prop::Concat(a, _, _, b) => property_form(a).or_else(|| property_form(b)),
                }
            }
            if let Some(what) = property_form(&self.prop) {
                return Err(format!(
                    "cover sequence operand is a property form ({what}; named refusal -- use cover property (@(posedge clk) ...))"
                ));
            }
        }
        Ok(())
    }

    /// Per-attempt effective property: top-level
    /// `always` (and disable-over-always) unwrap, as in
    /// monitor/native emission. Expect does not unwrap
    /// (its single attempt is the whole property).
    fn attempt_prop(&self) -> Prop {
        if self.kind == PropKind::Expect {
            return self.prop.clone();
        }
        match &self.prop {
            Prop::Always(inner) => (**inner).clone(),
            Prop::DisableIf(c, p) if matches!(p.as_ref(), Prop::Always(_)) => match p.as_ref() {
                Prop::Always(inner) => Prop::DisableIf(c.clone(), inner.clone()),
                    _ => unreachable!(),
            },
            Prop::Abort(kind, c, p) if matches!(p.as_ref(), Prop::Always(_)) => match p.as_ref() {
                Prop::Always(inner) => Prop::Abort(*kind, c.clone(), inner.clone()),
                    _ => unreachable!(),
            },
            p => p.clone(),
        }
    }

    /// Kind-aware first violation attempt over a trace:
    /// assert/assume/immediate/expect fail on a decided
    /// false attempt (expect: attempt 0 only);
    /// cover/restrict never violate in simulation
    /// (restrict is formal-only).
    pub fn first_violation(&self, rows: &[BTreeMap<String, u128>]) -> Option<usize> {
        match self.kind {
            PropKind::Cover | PropKind::Restrict => None,
            PropKind::Expect => match self.prop.eval(rows, 0) {
                Some(false) => Some(0),
                _ => None,
            },
            PropKind::Assert | PropKind::Assume => self.attempt_prop().check_trace(rows),
        }
    }

    /// Concrete action-block execution over a trace, in
    /// deciding-cycle order (statement order within an
    /// attempt). Pass actions execute on decided-true
    /// attempts (cover: on hits), fail actions on
    /// decided-false attempts; action if/case guards
    /// evaluate at the deciding cycle; aborted
    /// (disable iff) and undecided attempts execute
    /// nothing. `$fatal`/`$finish` end the event stream
    /// (simulation termination). Restrict executes
    /// nothing in simulation. Expect is the single
    /// attempt at cycle 0.
    pub fn action_events(&self, rows: &[BTreeMap<String, u128>]) -> Vec<ActionEvent> {
        let Some(action) = &self.action else {
            return Vec::new();
        };
        if self.kind == PropKind::Restrict {
            return Vec::new();
        }
        let prop = self.attempt_prop();
        let attempts: Vec<usize> = if self.kind == PropKind::Expect {
            vec![0]
        } else {
            (0..rows.len()).collect()
        };
        let mut out = Vec::new();
        for t in attempts {
            let Some((cycle, verdict)) = prop.decision_cycle(rows, t) else {
                continue;
            };
            let (outcome, stmts) = if verdict {
                (ActionOutcome::Pass, &action.pass)
            } else {
                (ActionOutcome::Fail, &action.fail)
            };
            for stmt in stmts {
                if let Some(guard) = &stmt.guard {
                    if guard.eval(rows, cycle) != Some(true) {
                        continue;
                    }
                }
                out.push(ActionEvent {
                    attempt: t,
                    cycle,
                    outcome,
                    rendered: stmt.render(rows, cycle),
                    stmt: stmt.clone(),
                });
            }
        }
        out.sort_by_key(|e| (e.cycle, e.attempt));
        if let Some(end) = out.iter().position(|e| {
            matches!(
                e.stmt.severity,
                ActionSeverity::Fatal | ActionSeverity::Finish
            )
        }) {
            out.truncate(end + 1);
        }
        out
    }
}

/// Expand one `#[spec]` call in a property predicate by
/// parameter substitution, then parse the expanded body.
/// Arity and coarse parameter-kind (bool vs integer leaf)
/// mismatches refuse by name; the expanded form must parse
/// as a property, so out-of-fragment bodies refuse naming
/// the spec.
fn expand_prop_spec(
    name: &str,
    args: &[&syn::Expr],
    specs: &SpecRegistry,
    spec_stack: &mut Vec<String>,
    guards: &[PropExpr],
) -> Result<Prop, String> {
    let def = specs.get(name).expect("spec checked by caller");
    if def.has_refinement() {
        return Err(format!(
            "dependent-type spec `{name}` in property (invariant obligations discharge in contracts, not on the property surface; named refusal)"
        ));
    }
    if spec_stack.iter().any(|n| n == name) {
        return Err(format!(
            "recursive spec `{name}` in property (expansion cycle {} -> {name}; named refusal)",
            spec_stack.join(" -> ")
        ));
    }
    if spec_stack.len() >= MAX_SPEC_DEPTH {
        return Err(format!(
            "spec expansion depth cap {MAX_SPEC_DEPTH} exceeded at `{name}` in property (named refusal)"
        ));
    }
    if args.len() != def.params.len() {
        return Err(format!(
            "spec `{name}` takes {} argument(s), got {} (named refusal)",
            def.params.len(),
            args.len()
        ));
    }
    let mut subst: BTreeMap<String, syn::Expr> = BTreeMap::new();
    for ((pname, pty), arg) in def.params.iter().zip(args.iter()) {
        let bool_arg = matches!(arg, syn::Expr::Lit(l) if matches!(l.lit, syn::Lit::Bool(_)))
            || matches!(arg, syn::Expr::Binary(b) if matches!(b.op,
                syn::BinOp::And(_) | syn::BinOp::Or(_) | syn::BinOp::Eq(_)
                | syn::BinOp::Ne(_) | syn::BinOp::Lt(_) | syn::BinOp::Le(_)
                | syn::BinOp::Gt(_) | syn::BinOp::Ge(_)))
            || matches!(arg, syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Not(_)));
        match pty {
            SpecParamTy::Bool if !bool_arg && matches!(arg, syn::Expr::Lit(_)) => {
                return Err(format!(
                    "spec `{name}` parameter `{pname}`: integer literal for bool parameter (named refusal)"
                ));
            }
            SpecParamTy::Int { .. } if bool_arg => {
                return Err(format!(
                    "spec `{name}` parameter `{pname}`: bool argument for integer parameter (named refusal)"
                ));
            }
            _ => {}
        }
        subst.insert(pname.clone(), (*arg).clone());
    }
    if def.ret != SpecParamTy::Bool {
        return Err(format!(
            "value spec `{name}` used as a predicate in property (compare its value: {name}(..) == ..; named refusal)"
        ));
    }
    let expanded = substitute_params(&def.body, &subst);
    let mut body_guards: Vec<PropExpr> = guards.to_vec();
    body_guards.extend(collect_prop_guards(&expanded, specs, spec_stack));
    spec_stack.push(name.to_string());
    let out = parse_prop_inner(&expanded, specs, spec_stack, &body_guards)
        .map_err(|e| format!("in spec `{name}`: {e}"));
    spec_stack.pop();
    out
}

/// Bounded quantification in property predicates (Tier 2):
/// `forall(i, lo..hi, pred)` / `exists(i, lo..hi, pred)`,
/// also `lo..=hi`. The property surface has no census const
/// parameters, so range bounds are integer literals only; a
/// named/dynamic bound refuses by name. Unrolls by
/// substituting the bound variable with each literal and
/// parsing each instance (family leaves `req[i].valid`
/// become `req[0].valid`, census-validated at bind time).
/// Nested quantification reusing the same bound variable
/// (shadowing) refuses by name. Empty range: forall is the
/// empty conjunction, exists the empty disjunction.
fn expand_prop_quantifier(
    kind: &str,
    args: &[&syn::Expr],
    specs: &SpecRegistry,
    spec_stack: &mut Vec<String>,
    guards: &[PropExpr],
) -> Result<Prop, String> {
    if args.len() == 2 {
        return Err(format!(
            "unbounded {kind}(var, type, pred) in property surface: monitor/SVA form has no unbounded quantifier (named refusal; use #[requires]/#[ensures] or a bounded range)"
        ));
    }
    if args.len() != 3 {
        return Err(format!(
            "{kind}(var, lo..hi, pred) takes 3 arguments, got {} (named refusal)",
            args.len()
        ));
    }
    if matches!(args[1], syn::Expr::Path(_)) {
        return Err(format!(
            "unbounded {kind}(var, type, pred) in property surface: monitor/SVA form has no unbounded quantifier (named refusal; use #[requires]/#[ensures] or a bounded range)"
        ));
    }
    let var = match args[0] {
        syn::Expr::Path(p) if p.path.segments.len() == 1 => {
            p.path.segments[0].ident.to_string()
        }
        _ => {
            return Err(format!(
                "{kind} bound variable must be an identifier (named refusal)"
            ))
        }
    };
    if matches!(var.as_str(), "forall" | "exists" | "self" | "true" | "false")
        || specs.get(&var).is_some()
    {
        return Err(format!(
            "{kind} bound variable `{var}` shadows an existing binding (named refusal)"
        ));
    }
    // Shadowing scan: a nested forall/exists binding the same
    // variable anywhere in the body refuses by name.
    fn shadows(e: &syn::Expr, var: &str) -> bool {
        match e {
            syn::Expr::Call(c) => {
                let fname = match &*c.func {
                    syn::Expr::Path(p) => {
                        p.path.segments.last().map(|s| s.ident.to_string())
                    }
                    _ => None,
                };
                if matches!(fname.as_deref(), Some("forall") | Some("exists")) {
                    if let Some(syn::Expr::Path(p)) = c.args.first() {
                        if p.path.segments.len() == 1
                            && p.path.segments[0].ident == var
                        {
                            return true;
                        }
                    }
                }
                c.args.iter().any(|a| shadows(a, var))
            }
            syn::Expr::Binary(b) => shadows(&b.left, var) || shadows(&b.right, var),
            syn::Expr::Unary(u) => shadows(&u.expr, var),
            syn::Expr::Paren(p) => shadows(&p.expr, var),
            syn::Expr::Group(g) => shadows(&g.expr, var),
            syn::Expr::Field(f) => shadows(&f.base, var),
            syn::Expr::Index(ix) => shadows(&ix.expr, var) || shadows(&ix.index, var),
            syn::Expr::MethodCall(mc) => {
                shadows(&mc.receiver, var) || mc.args.iter().any(|a| shadows(a, var))
            }
            _ => false,
        }
    }
    if shadows(args[2], &var) {
        return Err(format!(
            "{kind} bound variable `{var}` is shadowed by a nested quantification (named refusal)"
        ));
    }
    let bound = |e: &syn::Expr| -> Result<i128, String> {
        const_int(e).map_err(|_| {
            format!(
                "dynamic quantification range bound in {kind} (property ranges are integer literals only; named refusal)"
            )
        })
    };
    let (lo, hi) = match args[1] {
        syn::Expr::Range(r) => {
            let lo = match &r.start {
                Some(e) => bound(e)?,
                None => 0,
            };
            let end = match &r.end {
                Some(e) => bound(e)?,
                None => {
                    return Err(format!(
                        "{kind} range needs a literal end bound (named refusal)"
                    ))
                }
            };
            let hi = match r.limits {
                syn::RangeLimits::HalfOpen(_) => end,
                syn::RangeLimits::Closed(_) => end + 1,
            };
            (lo, hi)
        }
        _ => {
            return Err(format!(
                "{kind} range must be lo..hi or lo..=hi with literal bounds (named refusal)"
            ))
        }
    };
    if hi - lo > crate::contract::MAX_QUANT_RANGE {
        return Err(format!(
            "{kind} range size {} exceeds the named cap {} (named refusal)",
            hi - lo,
            crate::contract::MAX_QUANT_RANGE
        ));
    }
    let mut terms = Vec::new();
    for k in lo..hi {
        let lit: syn::Expr = syn::parse_quote!(#k);
        let mut subst = BTreeMap::new();
        subst.insert(var.clone(), lit);
        let instance = substitute_params(args[2], &subst);
        terms.push(parse_prop_inner(&instance, specs, spec_stack, guards)?);
    }
    Ok(if kind == "forall" {
        Prop::And(terms)
    } else {
        Prop::Or(terms)
    })
}

/// SV-flavoured expression parser for arithmetic
/// predicates (2026-12-27 expression breadth): bitwise /
/// reduction / shift / ternary / selects / sized literals
/// at IEEE 1800 precedence (equality binds tighter than
/// `&`; `count & 1 == 1` is `count & (1 == 1)`), which
/// the Rust-shaped syn parser cannot spell. `parse_prop_str`
/// routes here only when the text carries an SV-only
/// marker; older forms keep the syn path unchanged.
#[derive(Clone, Debug, PartialEq)]
enum SvTok {
    Ident(String),
    Int(i128),
    Sized(i128, u32, bool),
    /// Wildcard pattern literal `4'b10x?`: (known-bit
    /// value, known-bit mask, width).
    Pattern(u128, u128, u32),
    Punct(&'static str),
}

fn sv_based_literal(
    width: Option<i128>,
    rest: &[char],
    i: &mut usize,
) -> Result<SvTok, String> {
    // rest[*i] is just past the '\''.
    while rest.get(*i).is_some_and(|c| c.is_whitespace()) {
        *i += 1;
    }
    let mut signed = false;
    if rest.get(*i) == Some(&'s') || rest.get(*i) == Some(&'S') {
        signed = true;
        *i += 1;
    }
    let base = match rest.get(*i) {
        Some('b') | Some('B') => 2u32,
        Some('o') | Some('O') => 8,
        Some('d') | Some('D') => 10,
        Some('h') | Some('H') => 16,
        _ => {
            return Err(
                "based literal or cast (use a sized based literal like 4'b1010; named refusal)"
                    .to_string(),
            )
        }
    };
    *i += 1;
    let start = *i;
    while *i < rest.len()
        && (rest[*i].is_ascii_alphanumeric() || rest[*i] == '_' || rest[*i] == '?')
    {
        *i += 1;
    }
    let digits: String = rest[start..*i].iter().collect();
    if digits.is_empty() {
        return Err("sized based literal with no digits (named refusal)".into());
    }
    if digits
        .chars()
        .any(|c| matches!(c, 'x' | 'X' | 'z' | 'Z' | '?'))
    {
        // Wildcard pattern literal, admitted only as a
        // ==?/!=?/inside operand (the parser refuses it
        // elsewhere by name).
        if signed {
            return Err(
                "signed wildcard pattern literal (named refusal; spell an unsigned pattern)"
                    .to_string(),
            );
        }
        if base == 10 {
            return Err(format!(
                "decimal based literal `{digits}` with x/z digits (named refusal; wildcard patterns spell in binary/octal/hex)"
            ));
        }
        let width = match width {
            Some(w) => {
                if !(1..=128).contains(&w) {
                    return Err(format!(
                        "sized based literal width {w} outside 1..=128 (named refusal)"
                    ));
                }
                w as u32
            }
            None => 32,
        };
        let bits_per_digit = match base {
            2 => 1,
            8 => 3,
            _ => 4,
        };
        let mut value: u128 = 0;
        let mut mask: u128 = 0;
        let mut digit_bits = 0u32;
        let mut first_wild = false;
        for c in digits.chars().filter(|c| *c != '_') {
            let wild = matches!(c, 'x' | 'X' | 'z' | 'Z' | '?');
            if digit_bits == 0 {
                first_wild = wild;
            }
            let digit = if wild {
                0
            } else {
                c.to_digit(base).ok_or_else(|| {
                    format!(
                        "sized based literal digit outside its base in `{digits}` (named refusal)"
                    )
                })? as u128
            };
            value = (value << bits_per_digit) | digit;
            mask = (mask << bits_per_digit)
                | if wild {
                    0
                } else {
                    (1u128 << bits_per_digit) - 1
                };
            digit_bits += bits_per_digit;
        }
        let width_mask = if width >= 128 {
            u128::MAX
        } else {
            (1u128 << width) - 1
        };
        if digit_bits < width && !first_wild {
            // Left pad with known zeros.
            mask |= width_mask ^ ((1u128 << digit_bits) - 1);
        }
        return Ok(SvTok::Pattern(
            value & width_mask,
            mask & width_mask,
            width,
        ));
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    let value = u128::from_str_radix(&clean, base).map_err(|_| {
        format!("sized based literal digit outside its base in `{digits}` (named refusal)")
    })?;
    let width = match width {
        Some(w) => {
            if !(1..=128).contains(&w) {
                return Err(format!(
                    "sized based literal width {w} outside 1..=128 (named refusal)"
                ));
            }
            w as u32
        }
        None => 32,
    };
    let mask = if width >= 128 {
        u128::MAX
    } else {
        (1u128 << width) - 1
    };
    let bits = value & mask;
    let value = if signed && width < 128 && bits >= (1u128 << (width - 1)) {
        bits as i128 - (1i128 << width)
    } else {
        bits as i128
    };
    Ok(SvTok::Sized(value, width, signed))
}

fn sv_lex(text: &str) -> Result<Vec<SvTok>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' || c == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            toks.push(SvTok::Ident(chars[start..i].iter().collect()));
            continue;
        }
        if c.is_ascii_digit() {
            // Rust-style radix literal (extension, syn path
            // spelling): 0x / 0b / 0o.
            if c == '0'
                && matches!(chars.get(i + 1), Some('x' | 'X' | 'b' | 'B' | 'o' | 'O'))
                && chars.get(i + 2) != Some(&'\'')
            {
                let base = match chars[i + 1] {
                    'x' | 'X' => 16,
                    'b' | 'B' => 2,
                    _ => 8,
                };
                i += 2;
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_')
                {
                    i += 1;
                }
                let digits: String = chars[start..i]
                    .iter()
                    .filter(|c| **c != '_')
                    .collect();
                let v = i128::from_str_radix(&digits, base).map_err(|_| {
                    format!("bad integer literal `{digits}` (named refusal)")
                })?;
                toks.push(SvTok::Int(v));
                continue;
            }
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
                i += 1;
            }
            let digits: String = chars[start..i]
                .iter()
                .filter(|c| **c != '_')
                .collect();
            // Token-stream text spaces the pieces out
            // (`4 ' b0010`); whitespace is insignificant.
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if chars.get(j) == Some(&'\'') {
                let width: i128 = digits.parse().map_err(|_| {
                    "bad sized based literal width (named refusal)".to_string()
                })?;
                i = j + 1;
                toks.push(sv_based_literal(Some(width), &chars, &mut i)?);
                continue;
            }
            // Rust integer suffix (4u32) is stripped, as in
            // the syn path.
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_')
            {
                i += 1;
            }
            let v: i128 = digits
                .parse()
                .map_err(|_| format!("bad integer literal `{digits}` (named refusal)"))?;
            toks.push(SvTok::Int(v));
            continue;
        }
        if c == '\'' {
            i += 1;
            if matches!(chars.get(i), Some('0') | Some('1'))
                && !matches!(chars.get(i + 1), Some(ch) if ch.is_ascii_alphanumeric())
            {
                return Err(
                    "unbased unsized literal '0/'1 (width is context-filled in IEEE; spell a sized literal; named refusal)"
                        .to_string(),
                );
            }
            toks.push(sv_based_literal(None, &chars, &mut i)?);
            continue;
        }
        let rest: String = chars[i..].iter().take(3).collect();
        let (tok, len): (&'static str, usize) = if rest.starts_with("===") {
            ("===", 3)
        } else if rest.starts_with("!==") {
            ("!==", 3)
        } else if rest.starts_with("==?") {
            ("==?", 3)
        } else if rest.starts_with("!=?") {
            ("!=?", 3)
        } else if rest.starts_with(">>>") {
            (">>>", 3)
        } else if rest.starts_with("<<<") {
            ("<<", 3)
        } else if rest.starts_with("&&") {
            ("&&", 2)
        } else if rest.starts_with("||") {
            ("||", 2)
        } else if rest.starts_with("==") {
            ("==", 2)
        } else if rest.starts_with("!=") {
            ("!=", 2)
        } else if rest.starts_with("<=") {
            ("<=", 2)
        } else if rest.starts_with(">=") {
            (">=", 2)
        } else if rest.starts_with("<<") {
            ("<<", 2)
        } else if rest.starts_with(">>") {
            (">>", 2)
        } else if rest.starts_with("->") {
            ("->", 2)
        } else if rest.starts_with("~&") {
            ("~&", 2)
        } else if rest.starts_with("~|") {
            ("~|", 2)
        } else if rest.starts_with("~^") {
            ("~^", 2)
        } else if rest.starts_with("+:") {
            ("+:", 2)
        } else if rest.starts_with("-:") {
            ("-:", 2)
        } else {
            match c {
                '+' => ("+", 1),
                '-' => ("-", 1),
                '*' => ("*", 1),
                '/' => ("/", 1),
                '%' => ("%", 1),
                '&' => ("&", 1),
                '|' => ("|", 1),
                '^' => ("^", 1),
                '~' => ("~", 1),
                '!' => ("!", 1),
                '<' => ("<", 1),
                '>' => (">", 1),
                '=' => ("=", 1),
                '?' => ("?", 1),
                ':' => (":", 1),
                ';' => (";", 1),
                ',' => (",", 1),
                '.' => (".", 1),
                '(' => ("(", 1),
                ')' => (")", 1),
                '[' => ("[", 1),
                ']' => ("]", 1),
                '{' => ("{", 1),
                '}' => ("}", 1),
                '#' => {
                    return Err(
                        "temporal ## delay in an arithmetic predicate (named refusal)"
                            .into(),
                    )
                }
                // Only the exact clock argument
                // @(posedge clk) of $past/$rose/... is
                // accepted, by the parser; any other @
                // refuses there by name.
                '@' => ("@", 1),
                '"' => return Err("string literal (named refusal)".into()),
                _ => {
                    return Err(format!(
                        "character `{c}` in arithmetic predicate (named refusal)"
                    ))
                }
            }
        };
        toks.push(SvTok::Punct(tok));
        i += len;
    }
    Ok(toks)
}

enum SvVal {
    Prop(Prop),
    Expr(PropExpr),
}

impl SvVal {
    fn into_prop(self) -> Prop {
        match self {
            SvVal::Prop(p) => p,
            SvVal::Expr(PropExpr::Leaf(name)) => Prop::leaf(&name),
            SvVal::Expr(PropExpr::Const(v)) => {
                if v != 0 {
                    Prop::And(vec![])
                } else {
                    Prop::Or(vec![])
                }
            }
            SvVal::Expr(PropExpr::SizedConst(v, _, _)) => {
                if v != 0 {
                    Prop::And(vec![])
                } else {
                    Prop::Or(vec![])
                }
            }
            SvVal::Expr(e) => Prop::ArithCmp {
                lhs: e,
                op: "!=",
                rhs: PropExpr::SizedConst(0, 1, false),
            },
        }
    }
    fn into_expr(self) -> PropExpr {
        match self {
            SvVal::Expr(e) => e,
            SvVal::Prop(p) => match &p {
                Prop::And(v) if v.is_empty() => PropExpr::Const(1),
                Prop::Or(v) if v.is_empty() => PropExpr::Const(0),
                _ => PropExpr::Ternary(
                    Box::new(p),
                    Box::new(PropExpr::Const(1)),
                    Box::new(PropExpr::Const(0)),
                ),
            },
        }
    }
}

fn sv_const_fold(e: &PropExpr) -> Option<i128> {
    match e {
        PropExpr::Const(v) => Some(*v),
        PropExpr::SizedConst(v, _, _) => Some(*v),
        PropExpr::Neg(x) => sv_const_fold(x).map(|v| -v),
        PropExpr::Concat(v) => {
            let mut acc: u128 = 0;
            for operand in v {
                let w = operand.static_width()?;
                let x = sv_const_fold(operand)? as u128;
                let mask = if w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                acc = (acc << w) | (x & mask);
            }
            Some(acc as i128)
        }
        PropExpr::StreamConcat(reverse, slice, v) => {
            if *slice == 0 || *slice > 128 {
                return None;
            }
            let total = e.static_width()?;
            if total == 0 || total > 128 {
                return None;
            }
            let acc =
                sv_const_fold(&PropExpr::Concat(v.clone()))? as u128;
            let acc = if *reverse {
                PropExpr::reverse_slices(acc, total, *slice)
            } else {
                acc
            };
            Some(acc as i128)
        }
        PropExpr::Bin(op, a, b) => {
            let (x, y) = (sv_const_fold(a)?, sv_const_fold(b)?);
            Some(match *op {
                "+" => x.wrapping_add(y),
                "-" => x.wrapping_sub(y),
                "*" => x.wrapping_mul(y),
                "&" => x & y,
                "|" => x | y,
                "^" => x ^ y,
                "<<" if (0..128).contains(&y) => x.wrapping_shl(y as u32),
                ">>" if (0..128).contains(&y) => ((x as u128) >> y) as i128,
                ">>>" if (0..128).contains(&y) => {
                    if matches!(&**a, PropExpr::SizedConst(_, _, true)) {
                        x.wrapping_shr(y as u32)
                    } else {
                        ((x as u128) >> y) as i128
                    }
                }
                _ => return None,
            })
        }
        _ => None,
    }
}

fn subst_prop_expr(
    e: &PropExpr,
    subst: &BTreeMap<String, PropExpr>,
) -> PropExpr {
    match e {
        PropExpr::Leaf(name) => subst
            .get(name)
            .cloned()
            .unwrap_or_else(|| e.clone()),
        PropExpr::Bin(op, a, b) => PropExpr::Bin(
            op,
            Box::new(subst_prop_expr(a, subst)),
            Box::new(subst_prop_expr(b, subst)),
        ),
        PropExpr::Neg(x) => {
            PropExpr::Neg(Box::new(subst_prop_expr(x, subst)))
        }
        PropExpr::Typed(x, s, w) => {
            PropExpr::Typed(Box::new(subst_prop_expr(x, subst)), *s, *w)
        }
        PropExpr::BitNot(x) => {
            PropExpr::BitNot(Box::new(subst_prop_expr(x, subst)))
        }
        PropExpr::Reduce(op, x) => {
            PropExpr::Reduce(op, Box::new(subst_prop_expr(x, subst)))
        }
        PropExpr::Ternary(c, a, b) => PropExpr::Ternary(
            Box::new(subst_prop(c, subst)),
            Box::new(subst_prop_expr(a, subst)),
            Box::new(subst_prop_expr(b, subst)),
        ),
        PropExpr::Select(base, lo, w) => PropExpr::Select(
            Box::new(subst_prop_expr(base, subst)),
            Box::new(subst_prop_expr(lo, subst)),
            *w,
        ),
        PropExpr::Concat(v) => PropExpr::Concat(
            v.iter().map(|x| subst_prop_expr(x, subst)).collect(),
        ),
        PropExpr::StreamConcat(reverse, slice, v) => {
            PropExpr::StreamConcat(
                *reverse,
                *slice,
                v.iter().map(|x| subst_prop_expr(x, subst)).collect(),
            )
        }
        PropExpr::CountOnes(x) => {
            PropExpr::CountOnes(Box::new(subst_prop_expr(x, subst)))
        }
        PropExpr::Past(x, n) => {
            PropExpr::Past(Box::new(subst_prop_expr(x, subst)), *n)
        }
        PropExpr::PastEnabled(x, n, en) => PropExpr::PastEnabled(
            Box::new(subst_prop_expr(x, subst)),
            *n,
            Box::new(subst_prop(en, subst)),
        ),
        _ => e.clone(),
    }
}

fn subst_prop(p: &Prop, subst: &BTreeMap<String, PropExpr>) -> Prop {
    match p {
        Prop::Leaf { name, op, value } => match subst.get(name) {
            Some(arg) => Prop::ArithCmp {
                lhs: arg.clone(),
                op,
                rhs: PropExpr::Const(*value),
            },
            None => p.clone(),
        },
        Prop::ArithCmp { lhs, op, rhs } => Prop::ArithCmp {
            lhs: subst_prop_expr(lhs, subst),
            op,
            rhs: subst_prop_expr(rhs, subst),
        },
        Prop::Not(a) => Prop::Not(Box::new(subst_prop(a, subst))),
        Prop::And(v) => {
            Prop::And(v.iter().map(|p| subst_prop(p, subst)).collect())
        }
        Prop::Or(v) => {
            Prop::Or(v.iter().map(|p| subst_prop(p, subst)).collect())
        }
        Prop::Implies(a, b) => Prop::Implies(
            Box::new(subst_prop(a, subst)),
            Box::new(subst_prop(b, subst)),
        ),
        Prop::Iff(a, b) => Prop::Iff(
            Box::new(subst_prop(a, subst)),
            Box::new(subst_prop(b, subst)),
        ),
        Prop::If(c, a, b) => Prop::If(
            Box::new(subst_prop(c, subst)),
            Box::new(subst_prop(a, subst)),
            b.as_ref().map(|b| Box::new(subst_prop(b, subst))),
        ),
        Prop::SysFn(kind, e) => {
            Prop::SysFn(*kind, Box::new(subst_prop_expr(e, subst)))
        }
        _ => p.clone(),
    }
}

struct SvExprParser<'a> {
    toks: Vec<SvTok>,
    pos: usize,
    specs: &'a SpecRegistry,
    spec_stack: Vec<String>,
    div_denoms: Vec<PropExpr>,
}

impl SvExprParser<'_> {
    fn peek(&self) -> Option<&SvTok> {
        self.toks.get(self.pos)
    }
    fn peek_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Some(SvTok::Punct(q)) if *q == p)
    }
    fn eat_punct(&mut self, p: &str) -> bool {
        if self.peek_punct(p) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_punct(&mut self, p: &str, what: &str) -> Result<(), String> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            Err(format!(
                "expected `{p}` in {what}, got {:?} (named refusal)",
                self.peek()
            ))
        }
    }
    fn peek_ident(&self) -> Option<&str> {
        match self.peek() {
            Some(SvTok::Ident(id)) => Some(id),
            _ => None,
        }
    }

    fn parse_top(&mut self) -> Result<Prop, String> {
        let v = self.parse_implies()?;
        if self.pos != self.toks.len() {
            if self.peek_ident() == Some("inside") {
                return Err(
                    "inside {..} trailing/malformed set-membership (spell e inside {..}; named refusal)"
                        .into(),
                );
            }
            return Err(format!(
                "trailing tokens in arithmetic predicate: {:?} (named refusal)",
                self.peek()
            ));
        }
        let prop = v.into_prop();
        self.check_div_guards(&prop)?;
        Ok(prop)
    }

    fn check_div_guards(&self, prop: &Prop) -> Result<(), String> {
        if self.div_denoms.is_empty() {
            return Ok(());
        }
        fn test_denom(p: &Prop, nonzero: bool) -> Option<PropExpr> {
            match p {
                Prop::Not(inner) => test_denom(inner, !nonzero),
                Prop::Leaf { name, op, value } => {
                    let denom = PropExpr::Leaf(name.clone());
                    match (*op, *value, nonzero) {
                        ("!=", 0, true) | ("==", 0, false) => Some(denom),
                        (">", 0, true) | (">=", 1, true) => Some(denom),
                        _ => None,
                    }
                }
                Prop::ArithCmp { lhs, op, rhs } => {
                    let (denom, c) = match (sv_const_fold(lhs), sv_const_fold(rhs)) {
                        (Some(c), None) => (rhs.clone(), c),
                        (None, Some(c)) => (lhs.clone(), c),
                        _ => return None,
                    };
                    match (*op, c, nonzero) {
                        ("!=", 0, true) | ("==", 0, false) => Some(denom),
                        (">", 0, true) | (">=", 1, true)
                            if sv_const_fold(rhs).is_some() =>
                        {
                            Some(denom)
                        }
                        ("<", 0, true) | ("<=", 1, true)
                            if sv_const_fold(lhs).is_some() =>
                        {
                            Some(denom)
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        fn collect(p: &Prop, out: &mut Vec<PropExpr>) {
            match p {
                Prop::And(v) => {
                    for child in v {
                        if let Some(d) = test_denom(child, true) {
                            if !out.contains(&d) {
                                out.push(d);
                            }
                        }
                        collect(child, out);
                    }
                }
                Prop::Or(v) => {
                    for child in v {
                        if let Some(d) = test_denom(child, false) {
                            if !out.contains(&d) {
                                out.push(d);
                            }
                        }
                        collect(child, out);
                    }
                }
                Prop::Not(a) => collect(a, out),
                Prop::Implies(a, b) | Prop::Iff(a, b) => {
                    collect(a, out);
                    collect(b, out);
                }
                Prop::ArithCmp { lhs, rhs, .. } => {
                    fn conds(e: &PropExpr, out: &mut Vec<PropExpr>) {
                        match e {
                            PropExpr::Ternary(c, a, b) => {
                                collect(c, out);
                                conds(a, out);
                                conds(b, out);
                            }
                            PropExpr::Bin(_, a, b) => {
                                conds(a, out);
                                conds(b, out);
                            }
                            PropExpr::Neg(x)
                            | PropExpr::Typed(x, ..)
                            | PropExpr::BitNot(x)
                            | PropExpr::Reduce(_, x)
                            | PropExpr::CountOnes(x)
                            | PropExpr::Past(x, _) => conds(x, out),
                            PropExpr::PastEnabled(x, _, en) => {
                                collect(en, out);
                                conds(x, out);
                            }
                            PropExpr::Select(base, lo, _) => {
                                conds(base, out);
                                conds(lo, out);
                            }
                            PropExpr::Concat(v)
                            | PropExpr::StreamConcat(_, _, v) => {
                                for operand in v {
                                    conds(operand, out);
                                }
                            }
                            _ => {}
                        }
                    }
                    conds(lhs, out);
                    conds(rhs, out);
                }
                Prop::SysFn(_, e) => {
                    fn conds(e: &PropExpr, out: &mut Vec<PropExpr>) {
                        match e {
                            PropExpr::Ternary(c, a, b) => {
                                collect(c, out);
                                conds(a, out);
                                conds(b, out);
                            }
                            PropExpr::Bin(_, a, b) => {
                                conds(a, out);
                                conds(b, out);
                            }
                            PropExpr::Neg(x)
                            | PropExpr::Typed(x, ..)
                            | PropExpr::BitNot(x)
                            | PropExpr::Reduce(_, x)
                            | PropExpr::CountOnes(x)
                            | PropExpr::Past(x, _) => conds(x, out),
                            PropExpr::PastEnabled(x, _, en) => {
                                collect(en, out);
                                conds(x, out);
                            }
                            PropExpr::Select(base, lo, _) => {
                                conds(base, out);
                                conds(lo, out);
                            }
                            PropExpr::Concat(v)
                            | PropExpr::StreamConcat(_, _, v) => {
                                for operand in v {
                                    conds(operand, out);
                                }
                            }
                            _ => {}
                        }
                    }
                    conds(e, out);
                }
                _ => {}
            }
        }
        let mut guards = Vec::new();
        collect(prop, &mut guards);
        for denom in &self.div_denoms {
            match sv_const_fold(denom) {
                Some(0) => {
                    return Err(
                        "division by const zero in property predicate (named refusal)"
                            .into(),
                    )
                }
                Some(_) => {}
                None if guards.contains(denom) => {}
                None => {
                    return Err(
                        "unguarded dynamic division in property/invariant predicate: guard the denominator nonzero in the predicate (d != 0 && x / d == q), use a const divisor, or state it in a contract/spec predicate where the guard is a named obligation (named refusal)"
                            .into(),
                    )
                }
            }
        }
        Ok(())
    }

    fn parse_implies(&mut self) -> Result<SvVal, String> {
        let lhs = self.parse_ternary()?;
        if self.eat_punct("->") {
            let rhs = self.parse_implies()?;
            return Ok(SvVal::Prop(Prop::Implies(
                Box::new(lhs.into_prop()),
                Box::new(rhs.into_prop()),
            )));
        }
        Ok(lhs)
    }

    fn parse_ternary(&mut self) -> Result<SvVal, String> {
        let cond = self.parse_or()?;
        if self.eat_punct("?") {
            let then = self.parse_implies()?;
            if !self.eat_punct(":") {
                return Err(
                    "ternary ?: without ':' (named refusal)".to_string(),
                );
            }
            let els = self.parse_ternary()?;
            return Ok(SvVal::Expr(PropExpr::Ternary(
                Box::new(cond.into_prop()),
                Box::new(then.into_expr()),
                Box::new(els.into_expr()),
            )));
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_and()?;
        while self.eat_punct("||") {
            let rhs = self.parse_and()?;
            lhs = SvVal::Prop(Prop::Or(vec![
                lhs.into_prop(),
                rhs.into_prop(),
            ]));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_bitor()?;
        while self.eat_punct("&&") {
            let rhs = self.parse_bitor()?;
            lhs = SvVal::Prop(Prop::And(vec![
                lhs.into_prop(),
                rhs.into_prop(),
            ]));
        }
        Ok(lhs)
    }

    fn parse_bitor(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_bitxor()?;
        while self.eat_punct("|") {
            let rhs = self.parse_bitxor()?;
            lhs = SvVal::Expr(PropExpr::Bin(
                "|",
                Box::new(lhs.into_expr()),
                Box::new(rhs.into_expr()),
            ));
        }
        Ok(lhs)
    }

    fn parse_bitxor(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_bitand()?;
        while self.eat_punct("^") {
            let rhs = self.parse_bitand()?;
            lhs = SvVal::Expr(PropExpr::Bin(
                "^",
                Box::new(lhs.into_expr()),
                Box::new(rhs.into_expr()),
            ));
        }
        Ok(lhs)
    }

    fn parse_bitand(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_equality()?;
        while self.eat_punct("&") {
            let rhs = self.parse_equality()?;
            lhs = SvVal::Expr(PropExpr::Bin(
                "&",
                Box::new(lhs.into_expr()),
                Box::new(rhs.into_expr()),
            ));
        }
        Ok(lhs)
    }

    /// Wildcard comparison desugaring: `(e & mask) ==
    /// value`. A known pattern MSB pins the bits above
    /// the pattern width to zero (mask extends to 128);
    /// a wildcard MSB leaves them free (IEEE ==? sign/
    /// x-extension of the pattern to the operand width).
    fn wildcard_cmp(
        e: PropExpr,
        value: u128,
        mask: u128,
        width: u32,
        neg: bool,
    ) -> Prop {
        let msb_known = width > 0 && (mask >> (width - 1)) & 1 == 1;
        let full_mask = if msb_known && width < 128 {
            mask | (u128::MAX << width)
        } else {
            mask
        };
        Prop::ArithCmp {
            lhs: PropExpr::Bin(
                "&",
                Box::new(e),
                Box::new(PropExpr::SizedConst(full_mask as i128, 128, false)),
            ),
            op: if neg { "!=" } else { "==" },
            rhs: PropExpr::SizedConst(value as i128, width, false),
        }
    }

    fn parse_equality(&mut self) -> Result<SvVal, String> {
        // Pattern literal on the left: `4'b10x? ==? count`.
        if let Some(SvTok::Pattern(value, mask, width)) = self.peek().cloned() {
            self.pos += 1;
            let neg = if self.eat_punct("==?") {
                false
            } else if self.eat_punct("!=?") {
                true
            } else {
                return Err(
                    "wildcard pattern literal outside ==?/!=?/inside (named refusal; x/z/? digits are don't-care bits, not a value)"
                        .into(),
                );
            };
            let rhs = self.parse_relational()?;
            return Ok(SvVal::Prop(Self::wildcard_cmp(
                rhs.into_expr(),
                value,
                mask,
                width,
                neg,
            )));
        }
        let mut lhs = self.parse_relational()?;
        loop {
            // ===/!== are ==/!= in this 2-state model
            // (named boundary, module doc).
            let op = if self.eat_punct("===") || self.eat_punct("==") {
                "=="
            } else if self.eat_punct("!==") || self.eat_punct("!=") {
                "!="
            } else if self.peek_punct("==?") || self.peek_punct("!=?") {
                let neg = self.eat_punct("!=?");
                if !neg {
                    self.pos += 1; // ==?
                }
                match self.peek().cloned() {
                    Some(SvTok::Pattern(value, mask, width)) => {
                        self.pos += 1;
                        lhs = SvVal::Prop(Self::wildcard_cmp(
                            lhs.into_expr(),
                            value,
                            mask,
                            width,
                            neg,
                        ));
                        continue;
                    }
                    _ => {
                        return Err(
                            "wildcard equality ==?/!=? requires a pattern literal with x/z/? digits on one side (named refusal)"
                                .into(),
                        )
                    }
                }
            } else {
                break;
            };
            let rhs = self.parse_relational()?;
            lhs = SvVal::Prop(Prop::ArithCmp {
                lhs: lhs.into_expr(),
                op,
                rhs: rhs.into_expr(),
            });
        }
        Ok(lhs)
    }

    fn parse_relational(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_shift()?;
        loop {
            // `e inside {v, [lo:hi], pattern}` desugars
            // to the equality/range/masked disjunction.
            // A leaf named `inside` is the operator only
            // before a brace set.
            if self.peek_ident() == Some("inside")
                && matches!(
                    self.toks.get(self.pos + 1),
                    Some(SvTok::Punct("{"))
                )
            {
                self.pos += 2;
                let e = lhs.into_expr();
                let mut terms = Vec::new();
                if self.peek_punct("}") {
                    return Err(
                        "inside {} with an empty set (named refusal)".into()
                    );
                }
                loop {
                    if let Some(SvTok::Pattern(value, mask, width)) =
                        self.peek().cloned()
                    {
                        self.pos += 1;
                        terms.push(Self::wildcard_cmp(
                            e.clone(),
                            value,
                            mask,
                            width,
                            false,
                        ));
                    } else if self.eat_punct("[") {
                        let lo = self.parse_shift()?.into_expr();
                        self.expect_punct(":", "inside range [lo:hi]")?;
                        let hi = self.parse_shift()?.into_expr();
                        self.expect_punct("]", "inside range [lo:hi]")?;
                        terms.push(Prop::And(vec![
                            Prop::ArithCmp {
                                lhs: e.clone(),
                                op: ">=",
                                rhs: lo,
                            },
                            Prop::ArithCmp {
                                lhs: e.clone(),
                                op: "<=",
                                rhs: hi,
                            },
                        ]));
                    } else {
                        let item = self.parse_implies()?.into_expr();
                        terms.push(Prop::ArithCmp {
                            lhs: e.clone(),
                            op: "==",
                            rhs: item,
                        });
                    }
                    if self.eat_punct(",") {
                        if self.peek_punct("}") {
                            return Err(
                                "inside {..} trailing comma (named refusal)"
                                    .into(),
                            );
                        }
                        continue;
                    }
                    break;
                }
                self.expect_punct("}", "inside {..} set")?;
                lhs = SvVal::Prop(Prop::Or(terms));
                continue;
            }
            let op = if self.eat_punct("<=") {
                "<="
            } else if self.eat_punct(">=") {
                ">="
            } else if self.eat_punct("<") {
                "<"
            } else if self.eat_punct(">") {
                ">"
            } else {
                break;
            };
            let rhs = self.parse_shift()?;
            lhs = SvVal::Prop(Prop::ArithCmp {
                lhs: lhs.into_expr(),
                op,
                rhs: rhs.into_expr(),
            });
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_additive()?;
        loop {
            let op = if self.eat_punct(">>>") {
                ">>>"
            } else if self.eat_punct("<<") {
                "<<"
            } else if self.eat_punct(">>") {
                ">>"
            } else {
                break;
            };
            let rhs = self.parse_additive()?;
            lhs = SvVal::Expr(PropExpr::Bin(
                op,
                Box::new(lhs.into_expr()),
                Box::new(rhs.into_expr()),
            ));
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = if self.eat_punct("+") {
                "+"
            } else if self.eat_punct("-") {
                "-"
            } else {
                break;
            };
            let rhs = self.parse_multiplicative()?;
            lhs = SvVal::Expr(PropExpr::Bin(
                op,
                Box::new(lhs.into_expr()),
                Box::new(rhs.into_expr()),
            ));
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<SvVal, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = if self.eat_punct("*") {
                "*"
            } else if self.eat_punct("/") {
                "/"
            } else if self.eat_punct("%") {
                "%"
            } else {
                break;
            };
            let rhs = self.parse_unary()?;
            let rhs = rhs.into_expr();
            if op == "/" || op == "%" {
                if sv_const_fold(&rhs) == Some(0) {
                    return Err(
                        "division by const zero in property predicate (named refusal)"
                            .into(),
                    );
                }
                self.div_denoms.push(rhs.clone());
            }
            lhs = SvVal::Expr(PropExpr::Bin(
                op,
                Box::new(lhs.into_expr()),
                Box::new(rhs),
            ));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<SvVal, String> {
        if self.eat_punct("-") {
            let inner = self.parse_unary()?.into_expr();
            return Ok(SvVal::Expr(match sv_const_fold(&inner) {
                Some(v) => PropExpr::Const(-v),
                None => PropExpr::Neg(Box::new(inner)),
            }));
        }
        if self.eat_punct("+") {
            return self.parse_unary();
        }
        if self.eat_punct("~") {
            let inner = self.parse_unary()?.into_expr();
            return Ok(SvVal::Expr(PropExpr::BitNot(Box::new(inner))));
        }
        if self.eat_punct("!") {
            let inner = self.parse_unary()?;
            return Ok(SvVal::Prop(Prop::Not(Box::new(
                inner.into_prop(),
            ))));
        }
        for op in ["~&", "~|", "~^", "&", "|", "^"] {
            if self.eat_punct(op) {
                let inner = self.parse_unary()?.into_expr();
                let op: &'static str = match op {
                    "~&" => "~&",
                    "~|" => "~|",
                    "~^" => "~^",
                    "&" => "&",
                    "|" => "|",
                    _ => "^",
                };
                return Ok(SvVal::Expr(PropExpr::Reduce(
                    op,
                    Box::new(inner),
                )));
            }
        }
        self.parse_postfix()
    }

    /// Is the bracket group at `pos` a const family index
    /// `[3]` (vs a select)?
    fn bracket_is_family(&self, pos: usize) -> bool {
        matches!(self.toks.get(pos), Some(SvTok::Punct("[")))
            && matches!(self.toks.get(pos + 1), Some(SvTok::Int(_)))
            && matches!(self.toks.get(pos + 2), Some(SvTok::Punct("]")))
    }

    fn parse_postfix(&mut self) -> Result<SvVal, String> {
        let mut val = self.parse_primary()?;
        loop {
            if self.peek_punct("[") {
                self.pos += 1;
                let first = self.parse_implies()?.into_expr();
                let (lo, width) = if self.eat_punct(":") {
                    let lo_e = self.parse_implies()?.into_expr();
                    let hi = sv_const_fold(&first).ok_or_else(|| {
                        "part select x[hi:lo] bounds must be constant (named refusal; use indexed part select x[i +: w])"
                            .to_string()
                    })?;
                    let lo = sv_const_fold(&lo_e).ok_or_else(|| {
                        "part select x[hi:lo] bounds must be constant (named refusal; use indexed part select x[i +: w])"
                            .to_string()
                    })?;
                    if hi < lo {
                        return Err(format!(
                            "part select x[{hi}:{lo}] with hi < lo (named refusal)"
                        ));
                    }
                    let width = hi - lo + 1;
                    if width > 128 {
                        return Err(format!(
                            "part select width {width} exceeds 128 (named refusal)"
                        ));
                    }
                    (PropExpr::Const(lo), width as u32)
                } else if self.eat_punct("+:") || self.eat_punct("-:") {
                    let plus = matches!(
                        self.toks.get(self.pos - 1),
                        Some(SvTok::Punct("+:"))
                    );
                    let w_e = self.parse_implies()?.into_expr();
                    let width = sv_const_fold(&w_e).ok_or_else(|| {
                        "indexed part select width must be constant (named refusal)"
                            .to_string()
                    })?;
                    if !(1..=128).contains(&width) {
                        return Err(format!(
                            "indexed part select width {width} outside 1..=128 (named refusal)"
                        ));
                    }
                    let lo = if plus {
                        first
                    } else {
                        PropExpr::Bin(
                            "-",
                            Box::new(first),
                            Box::new(PropExpr::Const(width - 1)),
                        )
                    };
                    (lo, width as u32)
                } else {
                    (first, 1)
                };
                self.expect_punct("]", "select")?;
                val = SvVal::Expr(PropExpr::Select(
                    Box::new(val.into_expr()),
                    Box::new(lo),
                    width,
                ));
                continue;
            }
            if self.peek_punct(".") {
                // Field access on a leaf path was consumed
                // by parse_primary; here the base is an
                // expression.
                let member = match self.toks.get(self.pos + 1) {
                    Some(SvTok::Ident(id)) => id.clone(),
                    _ => String::new(),
                };
                return Err(format!(
                    ".{member} field/sequence method on an expression in an arithmetic predicate (named refusal)"
                ));
            }
            if self.peek_ident() == Some("as") {
                self.pos += 1;
                let ty = match self.peek() {
                    Some(SvTok::Ident(id)) => {
                        let ty = id.clone();
                        self.pos += 1;
                        ty
                    }
                    _ => {
                        return Err(
                            "cast without a type in arithmetic predicate (named refusal)"
                                .into(),
                        )
                    }
                };
                let (signed, width) = match ty.as_str() {
                    "u8" => (false, 8),
                    "i8" => (true, 8),
                    "u16" => (false, 16),
                    "i16" => (true, 16),
                    "u32" => (false, 32),
                    "i32" => (true, 32),
                    "u64" | "usize" => (false, 64),
                    "i64" | "isize" => (true, 64),
                    "u128" => (false, 128),
                    "i128" => (true, 128),
                    _ => {
                        return Err(format!(
                            "cast to `{ty}` in property arithmetic outside fragment (named refusal)"
                        ))
                    }
                };
                val = SvVal::Expr(PropExpr::Typed(
                    Box::new(val.into_expr()),
                    signed,
                    width,
                ));
                continue;
            }
            break;
        }
        Ok(val)
    }

    /// `$past(expr[, n[, enable[, @(posedge clk)]]])`
    /// and `$sampled(expr)` in arithmetic position.
    /// Depth is a constant expression 0..=128 (empty =
    /// 1); enable
    /// is a boolean expression; the clock argument
    /// must spell the single tick exactly.
    fn parse_sampled_fn(
        &mut self,
        name: &str,
    ) -> Result<SvVal, String> {
        self.expect_punct("(", name)?;
        if self.peek_punct(")") {
            return Err(format!("{name} with no argument (named refusal)"));
        }
        let inner = self.parse_implies()?;
        if name == "$sampled" {
            if self.peek_punct(",") {
                return Err(
                    "$sampled(expr, ..) extra argument (IEEE $sampled takes one argument, no clock argument; named refusal)".into(),
                );
            }
            self.expect_punct(")", "$sampled(expr)")?;
            return Ok(inner);
        }
        let mut depth: i128 = 1;
        let mut enable: Option<Prop> = None;
        if self.eat_punct(",") {
            if !self.peek_punct(",") && !self.peek_punct(")") {
                // Constant-expression depth (parameters
                // substitute before this parser runs).
                let e = self.parse_ternary()?.into_expr();
                depth = sv_const_fold(&e).ok_or_else(|| {
                    "$past depth is not a constant expression (named refusal; declare an in-block parameter/localparam or spell a literal)".to_string()
                })?;
            }
            if self.eat_punct(",") {
                if !self.peek_punct(",") && !self.peek_punct(")") {
                    enable = Some(self.parse_implies()?.into_prop());
                }
                if self.eat_punct(",") {
                    // Clock argument: exact @(posedge clk).
                    let ok = self.eat_punct("@")
                        && self.eat_punct("(")
                        && self.peek_ident() == Some("posedge")
                        && {
                            self.pos += 1;
                            self.peek_ident() == Some("clk")
                        }
                        && {
                            self.pos += 1;
                            self.eat_punct(")")
                        };
                    if !ok {
                        return Err(
                            "$past clock argument is not @(posedge clk) (single-tick clock only; named refusal)".into(),
                        );
                    }
                }
            }
        }
        if self.peek_punct(",") {
            return Err(
                "$past(expr, n, enable, clock, ..) too many arguments (named refusal)".into(),
            );
        }
        self.expect_punct(")", "$past(..)")?;
        if !(0..=128).contains(&depth) {
            return Err(format!(
                "$past(expr, {depth}) depth outside 0..=128 (named refusal)"
            ));
        }
        let expr = inner.into_expr();
        Ok(SvVal::Expr(match (depth, enable) {
            (0, _) => expr,
            (n, None) => PropExpr::Past(Box::new(expr), n as u32),
            (n, Some(en)) => {
                PropExpr::PastEnabled(Box::new(expr), n as u32, Box::new(en))
            }
        }))
    }

    fn parse_primary(&mut self) -> Result<SvVal, String> {
        match self.peek().cloned() {
            Some(SvTok::Int(v)) => {
                self.pos += 1;
                Ok(SvVal::Expr(PropExpr::Const(v)))
            }
            Some(SvTok::Sized(v, w, signed)) => {
                self.pos += 1;
                Ok(SvVal::Expr(PropExpr::SizedConst(v, w, signed)))
            }
            Some(SvTok::Punct("(")) => {
                self.pos += 1;
                let v = self.parse_implies()?;
                self.expect_punct(")", "parenthesized expression")?;
                Ok(v)
            }
            Some(SvTok::Ident(name)) => {
                self.pos += 1;
                match name.as_str() {
                    "true" => return Ok(SvVal::Prop(Prop::And(vec![]))),
                    "false" => return Ok(SvVal::Prop(Prop::Or(vec![]))),
                    "inside"
                        if matches!(
                            self.toks.get(self.pos),
                            Some(SvTok::Punct("{"))
                        ) =>
                    {
                        return Err(
                            "inside {..} without a left operand (named refusal; spell e inside {..})"
                                .into(),
                        )
                    }
                    "forall" | "exists" => {
                        return Err(format!(
                            "{name} quantification inside an arithmetic predicate (use the sva! bounded forall/exists form; named refusal)"
                        ))
                    }
                    _ => {}
                }
                if name == "$past" || name == "$sampled" {
                    return self.parse_sampled_fn(&name);
                }
                if name == "countones" || name == "$countones" {
                    self.expect_punct("(", "$countones(expr)")?;
                    if self.peek_punct(")") {
                        return Err(
                            "$countones with no argument (named refusal)"
                                .into(),
                        );
                    }
                    let inner = self.parse_implies()?.into_expr();
                    if self.peek_punct(",") {
                        return Err(
                            "$countones(expr, ..) extra argument (IEEE $countones takes one argument, no clock argument; named refusal)"
                                .into(),
                        );
                    }
                    self.expect_punct(")", "$countones(expr)")?;
                    return Ok(SvVal::Expr(PropExpr::CountOnes(
                        Box::new(inner),
                    )));
                }
                // Sampled-value / bit system functions over
                // an expression operand, optional exact
                // clock argument @(posedge clk).
                if let Some(kind) = match name.as_str() {
                    "$rose" => Some(SysFn::Rose),
                    "$fell" => Some(SysFn::Fell),
                    "$stable" => Some(SysFn::Stable),
                    "$changed" => Some(SysFn::Changed),
                    "$onehot" => Some(SysFn::OneHot),
                    "$onehot0" => Some(SysFn::OneHot0),
                    "$isunknown" => Some(SysFn::IsUnknown),
                    _ => None,
                } {
                    self.expect_punct("(", kind.name())?;
                    if self.peek_punct(")") {
                        return Err(format!(
                            "{} with no argument (named refusal)",
                            kind.name()
                        ));
                    }
                    let inner = self.parse_implies()?.into_expr();
                    if self.eat_punct(",") {
                        let ok = self.eat_punct("@")
                            && self.eat_punct("(")
                            && self.peek_ident() == Some("posedge")
                            && {
                                self.pos += 1;
                                self.peek_ident() == Some("clk")
                            }
                            && {
                                self.pos += 1;
                                self.eat_punct(")")
                            };
                        if !ok {
                            return Err(format!(
                                "{}(expr, clock) clock argument is not @(posedge clk) (single-tick clock only; named refusal)",
                                kind.name()
                            ));
                        }
                    }
                    if self.peek_punct(",") {
                        return Err(format!(
                            "{}(expr, clock, ..) too many arguments (named refusal)",
                            kind.name()
                        ));
                    }
                    self.expect_punct(")", kind.name())?;
                    return Ok(SvVal::Prop(Prop::SysFn(
                        kind,
                        Box::new(inner),
                    )));
                }
                if name.starts_with('$') {
                    return Err(format!(
                        "system function/task {name} in an arithmetic predicate (named refusal)"
                    ));
                }
                if self.peek_punct("(") {
                    if self.specs.get(&name).is_some() {
                        return self.parse_spec_call(&name);
                    }
                    return Err(format!(
                        "function call `{name}(..)` in a predicate (only in-block spec calls; named refusal)"
                    ));
                }
                // Leaf path: ident (.ident | [const])*
                let mut leaf = name.clone();
                loop {
                    if self.peek_punct(".") {
                        match self.toks.get(self.pos + 1) {
                            Some(SvTok::Ident(id))
                                if !matches!(
                                    id.as_str(),
                                    "triggered" | "matched" | "ended"
                                ) =>
                            {
                                leaf = format!("{leaf}.{id}");
                                self.pos += 2;
                            }
                            Some(SvTok::Ident(id)) => {
                                return Err(format!(
                                    ".{id} sequence method in an arithmetic predicate (named refusal)"
                                ))
                            }
                            _ => break,
                        }
                    } else if self.bracket_is_family(self.pos) {
                        if let Some(SvTok::Int(k)) =
                            self.toks.get(self.pos + 1)
                        {
                            if *k < 0 {
                                return Err(format!(
                                    "bad family index [{k}] (named refusal)"
                                ));
                            }
                            leaf = format!("{leaf}[{k}]");
                            self.pos += 3;
                        }
                    } else {
                        break;
                    }
                }
                let leaf = leaf
                    .strip_prefix("self.")
                    .unwrap_or(&leaf)
                    .to_string();
                Ok(SvVal::Expr(PropExpr::Leaf(leaf)))
            }
            Some(SvTok::Pattern(..)) => Err(
                "wildcard pattern literal outside ==?/!=?/inside (named refusal; x/z/? digits are don't-care bits, not a value)"
                    .into(),
            ),
            Some(SvTok::Punct("{")) => {
                self.pos += 1;
                // Streaming concatenation
                // {>>[slice]{..}} / {<<[slice]{..}}
                // (IEEE 1800 11.4.14): optional slice
                // size is a constant expression or a
                // simple type name; default 1 bit.
                if self.peek_punct(">>") || self.peek_punct("<<") {
                    let reverse = self.peek_punct("<<");
                    self.pos += 1;
                    let slice = if self.peek_punct("{") {
                        1
                    } else if let Some(w) = match self.peek_ident() {
                        Some("bit" | "logic" | "reg") => Some(1),
                        Some("byte") => Some(8),
                        Some("shortint") => Some(16),
                        Some("int" | "integer") => Some(32),
                        Some("longint" | "time") => Some(64),
                        Some(
                            "shortreal" | "real" | "realtime",
                        ) => {
                            return Err(
                                "streaming concatenation slice size of non-integer type (named refusal; spell a constant slice size in bits)"
                                    .into(),
                            )
                        }
                        _ => None,
                    } {
                        self.pos += 1;
                        w
                    } else {
                        let e = self.parse_implies()?.into_expr();
                        match sv_const_fold(&e) {
                            Some(v) if (1..=128).contains(&v) => {
                                v as u32
                            }
                            Some(v) => {
                                return Err(format!(
                                    "streaming concatenation slice size {v} outside 1..=128 (IEEE: zero/negative slice size is an error; named refusal)"
                                ))
                            }
                            None => {
                                return Err(
                                    "streaming concatenation slice size is not a constant expression (declare an in-block parameter/localparam or spell a literal/simple type; named refusal)"
                                        .into(),
                                )
                            }
                        }
                    };
                    self.expect_punct(
                        "{",
                        "streaming concatenation operand list {..}",
                    )?;
                    if self.peek_punct("}") {
                        return Err(
                            "streaming concatenation with an empty operand list (named refusal)"
                                .into(),
                        );
                    }
                    let operands = self.parse_concat_operands()?;
                    self.expect_punct(
                        "}",
                        "streaming concatenation operand list {..}",
                    )?;
                    self.expect_punct(
                        "}",
                        "streaming concatenation {>>[slice]{..}}",
                    )?;
                    if operands.is_empty() {
                        return Err(
                            "streaming concatenation with no operands after replication expansion (named refusal)"
                                .into(),
                        );
                    }
                    return Ok(SvVal::Expr(PropExpr::StreamConcat(
                        reverse, slice, operands,
                    )));
                }
                if self.peek_punct("}") {
                    return Err(
                        "empty concatenation {} (named refusal)".into()
                    );
                }
                let operands = self.parse_concat_operands()?;
                self.expect_punct("}", "concatenation {..}")?;
                if operands.is_empty() {
                    return Err(
                        "concatenation {..} with no operands after replication expansion (named refusal)"
                            .into(),
                    );
                }
                Ok(SvVal::Expr(PropExpr::Concat(operands)))
            }
            other => Err(format!(
                "expected an operand in arithmetic predicate, got {other:?} (named refusal)"
            )),
        }
    }

    /// Concatenation operand list after `{`, up to the
    /// closing `}` (not consumed). Replication
    /// `{n{..}}` expands to n copies (count cap 64,
    /// expanded operand cap 256, named refusals).
    fn parse_concat_operands(&mut self) -> Result<Vec<PropExpr>, String> {
        let mut operands = Vec::new();
        loop {
            let replication = match (
                self.peek().cloned(),
                self.toks.get(self.pos + 1),
            ) {
                (Some(SvTok::Int(n)), Some(SvTok::Punct("{"))) => Some(n),
                _ => None,
            };
            if let Some(n) = replication {
                if !(0..=64).contains(&n) {
                    return Err(format!(
                        "replication count {n} outside 0..=64 (named refusal)"
                    ));
                }
                self.pos += 2;
                if self.peek_punct("}") {
                    return Err(
                        "replication {n{}} with an empty operand list (named refusal)"
                            .into(),
                    );
                }
                let inner = self.parse_concat_operands()?;
                self.expect_punct("}", "replication {n{..}}")?;
                if operands.len() + inner.len() * n as usize > 256 {
                    return Err(
                        "replication expansion exceeds 256 operands (named refusal)"
                            .into(),
                    );
                }
                for _ in 0..n {
                    operands.extend(inner.iter().cloned());
                }
            } else {
                let operand = self.parse_implies()?.into_expr();
                if matches!(operand, PropExpr::Const(_))
                    || (sv_const_fold(&operand).is_some()
                        && operand.static_width().is_none())
                {
                    return Err(
                        "unsized constant operand in concatenation {..} (IEEE requires sized operands; spell a sized literal; named refusal)"
                            .into(),
                    );
                }
                operands.push(operand);
            }
            if self.peek_ident() == Some("with") {
                return Err(
                    "streaming concatenation `with [..]` array-range clause (dynamic-array streaming; fixed-width operands only; named refusal)"
                        .into(),
                );
            }
            if self.eat_punct(",") {
                if self.peek_punct("}") {
                    return Err(
                        "concatenation {..} trailing comma (named refusal)"
                            .into(),
                    );
                }
                continue;
            }
            break;
        }
        Ok(operands)
    }

    fn parse_spec_call(&mut self, name: &str) -> Result<SvVal, String> {
        let def = self.specs.get(name).expect("checked by caller").clone();
        if def.has_refinement() {
            return Err(format!(
                "dependent-type spec `{name}` in property (invariant obligations discharge in contracts, not on the property surface; named refusal)"
            ));
        }
        if self.spec_stack.iter().any(|n| n == name) {
            return Err(format!(
                "recursive spec `{name}` in property (expansion cycle {} -> {name}; named refusal)",
                self.spec_stack.join(" -> ")
            ));
        }
        if self.spec_stack.len() >= MAX_SPEC_DEPTH {
            return Err(format!(
                "spec expansion depth cap {MAX_SPEC_DEPTH} exceeded at `{name}` in property (named refusal)"
            ));
        }
        self.expect_punct("(", "spec call")?;
        let mut args = Vec::new();
        if !self.peek_punct(")") {
            loop {
                args.push(self.parse_implies()?.into_expr());
                if !self.eat_punct(",") {
                    break;
                }
            }
        }
        self.expect_punct(")", "spec call")?;
        if args.len() != def.params.len() {
            return Err(format!(
                "spec `{name}` takes {} argument(s), got {} (named refusal)",
                def.params.len(),
                args.len()
            ));
        }
        let subst: BTreeMap<String, PropExpr> = def
            .params
            .iter()
            .map(|(pname, _)| pname.clone())
            .zip(args)
            .collect();
        self.spec_stack.push(name.to_string());
        let result = if def.ret == SpecParamTy::Bool {
            parse_prop_inner(&def.body, self.specs, &mut self.spec_stack, &[])
                .map(|p| SvVal::Prop(subst_prop(&p, &subst)))
        } else {
            parse_prop_expr(&def.body, self.specs, &mut self.spec_stack, &[])
                .and_then(|e| {
                    let inner = subst_prop_expr(&e, &subst);
                    match def.ret {
                        SpecParamTy::Int { width, signed } => Ok(SvVal::Expr(
                            PropExpr::Typed(Box::new(inner), signed, width),
                        )),
                        SpecParamTy::Bool => unreachable!(),
                        SpecParamTy::Data { source, .. } => Err(format!(
                            "datatype spec returning `{source}` in property arithmetic (named refusal; datatype specs discharge in contracts)"
                        )),
                    }
                })
        };
        self.spec_stack.pop();
        result.map_err(|e| format!("in spec `{name}`: {e}"))
    }
}

/// Does this predicate text carry an SV-only expression
/// marker (bitwise/reduction/shift-arithmetic/ternary/
/// select/sized literal), routing it to the SV parser
/// instead of the Rust-shaped syn parser?
fn sv_expr_marker(text: &str) -> bool {
    if text.contains("$past")
        || text.contains("$sampled")
        || text.contains("$rose")
        || text.contains("$fell")
        || text.contains("$stable")
        || text.contains("$changed")
        || text.contains("$onehot")
        || text.contains("$countones")
        || text.contains("$isunknown")
        || text.contains("===")
        || text.contains("!==")
        || text.contains("==?")
        || text.contains("!=?")
        || text.contains('{')
        || text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|w| w == "inside")
    {
        return true;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '~' | '?' | '\'' | '^' => return true,
            '&' => {
                if chars.get(i + 1) != Some(&'&') {
                    return true;
                }
                i += 1;
            }
            '|' => {
                let next = chars.get(i + 1);
                if next != Some(&'|') && next != Some(&'-') && next != Some(&'=')
                {
                    return true;
                }
                i += 1;
            }
            '>' => {
                if chars.get(i + 1) == Some(&'>')
                    && chars.get(i + 2) == Some(&'>')
                {
                    return true;
                }
            }
            '<' => {
                if chars.get(i + 1) == Some(&'<')
                    && chars.get(i + 2) == Some(&'<')
                {
                    return true;
                }
            }
            '[' => {
                // Select: colon inside, non-literal index,
                // or a bracket after a parenthesized base.
                if i > 0 && chars[i - 1] == ')' {
                    return true;
                }
                let mut j = i + 1;
                let mut inner = String::new();
                while j < chars.len() && chars[j] != ']' {
                    inner.push(chars[j]);
                    j += 1;
                }
                let inner = inner.trim();
                if inner.contains(':')
                    || !(inner.chars().all(|c| c.is_ascii_digit())
                        && !inner.is_empty())
                {
                    return true;
                }
                i = j;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn parse_sv_prop_str(
    text: &str,
    specs: &SpecRegistry,
) -> Result<Prop, String> {
    let toks = sv_lex(text)?;
    let mut parser = SvExprParser {
        toks,
        pos: 0,
        specs,
        spec_stack: Vec::new(),
        div_denoms: Vec::new(),
    };
    parser.parse_top()
}

/// Parse a property predicate from source text (the `sva!`
/// arithmetic-predicate path: the macro expands in-block
/// specs by token substitution and hands the comparison
/// text here, so division-guard and census rules are the
/// same as the attribute surface). Text carrying an
/// SV-only expression marker (bitwise/reduction/ternary/
/// select/sized literal) parses at SV precedence through
/// the SV expression parser; older forms keep the
/// Rust-shaped syn path.
pub fn parse_prop_str(text: &str, specs: &SpecRegistry) -> Result<Prop, String> {
    if sv_expr_marker(text) {
        return parse_sv_prop_str(text, specs);
    }
    let expr: syn::Expr =
        syn::parse_str(text).map_err(|e| format!("property parse: {e}"))?;
    parse_prop_with_specs(&expr, specs)
}

/// Parse a property-case scrutinee / item arithmetic
/// expression from text (the sva! surface collects the
/// tokens and emits this call, mirroring
/// `parse_prop_str` for arithmetic predicates).
pub fn parse_case_expr_str(text: &str) -> Result<PropExpr, String> {
    if sv_expr_marker(text) {
        let toks = sv_lex(text)?;
        let specs = SpecRegistry::default();
        let mut parser = SvExprParser {
            toks,
            pos: 0,
            specs: &specs,
            spec_stack: Vec::new(),
            div_denoms: Vec::new(),
        };
        let v = parser.parse_implies()?;
        if parser.pos != parser.toks.len() {
            return Err(format!(
                "trailing tokens in case expression: {:?} (named refusal)",
                parser.peek()
            ));
        }
        if !parser.div_denoms.is_empty() {
            return Err(
                "division/remainder in property case expression/item (named refusal; guarded division has no case spelling)"
                    .into(),
            );
        }
        return Ok(v.into_expr());
    }
    let expr: syn::Expr =
        syn::parse_str(text).map_err(|e| format!("case expression parse: {e}"))?;
    parse_prop_expr(
        &expr,
        &SpecRegistry::default(),
        &mut Vec::new(),
        &[],
    )
}

/// Leaf path name for property arithmetic: `count`,
/// `self.count`, `req[0].valid`, `push_req.valid`.
fn prop_leaf_path(e: &syn::Expr) -> Option<String> {
    fn path_of(e: &syn::Expr) -> Option<String> {
        match e {
            syn::Expr::Path(p) => {
                Some(p.path.segments.last().unwrap().ident.to_string())
            }
            syn::Expr::Field(f) => {
                let base = path_of(&f.base)?;
                if let syn::Member::Named(id) = &f.member {
                    Some(format!("{base}.{}", id))
                } else {
                    None
                }
            }
            syn::Expr::Index(ix) => {
                let base = path_of(&ix.expr)?;
                let k = const_int(&ix.index).ok()?;
                Some(format!("{base}[{k}]"))
            }
            syn::Expr::Paren(p) => path_of(&p.expr),
            syn::Expr::Group(g) => path_of(&g.expr),
            _ => None,
        }
    }
    let name = path_of(e)?;
    Some(name.strip_prefix("self.").unwrap_or(&name).to_string())
}

/// Collect syntactic division guards from a property
/// predicate, mirroring contract lowering: nonzero test as
/// an `&&` conjunct, zero test as an `||` disjunct. The
/// property surface has no obligation channel, so an
/// unguarded dynamic division refuses by name at parse.
fn collect_prop_guards(
    e: &syn::Expr,
    specs: &SpecRegistry,
    spec_stack: &mut Vec<String>,
) -> Vec<PropExpr> {
    fn is_zero(e: &syn::Expr) -> bool {
        matches!(const_int(e), Ok(0))
    }
    fn is_one(e: &syn::Expr) -> bool {
        matches!(const_int(e), Ok(1))
    }
    fn test_denom(e: &syn::Expr, nonzero: bool) -> Option<syn::Expr> {
        match e {
            syn::Expr::Paren(p) => test_denom(&p.expr, nonzero),
            syn::Expr::Group(g) => test_denom(&g.expr, nonzero),
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Not(_)) => {
                test_denom(&u.expr, !nonzero)
            }
            syn::Expr::Binary(b) => {
                use syn::BinOp::*;
                match (b.op, nonzero) {
                    (Ne(_), true) | (Eq(_), false) => {
                        if is_zero(&b.right) {
                            Some((*b.left).clone())
                        } else if is_zero(&b.left) {
                            Some((*b.right).clone())
                        } else {
                            None
                        }
                    }
                    (Gt(_), true) if is_zero(&b.right) => Some((*b.left).clone()),
                    (Lt(_), true) if is_zero(&b.left) => Some((*b.right).clone()),
                    (Ge(_), true) if is_one(&b.right) => Some((*b.left).clone()),
                    (Le(_), true) if is_one(&b.left) => Some((*b.right).clone()),
                    _ => None,
                }
            }
            _ => None,
        }
    }
    let mut out = Vec::new();
    fn walk(
        e: &syn::Expr,
        specs: &SpecRegistry,
        spec_stack: &mut Vec<String>,
        out: &mut Vec<PropExpr>,
    ) {
        match e {
            syn::Expr::Paren(p) => walk(&p.expr, specs, spec_stack, out),
            syn::Expr::Group(g) => walk(&g.expr, specs, spec_stack, out),
            syn::Expr::Unary(u) => walk(&u.expr, specs, spec_stack, out),
            syn::Expr::Binary(b) => {
                let nonzero = match b.op {
                    syn::BinOp::And(_) => Some(true),
                    syn::BinOp::Or(_) => Some(false),
                    _ => None,
                };
                if let Some(nonzero) = nonzero {
                    for side in [&b.left, &b.right] {
                        if let Some(denom) = test_denom(side, nonzero) {
                            if let Ok(parsed) =
                                parse_prop_expr(&denom, specs, spec_stack, &[])
                            {
                                if !out.contains(&parsed) {
                                    out.push(parsed);
                                }
                            }
                        }
                    }
                }
                walk(&b.left, specs, spec_stack, out);
                walk(&b.right, specs, spec_stack, out);
            }
            syn::Expr::Call(c) => {
                for a in &c.args {
                    walk(a, specs, spec_stack, out);
                }
            }
            _ => {}
        }
    }
    walk(e, specs, spec_stack, &mut out);
    out
}

/// Parse an arithmetic expression in a property/invariant
/// predicate (Tier 2): leaves, constants, `+`/`-`/`*`,
/// guarded `/`/`%`, negation, casts (signedness/width),
/// and value-spec calls expanded by substitution with the
/// declared return signedness/width as context. A predicate
/// spec in arithmetic position, an unguarded dynamic
/// division, and a const-zero divisor refuse by name.
fn parse_prop_expr(
    e: &syn::Expr,
    specs: &SpecRegistry,
    spec_stack: &mut Vec<String>,
    guards: &[PropExpr],
) -> Result<PropExpr, String> {
    match e {
        syn::Expr::Paren(p) => parse_prop_expr(&p.expr, specs, spec_stack, guards),
        syn::Expr::Group(g) => parse_prop_expr(&g.expr, specs, spec_stack, guards),
        syn::Expr::Lit(_) => Ok(PropExpr::Const(const_int(e)?)),
        syn::Expr::Path(_) | syn::Expr::Field(_) => match prop_leaf_path(e) {
            Some(name) => Ok(PropExpr::Leaf(name)),
            None => Err("leaf path form in property arithmetic".to_string()),
        },
        syn::Expr::Index(ix) => {
            // Const index on a leaf path is the family
            // index; a non-const index is a bit select.
            if let Some(name) = prop_leaf_path(e) {
                return Ok(PropExpr::Leaf(name));
            }
            let base = parse_prop_expr(&ix.expr, specs, spec_stack, guards)?;
            let lo = parse_prop_expr(&ix.index, specs, spec_stack, guards)?;
            Ok(PropExpr::Select(Box::new(base), Box::new(lo), 1))
        }
        syn::Expr::Reference(r) => Ok(PropExpr::Reduce(
            "&",
            Box::new(parse_prop_expr(&r.expr, specs, spec_stack, guards)?),
        )),
        syn::Expr::Unary(u) => match u.op {
            syn::UnOp::Neg(_) => {
                if let Ok(v) = const_int(e) {
                    return Ok(PropExpr::Const(v));
                }
                Ok(PropExpr::Neg(Box::new(parse_prop_expr(
                    &u.expr,
                    specs,
                    spec_stack,
                    guards,
                )?)))
            }
            syn::UnOp::Not(_) => Ok(PropExpr::BitNot(Box::new(parse_prop_expr(
                &u.expr,
                specs,
                spec_stack,
                guards,
            )?))),
            _ => Err("unary op in property arithmetic".to_string()),
        },
        syn::Expr::Cast(c) => {
            let ty = match &*c.ty {
                syn::Type::Path(p) => p
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let (signed, width) = match ty.as_str() {
                "u8" => (false, 8),
                "i8" => (true, 8),
                "u16" => (false, 16),
                "i16" => (true, 16),
                "u32" => (false, 32),
                "i32" => (true, 32),
                "u64" | "usize" => (false, 64),
                "i64" | "isize" => (true, 64),
                "u128" => (false, 128),
                "i128" => (true, 128),
                _ => {
                    return Err(format!(
                        "cast to `{ty}` in property arithmetic outside fragment (named refusal)"
                    ))
                }
            };
            Ok(PropExpr::Typed(
                Box::new(parse_prop_expr(&c.expr, specs, spec_stack, guards)?),
                signed,
                width,
            ))
        }
        syn::Expr::Binary(b) => {
            use syn::BinOp::*;
            let op = match b.op {
                Add(_) => "+",
                Sub(_) => "-",
                Mul(_) => "*",
                Div(_) => "/",
                Rem(_) => "%",
                BitAnd(_) => "&",
                BitOr(_) => "|",
                BitXor(_) => "^",
                Shl(_) => "<<",
                Shr(_) => ">>",
                _ => {
                    return Err(
                        "binary op in property arithmetic outside fragment (named refusal)"
                            .to_string(),
                    )
                }
            };
            let lhs = parse_prop_expr(&b.left, specs, spec_stack, guards)?;
            let rhs = parse_prop_expr(&b.right, specs, spec_stack, guards)?;
            if op == "/" || op == "%" {
                match &rhs {
                    PropExpr::Const(0) => {
                        return Err(
                            "division by const zero in property predicate (named refusal)"
                                .to_string(),
                        )
                    }
                    PropExpr::Const(_) => {}
                    denom if guards.contains(denom) => {}
                    _ => {
                        return Err(
                            "unguarded dynamic division in property/invariant predicate: guard the denominator nonzero in the predicate (d != 0 && x / d == q), use a const divisor, or state it in a contract/spec predicate where the guard is a named obligation (named refusal)"
                                .to_string(),
                        )
                    }
                }
            }
            Ok(PropExpr::Bin(op, Box::new(lhs), Box::new(rhs)))
        }
        syn::Expr::Call(c) => {
            let fname = match &*c.func {
                syn::Expr::Path(p) => {
                    p.path.segments.last().unwrap().ident.to_string()
                }
                _ => return Err("call form in property arithmetic".to_string()),
            };
            if fname == "__ratchet_past" {
                // Lowering of a local-variable capture
                // (see PropExpr::Past); not a user
                // surface.
                if c.args.len() != 2 {
                    return Err(
                        "__ratchet_past(expr, n) takes 2 arguments (named refusal)"
                            .to_string(),
                    );
                }
                let n = const_int(&c.args[1])?;
                if !(0..=128).contains(&n) {
                    return Err(format!(
                        "$past(expr, {n}) depth outside 0..=128 (named refusal)"
                    ));
                }
                let inner =
                    parse_prop_expr(&c.args[0], specs, spec_stack, guards)?;
                return Ok(PropExpr::Past(Box::new(inner), n as u32));
            }
            if fname == "countones" {
                if c.args.len() != 1 {
                    return Err(format!(
                        "countones(expr) takes 1 argument, got {} (named refusal)",
                        c.args.len()
                    ));
                }
                let expr = match prop_leaf_path(&c.args[0]) {
                    Some(leaf) => PropExpr::Leaf(leaf),
                    None => parse_prop_expr(
                        &c.args[0],
                        specs,
                        spec_stack,
                        guards,
                    )
                    .map_err(|e| {
                        format!(
                            "countones argument is not an expression operand (named refusal): {e}"
                        )
                    })?,
                };
                return Ok(PropExpr::CountOnes(Box::new(expr)));
            }
            let Some(def) = specs.get(&fname) else {
                return Err(format!(
                    "call `{fname}` in property arithmetic is not a #[spec] value helper (named refusal)"
                ));
            };
            if def.has_refinement() {
                return Err(format!(
                    "dependent-type spec `{fname}` in property (invariant obligations discharge in contracts, not on the property surface; named refusal)"
                ));
            }
            if def.ret == SpecParamTy::Bool {
                return Err(format!(
                    "predicate spec `{fname}` used as a value in property arithmetic (named refusal)"
                ));
            }
            if spec_stack.iter().any(|n| n == &fname) {
                return Err(format!(
                    "recursive spec `{fname}` in property (expansion cycle {} -> {fname}; named refusal)",
                    spec_stack.join(" -> ")
                ));
            }
            if spec_stack.len() >= MAX_SPEC_DEPTH {
                return Err(format!(
                    "spec expansion depth cap {MAX_SPEC_DEPTH} exceeded at `{fname}` in property (named refusal)"
                ));
            }
            if c.args.len() != def.params.len() {
                return Err(format!(
                    "spec `{fname}` takes {} argument(s), got {} (named refusal)",
                    def.params.len(),
                    c.args.len()
                ));
            }
            let subst: BTreeMap<String, syn::Expr> = def
                .params
                .iter()
                .map(|(pname, _)| pname.clone())
                .zip(c.args.iter().cloned())
                .collect();
            let expanded = substitute_params(&def.body, &subst);
            spec_stack.push(fname.clone());
            let inner = parse_prop_expr(&expanded, specs, spec_stack, guards)
                .map_err(|e| format!("in spec `{fname}`: {e}"));
            spec_stack.pop();
            let inner = inner?;
            match def.ret {
                SpecParamTy::Int { width, signed } => {
                                        Ok(PropExpr::Typed(Box::new(inner), signed, width))
                }
                SpecParamTy::Bool => unreachable!(),
                SpecParamTy::Data { source, .. } => Err(format!(
                    "datatype spec returning `{source}` in property arithmetic (named refusal; datatype specs discharge in contracts)"
                )),
            }
        }
        other => Err(format!(
            "expression form in property arithmetic outside fragment: {} (named refusal)",
            quote::ToTokens::to_token_stream(other)
        )),
    }
}
