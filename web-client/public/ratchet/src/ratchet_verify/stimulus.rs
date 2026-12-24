//! Seeded constructive stimulus (MVP spec §7, grill G3).
//!
//! The RNG algorithm is fixed by spec — SplitMix64 seeding into
//! xoshiro256** — so a seed means the same stimulus across versions.
//! Seed streams fork by name, so adding an agent does not reshuffle
//! other agents' stimulus. Declarative constraint solving is
//! deferred to the formal support being built elsewhere; a future
//! solver backend implements [`Generator`] and sequences do not
//! change.

/// Deterministic RNG: xoshiro256** seeded via SplitMix64.
#[derive(Clone, Debug)]
pub struct Rng {
    s: [u64; 4],
    seed: u64,
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        let mut state = seed;
        let s = [
            splitmix64(&mut state),
            splitmix64(&mut state),
            splitmix64(&mut state),
            splitmix64(&mut state),
        ];
        Rng { s, seed }
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Independent stream derived from this seed and `name`
    /// (FNV-1a over the name, mixed into the seed). Same parent
    /// seed + same name ⇒ same stream, regardless of how much the
    /// parent has been drawn from.
    pub fn fork(&self, name: &str) -> Rng {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in name.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut state = self.seed ^ h;
        Rng::new(splitmix64(&mut state))
    }

    pub fn next_u64(&mut self) -> u64 {
        let result = (self.s[1].wrapping_mul(5)).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Uniform in `[0, n)`. Panics on `n == 0`.
    pub fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0, "Rng::below(0)");
        // Lemire-style rejection to avoid modulo bias.
        let mut x = self.next_u64();
        let mut m = (x as u128).wrapping_mul(n as u128);
        let mut l = m as u64;
        if l < n {
            let threshold = n.wrapping_neg() % n;
            while l < threshold {
                x = self.next_u64();
                m = (x as u128).wrapping_mul(n as u128);
                l = m as u64;
            }
        }
        (m >> 64) as u64
    }

    /// Uniform in `[lo, hi]` inclusive.
    pub fn range_u64(&mut self, lo: u64, hi: u64) -> u64 {
        assert!(lo <= hi, "Rng::range_u64 empty range {lo}..={hi}");
        lo + self.below(hi - lo + 1)
    }

    /// Uniform in `[lo, hi]` inclusive.
    pub fn range_i64(&mut self, lo: i64, hi: i64) -> i64 {
        assert!(lo <= hi, "Rng::range_i64 empty range {lo}..={hi}");
        let span = (hi as i128 - lo as i128 + 1) as u64;
        (lo as i128 + self.below(span) as i128) as i64
    }

    /// True with probability `pct` percent.
    pub fn bool_pct(&mut self, pct: u64) -> bool {
        assert!(pct <= 100, "Rng::bool_pct({pct})");
        self.below(100) < pct
    }

    pub fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        assert!(!xs.is_empty(), "Rng::pick from empty slice");
        &xs[self.below(xs.len() as u64) as usize]
    }

    /// Weighted choice (`dist` with per-entry weights, SV `:=`).
    /// Weights must be non-negative with a positive sum; zero-weight
    /// entries are never chosen.
    pub fn dist<T: Clone>(&mut self, entries: &[(u64, T)]) -> T {
        let total: u64 = entries.iter().map(|(w, _)| *w).sum();
        assert!(total > 0, "Rng::dist with zero total weight");
        let mut r = self.below(total);
        for (w, v) in entries {
            if r < *w {
                return v.clone();
            }
            r -= *w;
        }
        unreachable!("dist weight walk")
    }

    /// Weighted range choice (SV `dist` with `:/` semantics: the
    /// weight is spread uniformly over the range). Returns a value
    /// in the chosen range.
    pub fn dist_range(&mut self, entries: &[(u64, u64, u64)]) -> u64 {
        // (weight, lo, hi)
        let total: u64 = entries.iter().map(|(w, _, _)| *w).sum();
        assert!(total > 0, "Rng::dist_range with zero total weight");
        let mut r = self.below(total);
        for (w, lo, hi) in entries {
            if r < *w {
                return self.range_u64(*lo, *hi);
            }
            r -= *w;
        }
        unreachable!("dist_range weight walk")
    }

    pub fn shuffle<T>(&mut self, xs: &mut [T]) {
        for i in (1..xs.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            xs.swap(i, j);
        }
    }
}

/// `randc` over a finite set: every value appears exactly once per
/// shuffled cycle, then the set reshuffles.
#[derive(Clone, Debug)]
pub struct Randc<T: Clone> {
    values: Vec<T>,
    order: Vec<usize>,
    pos: usize,
}

impl<T: Clone> Randc<T> {
    pub fn new(values: Vec<T>) -> Self {
        assert!(!values.is_empty(), "Randc over empty set");
        Randc {
            values,
            order: Vec::new(),
            pos: 0,
        }
    }

    pub fn next(&mut self, rng: &mut Rng) -> T {
        if self.pos >= self.order.len() {
            self.order = (0..self.values.len()).collect();
            rng.shuffle(&mut self.order);
            self.pos = 0;
        }
        let v = self.values[self.order[self.pos]].clone();
        self.pos += 1;
        v
    }
}

impl Randc<u64> {
    pub fn range(lo: u64, hi: u64) -> Randc<u64> {
        assert!(lo <= hi, "Randc::range empty");
        Randc::new((lo..=hi).collect())
    }
}

/// A stimulus generator. Constructive generators implement this
/// directly; a future declarative/solver backend (G3) implements
/// the same trait for constraint-described items.
pub trait Generator<T> {
    fn gen(&mut self, rng: &mut Rng) -> T;
}

impl<T, F: FnMut(&mut Rng) -> T> Generator<T> for F {
    fn gen(&mut self, rng: &mut Rng) -> T {
        self(rng)
    }
}

/// Bounded rejection: generate until `pred` holds, at most
/// `max_tries` attempts. Exhaustion is an error naming the
/// generator context — never an infinite loop or silent fallback.
pub fn gen_where<T>(
    rng: &mut Rng,
    context: &str,
    max_tries: usize,
    mut make: impl FnMut(&mut Rng) -> T,
    pred: impl Fn(&T) -> bool,
) -> Result<T, String> {
    for _ in 0..max_tries {
        let v = make(rng);
        if pred(&v) {
            return Ok(v);
        }
    }
    Err(format!(
        "gen_where({context}): predicate unsatisfied after {max_tries} tries"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_stream_is_stable() {
        let mut rng = Rng::new(1);
        let vals: Vec<u64> = (0..4).map(|_| rng.next_u64()).collect();
        // Golden values pin the spec-fixed algorithm; changing them
        // changes what every seed means.
        assert_eq!(
            vals,
            vec![
                12966619160104079557,
                9600361134598540522,
                10590380919521690900,
                7218738570589545383,
            ]
        );
    }

    #[test]
    fn fork_is_independent_of_parent_draws() {
        let mut parent = Rng::new(42);
        let a1 = parent.fork("agent0").next_u64();
        for _ in 0..100 {
            parent.next_u64();
        }
        let a2 = parent.fork("agent0").next_u64();
        assert_eq!(a1, a2);
        assert_ne!(a1, parent.fork("agent1").next_u64());
    }

    #[test]
    fn dist_never_picks_zero_weight() {
        let mut rng = Rng::new(7);
        for _ in 0..1000 {
            assert_eq!(rng.dist(&[(0, 'a'), (1, 'b'), (0, 'c')]), 'b');
        }
    }

    #[test]
    fn randc_covers_each_value_once_per_cycle() {
        let mut rng = Rng::new(3);
        let mut rc = Randc::range(0, 9);
        for _ in 0..3 {
            let mut seen: Vec<u64> = (0..10).map(|_| rc.next(&mut rng)).collect();
            seen.sort_unstable();
            assert_eq!(seen, (0..10).collect::<Vec<_>>());
        }
    }

    #[test]
    fn gen_where_exhaustion_is_named_error() {
        let mut rng = Rng::new(1);
        let err = gen_where(&mut rng, "impossible", 10, |r| r.below(10), |v| *v >= 10).unwrap_err();
        assert!(err.contains("impossible"));
    }
}

// ---------- generator combinators ----------

pub struct MapGen<G, F, T, U> {
    gen: G,
    f: F,
    _marker: std::marker::PhantomData<fn(T) -> U>,
}

impl<T, U, G: Generator<T>, F: FnMut(T) -> U> Generator<U> for MapGen<G, F, T, U> {
    fn gen(&mut self, rng: &mut Rng) -> U {
        let v = self.gen.gen(rng);
        (self.f)(v)
    }
}

pub struct FilterGen<G, P> {
    gen: G,
    pred: P,
    context: String,
    max_tries: usize,
}

impl<T, G: Generator<T>, P: Fn(&T) -> bool> Generator<T> for FilterGen<G, P> {
    fn gen(&mut self, rng: &mut Rng) -> T {
        for _ in 0..self.max_tries {
            let v = self.gen.gen(rng);
            if (self.pred)(&v) {
                return v;
            }
        }
        panic!(
            "FilterGen({}): predicate unsatisfied after {} tries",
            self.context, self.max_tries
        );
    }
}

pub struct VecGen<G> {
    gen: G,
    len: usize,
}

impl<T, G: Generator<T>> Generator<Vec<T>> for VecGen<G> {
    fn gen(&mut self, rng: &mut Rng) -> Vec<T> {
        (0..self.len).map(|_| self.gen.gen(rng)).collect()
    }
}

pub struct PairGen<A, B> {
    a: A,
    b: B,
}

impl<T, U, A: Generator<T>, B: Generator<U>> Generator<(T, U)> for PairGen<A, B> {
    fn gen(&mut self, rng: &mut Rng) -> (T, U) {
        (self.a.gen(rng), self.b.gen(rng))
    }
}

/// Combinator surface for any [`Generator`], including a future
/// solver-backed one (G3 slot).
pub trait GeneratorExt<T>: Generator<T> + Sized {
    fn map<U, F: FnMut(T) -> U>(self, f: F) -> MapGen<Self, F, T, U> {
        MapGen {
            gen: self,
            f,
            _marker: std::marker::PhantomData,
        }
    }

    fn filter<P: Fn(&T) -> bool>(
        self,
        context: &str,
        max_tries: usize,
        pred: P,
    ) -> FilterGen<Self, P> {
        FilterGen {
            gen: self,
            pred,
            context: context.to_string(),
            max_tries,
        }
    }

    fn vec_of(self, len: usize) -> VecGen<Self> {
        VecGen { gen: self, len }
    }

    fn pair<U, B: Generator<U>>(self, other: B) -> PairGen<Self, B> {
        PairGen { a: self, b: other }
    }
}

impl<T, G: Generator<T>> GeneratorExt<T> for G {}

#[cfg(test)]
mod combinator_tests {
    use super::*;

    #[test]
    fn map_filter_vec_pair_compose() {
        let mut rng = Rng::new(9);
        let mut g = (|r: &mut Rng| r.below(100))
            .filter("even", 100, |v: &u64| v.is_multiple_of(2))
            .map(|v| v + 1)
            .vec_of(8);
        let vals = g.gen(&mut rng);
        assert_eq!(vals.len(), 8);
        assert!(vals.iter().all(|v| v % 2 == 1 && *v <= 100));

        let mut pair = (|r: &mut Rng| r.below(10)).pair(|r: &mut Rng| r.bool_pct(50));
        let (a, _b) = pair.gen(&mut rng);
        assert!(a < 10);
    }

    #[test]
    #[should_panic(expected = "FilterGen(impossible)")]
    fn filter_exhaustion_panics_named() {
        let mut rng = Rng::new(1);
        let mut g = (|r: &mut Rng| r.below(10)).filter("impossible", 5, |v: &u64| *v >= 10);
        let _ = g.gen(&mut rng);
    }
}
