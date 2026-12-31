//! Environment composition: many sub-envs under one root without
//! hand-rolling a wrapper `Component` per level.
//!
//! The census failure this closes: a top env with several
//! sub-envs (one per interface/block) where only one was a real
//! `Component` and the rest were plain structs driven ad hoc —
//! so phases, scoped knobs, scoped RNG streams, and report paths
//! only worked for one of them. [`Env`] is a `Component` that
//! owns named sub-envs and registers them as children in
//! `build`; every sub-env then gets the full phase walk
//! (build/connect/runtime/extract/check/report), a dotted
//! `ctx.path()`, `knob_*_scoped` per-instance overrides, and
//! `ctx.rng_scoped` streams that do not collide between
//! same-named agents in different sub-envs. `Env` nests: a
//! sub-env may itself be an `Env`.
//!
//! Names are validated at `build`: empty, dotted, or duplicate
//! child names are named errors and the offending child is
//! skipped (the same check now guards plain `Children::add`
//! registrations in the executor, since duplicate paths make
//! knob/RNG/report attribution ambiguous).

use crate::executor::{Children, Component, Ctx};

/// A composing environment: named sub-envs registered as
/// children. Builder style; consume as the root of `run_test`
/// or register as a child of another env.
#[derive(Default)]
pub struct Env {
    subs: Vec<(String, Box<dyn Component>)>,
}

impl Env {
    pub fn new() -> Env {
        Env::default()
    }

    /// Add one named sub-env. Registration order is phase-entry
    /// (spawn) order.
    pub fn add(mut self, name: &str, comp: impl Component + 'static) -> Env {
        self.subs.push((name.to_string(), Box::new(comp)));
        self
    }

    /// Add an already-boxed sub-env (heterogeneous `dyn` slot).
    pub fn add_boxed(mut self, name: &str, comp: Box<dyn Component>) -> Env {
        self.subs.push((name.to_string(), comp));
        self
    }

    /// Add a homogeneous family as `{prefix}0`, `{prefix}1`, … —
    /// the per-lane/per-port agent array case. Names are stable
    /// under appending more instances at the end.
    pub fn add_indexed<C: Component + 'static>(
        mut self,
        prefix: &str,
        comps: impl IntoIterator<Item = C>,
    ) -> Env {
        for (i, comp) in comps.into_iter().enumerate() {
            self.subs.push((format!("{prefix}{i}"), Box::new(comp)));
        }
        self
    }

    pub fn len(&self) -> usize {
        self.subs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.subs.is_empty()
    }

    /// Sub-env names in registration order.
    pub fn names(&self) -> Vec<&str> {
        self.subs.iter().map(|(n, _)| n.as_str()).collect()
    }
}

impl Component for Env {
    fn build(&mut self, _ctx: &Ctx, children: &mut Children) {
        for (name, comp) in self.subs.drain(..) {
            children.add_boxed(&name, comp);
        }
    }
}
