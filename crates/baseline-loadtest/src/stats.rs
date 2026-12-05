//! Percentiles over microsecond samples.
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
pub struct Summary {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

/// Nearest-rank percentile of sorted samples.
pub fn percentile(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Sorts `us` (microseconds) and summarises it in milliseconds.
pub fn summarise(us: &mut [u32]) -> Summary {
    us.sort_unstable();
    let ms = |v: u32| v as f64 / 1000.0;
    Summary {
        p50: ms(percentile(us, 50.0)),
        p95: ms(percentile(us, 95.0)),
        p99: ms(percentile(us, 99.0)),
        max: ms(us.last().copied().unwrap_or(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank() {
        let v: Vec<u32> = (1..=100).collect();
        assert_eq!(percentile(&v, 50.0), 50);
        assert_eq!(percentile(&v, 99.0), 99);
        assert_eq!(percentile(&v, 100.0), 100);
        assert_eq!(percentile(&[7], 99.0), 7);
        assert_eq!(percentile(&[], 99.0), 0);
    }

    #[test]
    fn summary_in_ms() {
        let mut v = vec![15_000, 1_000, 2_500];
        let s = summarise(&mut v);
        assert_eq!(s.p50, 2.5);
        assert_eq!(s.max, 15.0);
    }
}
