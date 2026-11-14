use rpv_image::restore::level::{self, HIGH, LOW, State};
use rpv_image::restore::level::{Codec, Quantizer};

#[test]
fn below_threshold_and_unknown_are_exactly_zero_even_after_compressed_pictures() {
    let mut state = State::default();
    assert!(state.update(1, Some(Quantizer::h26x(Codec::Hevc, 40)), 0.04) > 0.0);
    assert_eq!(state.update(2, None, 0.04).to_bits(), 0.0_f64.to_bits());
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1, Codec::Vp9] {
        for step in [0.0, 0.01, 0.5, 1.0] {
            let q = Some(Quantizer { codec, step });
            assert_eq!(level::force(q).to_bits(), 0.0_f64.to_bits());
            assert_eq!(state.update(3, q, 0.04).to_bits(), 0.0_f64.to_bits());
        }
    }
    for step in [f64::NAN, f64::INFINITY, -1.0] {
        assert_eq!(
            level::force(Some(Quantizer {
                codec: Codec::Av1,
                step
            })),
            0.0
        );
    }
}

#[test]
fn measured_curves_and_ramp_are_monotonic_and_bounded() {
    const { assert!(LOW > 0.0 && HIGH > LOW) };
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1, Codec::Vp9] {
        let mut last_error = 0.0;
        let mut last_force = 0.0;
        for i in 0..10000 {
            let q = Quantizer {
                codec,
                step: f64::from(i) / 20.0,
            };
            let error = level::expected_error(q);
            let force = level::force(Some(q));
            assert!(error >= last_error);
            assert!(force >= last_force && (0.0..=1.0).contains(&force));
            last_error = error;
            last_force = force;
        }
        assert_eq!(last_force, 1.0);
    }
}

#[test]
fn alternating_ipb_does_not_change_step_on_every_frame_and_pause_is_stable() {
    let mut state = State::default();
    let mut values = Vec::new();
    for frame in 0..240 {
        let q = Quantizer::h26x(Codec::Hevc, [28, 29, 30][frame % 3]);
        let value = state.update(frame as u64, Some(q), 1.0 / 24.0);
        assert_eq!(
            state.update(frame as u64, Some(q), 10.0),
            value,
            "retained picture must not advance time"
        );
        values.push(value);
    }
    let transitions = values.windows(2).filter(|v| v[0] != v[1]).count();
    assert!(
        transitions <= 3,
        "{transitions} transitions for 240 alternating I/P/B pictures"
    );
    assert!(values[200..].iter().all(|v| *v == values[200]));
    assert_eq!(state.update(500, None, 0.0), 0.0);
}

#[test]
fn low_qp_intra_frames_do_not_toggle_cleaning_between_inter_frames() {
    let mut state = State::default();
    let mut values = Vec::new();
    for frame in 0..240 {
        let q = Quantizer::h26x(Codec::Hevc, [18, 30, 32][frame % 3]);
        values.push(state.update(frame as u64, Some(q), 1.0 / 24.0));
    }
    assert!(values[180..].iter().all(|v| *v == values[180]));
    assert!(values[180] > 0.0);
    assert_eq!(
        state.update(999, Some(Quantizer::h26x(Codec::H264, 0)), 0.0),
        0.0,
        "opening a clean file resets temporal history"
    );
}

#[test]
fn hysteresis_resists_boundary_jitter_but_eventually_tracks_a_real_change() {
    let mut state = State::default();
    let low = Some(Quantizer::h26x(Codec::Hevc, 28));
    let high = Some(Quantizer::h26x(Codec::Hevc, 40));
    let initial = state.update(1, low, 0.04);
    let one_frame = state.update(2, high, 0.04);
    assert!(one_frame < 1.0);
    for i in 3..100 {
        state.update(i, high, 0.04);
    }
    assert_eq!(state.strength(), 1.0);
    assert!(initial < one_frame || one_frame == initial);
}

#[test]
fn all_measured_remux_steps_are_zero_and_compressed_targets_are_positive() {
    for max_step in [2.5625, 6.1875, 11.0] {
        assert_eq!(
            level::force(Some(Quantizer {
                codec: Codec::H264,
                step: max_step
            })),
            0.0
        );
    }
    assert_eq!(level::force(None), 0.0); // Kite is MPEG-2, hence unknown.
    for step in [12.75, 20.0, 14.25, 28.5] {
        assert!(
            level::force(Some(Quantizer {
                codec: Codec::Hevc,
                step
            })) > 0.0
        );
    }
}

#[test]
fn signed_h26x_qp_is_in_eight_bit_code_units() {
    assert_eq!(Quantizer::h26x(Codec::H264, 0).step, 0.625);
    assert_eq!(Quantizer::h26x(Codec::H264, 24).step, 10.0);
    assert_eq!(Quantizer::h26x(Codec::Hevc, -12).step, 0.15625);
    assert_eq!(Quantizer::h26x(Codec::Hevc, 30).step, 20.0);
}

#[test]
fn indexed_quantizers_use_the_depth_specific_table_and_normalize_codes() {
    for codec in [Codec::Av1, Codec::Vp9] {
        assert_eq!(
            Quantizer::indexed(codec, 255, 8).unwrap().step,
            1828.0 / 8.0
        );
        assert_eq!(
            Quantizer::indexed(codec, 255, 10).unwrap().step,
            7312.0 / 32.0
        );
        assert_eq!(
            Quantizer::indexed(codec, 255, 12).unwrap().step,
            29247.0 / 128.0
        );
        assert_eq!(
            Quantizer::indexed(codec, 100, 10).unwrap().step,
            441.0 / 32.0
        );
        assert!(Quantizer::indexed(codec, 100, 9).is_none());
    }
}
