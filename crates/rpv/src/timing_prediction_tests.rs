use super::*;

fn replay(csv: &str, timestamps: &str) {
    let rows = read(csv.as_bytes()).unwrap();
    let pts: Vec<i64> = timestamps.lines().map(|l| l.parse().unwrap()).collect();
    let anchor = rows[0].actual_ns as i64 - rows[0].audio_clock_ns;
    let mut bias = PredictionBias::default();
    let mut targets = Vec::new();
    let mut previous = None;
    let mut repeats = 0;
    let mut transitions = 0;
    for (i, row) in rows.iter().enumerate() {
        if i >= 4 {
            // Feedback was available four presents after submission in the recorded runs.
            bias.observe(targets[i - 4], rows[i - 4].actual_ns);
        }
        let target = bias.target(row.target_ns);
        targets.push(target);
        if i < 20 {
            continue;
        }
        // Recover the unchanged refresh estimate from the recorded four-present horizon.
        let period = (row.target_ns - rows[i - 4].actual_ns) / 4;
        let time = target as i64 - anchor + period as i64 / 2;
        let at = pts.partition_point(|&p| p <= time);
        let source = pts[at - 1];
        if previous == Some(source) {
            repeats += 1;
            continue;
        }
        if let Some(previous) = previous {
            assert!((2..=3).contains(&repeats), "source cadence changed");
            assert!(matches!(source - previous, 41_000_000 | 42_000_000));
            let drift = row.audio_clock_ns - source;
            assert!(
                drift.abs() < 10_000_000,
                "presentation {} selected a frame {:.3} ms from the audio clock",
                row.seq,
                drift as f64 / 1e6
            );
            transitions += 1;
        }
        previous = Some(source);
        repeats = 1;
    }
    assert!(transitions > 40);
}

#[test]
fn reported_jitter_does_not_delay_the_frame_near_52_seconds() {
    replay(
        include_str!("../tests/data/presentation-jitter-52s.csv"),
        include_str!("../tests/data/presentation-jitter-52s.pts"),
    );
}

#[test]
fn reported_jitter_does_not_delay_the_frame_near_1160_seconds() {
    replay(
        include_str!("../tests/data/presentation-jitter-1160s.csv"),
        include_str!("../tests/data/presentation-jitter-1160s.pts"),
    );
}

#[test]
fn stale_or_extreme_reports_cannot_move_the_prediction_without_bounds() {
    let mut bias = PredictionBias::default();
    for _ in 0..100 {
        bias.observe(0, u64::MAX);
    }
    assert!((1_000_000_000..=1_001_000_000).contains(&bias.target(1_000_000_000)));
    assert_eq!(bias.target(u64::MAX), u64::MAX);
    for _ in 0..100 {
        bias.observe(u64::MAX, 0);
    }
    assert!((999_000_000..=1_000_000_000).contains(&bias.target(1_000_000_000)));
    assert_eq!(bias.target(0), 0);
}
