//! Declarative constrained-random stimulus (grill G3, now
//! unblocked): adapter from `ratchet-formal`'s CRG sampler
//! (`Randomizer`: rand/randc/dist/soft/solve-before, hard
//! constraints over the formal `Expr` surface, SMT pin-dropping
//! with legality self-check) into this crate's [`Generator`]
//! slot, so sequences/coverage-driven generation consume
//! declarative stimulus exactly like constructive generators.
//!
//! Requires the single host z3 at runtime (env.smt_eval in
//! the WHAT shell; no second solver). Solver absence and
//! contradictory constraints are named `CrgError`s from
//! [`CrgGenerator::try_gen`]; the infallible [`Generator`]
//! interface panics with that name, matching `FilterGen`.
//! Same seed + constraints + engine replays bit-exact.

use std::collections::BTreeMap;

pub use ratchet_formal::crg::{
    cmp, implies, inside, CrgError, Dist, RandKind, RandVar, Randomizer, SampleStats,
};
pub use ratchet_formal::Expr;

use crate::stimulus::{Generator, Rng};

type Decode<T> = Box<dyn FnMut(&BTreeMap<String, u128>) -> T>;

/// A declarative generator: CRG `Randomizer` + decode from the
/// sampled variable map into the transaction type.
pub struct CrgGenerator<T> {
    randomizer: Randomizer,
    decode: Decode<T>,
    inline: Vec<(String, Expr)>,
}

impl<T> CrgGenerator<T> {
    pub fn new(
        randomizer: Randomizer,
        decode: impl FnMut(&BTreeMap<String, u128>) -> T + 'static,
    ) -> Self {
        CrgGenerator {
            randomizer,
            decode: Box::new(decode),
            inline: Vec::new(),
        }
    }

    /// SV `randomize() with {}`: extra inline constraints applied
    /// to every draw.
    pub fn with_inline(mut self, name: &str, expr: Expr) -> Self {
        self.inline.push((name.to_string(), expr));
        self
    }

    pub fn try_gen(&mut self) -> Result<T, CrgError> {
        let sample = if self.inline.is_empty() {
            self.randomizer.randomize()?
        } else {
            self.randomizer.randomize_with(&self.inline)?
        };
        Ok((self.decode)(&sample))
    }

    pub fn stats(&self) -> &SampleStats {
        &self.randomizer.stats
    }

    pub fn randomizer_mut(&mut self) -> &mut Randomizer {
        &mut self.randomizer
    }
}

impl<T> Generator<T> for CrgGenerator<T> {
    /// The CRG sampler carries its own seed (set at
    /// `Randomizer::new`); the sequence RNG is not consumed, so
    /// replay is seed + constraints + engine.
    fn gen(&mut self, _rng: &mut Rng) -> T {
        match self.try_gen() {
            Ok(item) => item,
            Err(e) => panic!("CrgGenerator: {e}"),
        }
    }
}
