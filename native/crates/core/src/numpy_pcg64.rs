// NumPy's unspawned SeedSequence and PCG64 stream for a single u64 seed.
// See native/third-party/notices/numpy-pcg64.txt.
use crate::numpy_ziggurat::{DENSITIES, THRESHOLDS, WIDTHS};

const MULTIPLIER: u128 = (2549297995355413924u128 << 64) | 4865540595714422341;

pub(super) struct Pcg64 {
    state: u128,
    increment: u128,
}

impl Pcg64 {
    pub(super) fn new(seed: u64) -> Self {
        let [a, b, c, d] = seed_words(seed);
        let increment = ((u128::from(c) << 64) | u128::from(d)) << 1 | 1;
        let initial = (u128::from(a) << 64) | u128::from(b);
        let mut rng = Self {
            state: increment.wrapping_add(initial),
            increment,
        };
        rng.step();
        rng
    }

    fn step(&mut self) {
        self.state = self
            .state
            .wrapping_mul(MULTIPLIER)
            .wrapping_add(self.increment);
    }

    fn next_word(&mut self) -> u64 {
        self.step();
        let high = (self.state >> 64) as u64;
        (high ^ self.state as u64).rotate_right((high >> 58) as u32)
    }

    pub(super) fn uniform(&mut self) -> f64 {
        (self.next_word() >> 11) as f64 / (1u64 << 53) as f64
    }

    // NumPy's float64 Ziggurat sampler uses the same underlying words as uniform().
    pub(super) fn standard_normal(&mut self) -> f64 {
        const EDGE: f64 = 3.654_152_885_361_009;
        const INVERSE_EDGE: f64 = 0.273_661_237_329_758_3;
        loop {
            let word = self.next_word();
            let layer = (word & 0xff) as usize;
            let magnitude = (word >> 9) & 0x000f_ffff_ffff_ffff;
            let magnitude_value = magnitude as f64 * WIDTHS[layer];
            let value = if word & 0x100 == 0 {
                magnitude_value
            } else {
                -magnitude_value
            };
            if magnitude < THRESHOLDS[layer] {
                return value;
            }
            if layer == 0 {
                loop {
                    let offset = -INVERSE_EDGE * (-self.uniform()).ln_1p();
                    let height = -(-self.uniform()).ln_1p();
                    if height + height > offset * offset {
                        let sample = EDGE + offset;
                        return if magnitude & 0x100 == 0 {
                            sample
                        } else {
                            -sample
                        };
                    }
                }
            }
            let height =
                DENSITIES[layer] + (DENSITIES[layer - 1] - DENSITIES[layer]) * self.uniform();
            if height < (-0.5 * value * value).exp() {
                return value;
            }
        }
    }
}

fn seed_words(seed: u64) -> [u64; 4] {
    let mut multiplier = 0x43b0_d7e5u32;
    let mut hash = |value| mix_hash(value, &mut multiplier, 0x931e_8875);
    let mut pool = [seed as u32, (seed >> 32) as u32, 0, 0].map(&mut hash);
    for source in 0..pool.len() {
        for target in 0..pool.len() {
            if source != target {
                let mixed = 0xca01_f9ddu32
                    .wrapping_mul(pool[target])
                    .wrapping_sub(0x4973_f715u32.wrapping_mul(hash(pool[source])));
                pool[target] = mixed ^ (mixed >> 16);
            }
        }
    }
    let mut multiplier = 0x8b51_f9ddu32;
    let words: [u32; 8] =
        std::array::from_fn(|i| mix_hash(pool[i % 4], &mut multiplier, 0x58f3_8ded));
    std::array::from_fn(|i| u64::from(words[2 * i]) | (u64::from(words[2 * i + 1]) << 32))
}

fn mix_hash(value: u32, multiplier: &mut u32, factor: u32) -> u32 {
    let mixed = value ^ *multiplier;
    *multiplier = multiplier.wrapping_mul(factor);
    let mixed = mixed.wrapping_mul(*multiplier);
    mixed ^ (mixed >> 16)
}
