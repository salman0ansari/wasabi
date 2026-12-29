//! Made-up chance for tests that try many cases: the same seed always gives
//! the same case, so a failure can be run again.

pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        // Spread out, or neighbouring seeds begin alike.
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// From 0 up to, but not, `n`.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 33) as usize % n.max(1)
    }

    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    pub fn shuffle<T>(&mut self, of: &mut [T]) {
        for i in (1..of.len()).rev() {
            of.swap(i, self.below(i + 1));
        }
    }
}

/// The shortest case found that still fails, by leaving things out.
pub fn shrink<T: Clone>(case: &[T], fails: impl Fn(&[T]) -> bool) -> Vec<T> {
    let mut case = case.to_vec();
    let mut size = case.len() / 2;
    while size > 0 {
        let mut at = 0;
        while at < case.len() {
            let mut less = case.clone();
            less.drain(at..(at + size).min(less.len()));
            if fails(&less) {
                case = less;
            } else {
                at += size;
            }
        }
        size /= 2;
    }
    case
}
