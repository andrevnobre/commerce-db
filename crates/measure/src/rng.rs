//! Seeded randomness: the same seed gives the same writes, run after run.

/// SplitMix64: small, fast, and good enough to pick products and keys.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// A generator that always gives the same sequence for `seed`.
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    pub fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next_u64()) * n as u128) >> 64) as usize
    }

    /// A number in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Picks among `n` items with Zipf's law: the item of rank k is picked in
/// proportion to 1 / k^skew. Skew 0 is uniform; around 1 is what product
/// traffic looks like, a few products taking most of it. Ranks are spread
/// over the items in a seeded order, so the hot products are not all
/// neighbours in one category.
#[derive(Debug, Clone)]
pub struct Zipf {
    cumulative: Vec<f64>,
    order: Vec<usize>,
}

impl Zipf {
    /// Zipf over `n` items with exponent `skew`, ranks spread by `rng`.
    pub fn new(n: usize, skew: f64, rng: &mut Rng) -> Zipf {
        let mut total = 0.0;
        let mut cumulative: Vec<f64> = (0..n)
            .map(|rank| {
                total += 1.0 / ((rank + 1) as f64).powf(skew);
                total
            })
            .collect();
        for value in &mut cumulative {
            *value /= total;
        }
        let mut order: Vec<usize> = (0..n).collect();
        for i in (1..n).rev() {
            order.swap(i, rng.below(i + 1));
        }
        Zipf { cumulative, order }
    }

    /// Picks an item in `0..n`.
    pub fn sample(&self, rng: &mut Rng) -> usize {
        let unit = rng.unit();
        let rank = self
            .cumulative
            .partition_point(|&value| value < unit)
            .min(self.order.len() - 1);
        self.order[rank]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_gives_the_same_sequence() {
        let (mut a, mut b) = (Rng::new(7), Rng::new(7));
        assert!((0..100).all(|_| a.next_u64() == b.next_u64()));
    }

    #[test]
    fn skew_concentrates_the_picks() {
        let mut rng = Rng::new(1);
        let count_top = |skew: f64, rng: &mut Rng| {
            let zipf = Zipf::new(1000, skew, rng);
            let top = zipf.order[0];
            (0..10_000).filter(|_| zipf.sample(rng) == top).count()
        };
        let uniform = count_top(0.0, &mut rng);
        let skewed = count_top(1.0, &mut rng);
        assert!(uniform < 50, "uniform picked the top item {uniform} times");
        assert!(skewed > 1000, "skewed picked the top item {skewed} times");
    }
}
