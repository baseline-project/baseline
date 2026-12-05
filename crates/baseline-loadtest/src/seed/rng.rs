//! A small deterministic RNG (xoshiro256**, seeded by splitmix64) plus
//! fake-content helpers. Same seed, same site, on every machine.
pub struct Rng {
    s: [u64; 4],
}

fn splitmix64(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// FNV-1a: a stable hash for seeder names and id kinds.
pub fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3)
    })
}

/// Mixes two values into one well-distributed u64.
pub fn mix(a: u64, b: u64) -> u64 {
    let mut x = a ^ b.rotate_left(32);
    splitmix64(&mut x)
}

const WORDS: &[&str] = &[
    "council",
    "park",
    "library",
    "permit",
    "water",
    "budget",
    "meeting",
    "service",
    "road",
    "school",
    "health",
    "housing",
    "recycling",
    "museum",
    "garden",
    "notice",
    "planning",
    "community",
    "transport",
    "safety",
    "festival",
    "river",
    "market",
    "license",
    "election",
    "volunteer",
    "grant",
    "report",
    "survey",
    "district",
    "harbour",
    "station",
    "trail",
    "bridge",
    "archive",
    "court",
    "clinic",
    "youth",
    "senior",
    "energy",
    "climate",
    "street",
    "event",
    "program",
    "office",
    "hours",
    "access",
    "support",
    "public",
    "local",
];

impl Rng {
    pub fn new(seed: u64) -> Self {
        let mut x = seed;
        Self {
            s: [
                splitmix64(&mut x),
                splitmix64(&mut x),
                splitmix64(&mut x),
                splitmix64(&mut x),
            ],
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: u64) -> u64 {
        ((self.next_u64() as u128 * n as u128) >> 64) as u64
    }

    /// Uniform in `lo..=hi`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }

    pub fn chance(&mut self, p: f64) -> bool {
        ((self.next_u64() >> 11) as f64 / (1u64 << 53) as f64) < p
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }

    pub fn word(&mut self) -> &'static str {
        WORDS[self.below(WORDS.len() as u64) as usize]
    }

    /// `n` space-separated words.
    pub fn words(&mut self, n: usize) -> String {
        let mut s = String::with_capacity(n * 8);
        for i in 0..n {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(self.word());
        }
        s
    }

    /// A capitalised title of `lo..=hi` words.
    pub fn title(&mut self, lo: usize, hi: usize) -> String {
        let n = self.range(lo as u64, hi as u64) as usize;
        let mut s = self.words(n);
        if let Some(first) = s.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        s
    }

    /// A sentence ending in a full stop.
    pub fn sentence(&mut self) -> String {
        let mut s = self.title(6, 16);
        s.push('.');
        s
    }

    /// `n` paragraphs of 3–7 sentences, separated by blank lines.
    pub fn paragraphs(&mut self, n: usize) -> String {
        (0..n)
            .map(|_| {
                let k = self.range(3, 7) as usize;
                (0..k)
                    .map(|_| self.sentence())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// A time in the `days` before `before`.
    pub fn time_before(
        &mut self,
        before: chrono::DateTime<chrono::Utc>,
        days: u64,
    ) -> chrono::DateTime<chrono::Utc> {
        before - chrono::Duration::seconds(self.below(days * 86_400) as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic() {
        let a: Vec<u64> = {
            let mut r = Rng::new(42);
            (0..5).map(|_| r.next_u64()).collect()
        };
        let b: Vec<u64> = {
            let mut r = Rng::new(42);
            (0..5).map(|_| r.next_u64()).collect()
        };
        assert_eq!(a, b);
        assert_ne!(Rng::new(1).next_u64(), Rng::new(2).next_u64());
    }

    #[test]
    fn bounds() {
        let mut r = Rng::new(7);
        for _ in 0..10_000 {
            assert!(r.below(10) < 10);
            let v = r.range(3, 5);
            assert!((3..=5).contains(&v));
        }
    }
}
