use std::{hint::black_box, time::Instant};

const N: usize = 501;

fn median(samples: &[u64]) -> u64 {
    let mut sorted = samples.to_vec();
    sorted.select_nth_unstable(samples.len() / 2).1.to_owned()
}

fn stable(a: &[u64], b: &[u64]) -> bool {
    if a.len() != N || b.len() != N || a.contains(&0) || b.contains(&0) {
        return false;
    }
    let (x, y) = (median(a) as u128, median(b) as u128);
    x.abs_diff(y) * 100 <= 3 * x
}

// Same dependency chain in both arms. This tests host timing, not GPU latency.
#[inline(never)]
fn sample(rounds: usize) -> u64 {
    let start = Instant::now();
    let mut x = black_box(1u64);
    for _ in 0..rounds {
        x = black_box(x.wrapping_mul(17).rotate_left(3));
    }
    black_box(x);
    Instant::now()
        .checked_duration_since(start)
        .unwrap()
        .as_nanos() as u64
}

fn main() {
    let mut valid = true;
    for _ in 0..5000 {
        sample(8192);
    }
    for trial in 0..8 {
        let mut arms = [Vec::with_capacity(N), Vec::with_capacity(N)];
        let mut reads = Vec::with_capacity(N);
        for _ in 0..N {
            reads.push(sample(0));
        }
        for i in 0..2 {
            for _ in 0..N {
                arms[(trial + i) % 2].push(sample(8192));
            }
        }
        let [a, b] = &arms;
        valid &= stable(a, b) && median(&reads) * 100 < median(a);
        eprintln!(
            "{trial} read={} A={} B={} ns",
            median(&reads),
            median(a),
            median(b)
        );
        println!("{trial} {reads:?} {a:?} {b:?}");
    }
    assert!(valid, "unstable host timing");
}

#[test]
fn rejects_drift_or_missing_samples() {
    assert!(!stable(&[100; 501], &[104; 501]));
    assert!(!stable(&[], &[]));
    assert!(!stable(&[0; 501], &[0; 501]));
    assert!(stable(&[100; 501], &[99; 501]));
}
