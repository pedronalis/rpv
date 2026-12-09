#![allow(clippy::cloned_ref_to_slice_refs)]
use super::*;
use rpv_core::{Attachment, Codec, ColorInfo, Packet, Plane, Rational, VideoFrameParts};

fn picture(
    width: u32,
    height: u32,
    format: PixelFormat,
    value: impl Fn(usize, usize) -> u16,
) -> VideoFrame {
    let wide = format.bit_depth() > 8;
    let bytes = if wide { 2 } else { 1 };
    let stride = width as usize * bytes + 8;
    let mut data = vec![0u8; stride * height as usize];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let v = value(x, y);
            if wide {
                data[y * stride + 2 * x..][..2].copy_from_slice(&v.to_le_bytes());
            } else {
                data[y * stride + x] = v as u8;
            }
        }
    }
    VideoFrame::new(VideoFrameParts {
        pts: 0,
        width,
        height,
        format,
        color: ColorInfo {
            matrix: 1,
            primaries: 1,
            transfer: 1,
            full_range: false,
        },
        planes: vec![Plane { stride, data }],
    })
}

#[test]
fn area_taps_cover_every_source_sample_once() {
    for (from, to) in [
        (1440, 320),
        (1920, 320),
        (854, 320),
        (1080, 180),
        (480, 180),
        (100, 180),
    ] {
        let taps = area_taps(from, to);
        let mut cover = vec![0f64; from];
        for t in &taps {
            let sum: f32 = t.iter().map(|&(_, w)| w).sum();
            assert!((sum - 1.0).abs() < 1e-5, "{from}->{to}: weights sum {sum}");
            for &(i, w) in t {
                cover[i] += f64::from(w) * from as f64 / to as f64;
            }
        }
        for (i, c) in cover.iter().enumerate() {
            assert!(
                (c - 1.0).abs() < 1e-4,
                "{from}->{to}: sample {i} covered {c}"
            );
        }
    }
}

#[test]
fn reduce_is_the_exact_area_average() {
    // 1440 to 320 is 4.5 samples per output: output 0 is samples 0..4 plus half of 4.
    let frame = picture(1440, 1080, PixelFormat::Yuv420p, |x, y| {
        ((x * 7 + y * 3) % 251) as u16
    });
    let out = reduce(&frame).unwrap();
    assert_eq!(out.len(), WIDTH * HEIGHT);
    for (ox, oy) in [(0, 0), (2, 5), (100, 90), (318, 179)] {
        let want = {
            let mut sum = 0.0;
            for y in oy * 6..oy * 6 + 6 {
                let start = ox as f64 * 4.5;
                for x in 0..1440usize {
                    let lo = (x as f64).max(start);
                    let hi = (x as f64 + 1.0).min(start + 4.5);
                    if hi > lo {
                        sum += ((x * 7 + y * 3) % 251) as f64 * (hi - lo);
                    }
                }
            }
            sum / (6.0 * 4.5)
        };
        let got = f64::from(out[oy * WIDTH + ox]);
        assert!(
            (got - want).abs() <= 0.501,
            "output {ox},{oy}: {got} against {want}"
        );
    }
    let flat = picture(854, 480, PixelFormat::Yuv420p10, |_, _| 400);
    assert!(reduce(&flat).unwrap().iter().all(|&v| v == 100));
}

#[test]
fn difference_is_the_mean_absolute_code_difference() {
    let a = vec![10u8; WIDTH * HEIGHT];
    let mut b = a.clone();
    for v in b.iter_mut().take(WIDTH * HEIGHT / 2) {
        *v = 12;
    }
    assert!((difference(&a, &b) - 1.0).abs() < 1e-12);
}

fn cadence(group: [f64; 5], groups: usize) -> Vec<f64> {
    group.iter().copied().cycle().take(groups * 5).collect()
}

#[test]
fn stretches_tell_clean_mixed_true_and_still_material() {
    let clean = Stretch::of(0.0, &cadence([4.0, 0.1, 5.0, 3.0, 6.0], 48));
    assert_eq!(
        (clean.pictures, clean.moving, clean.repeats),
        (241, 48, [0, 48, 0])
    );
    assert_eq!(clean.outcome(), Outcome::Pass);
    // Mixed cadence: two repeats in every moving group.
    let mixed = Stretch::of(0.0, &cadence([4.0, 0.1, 5.0, 0.2, 6.0], 48));
    assert_eq!(mixed.repeats, [0, 0, 48]);
    assert_eq!(mixed.outcome(), Outcome::Fail);
    let thirty = Stretch::of(0.0, &cadence([4.0; 5], 48));
    assert_eq!(thirty.repeats, [48, 0, 0]);
    assert_eq!(thirty.outcome(), Outcome::Fail);
    // Still or nearly still: no moving group, undecided.
    let still = Stretch::of(0.0, &cadence([0.1, 0.1, 0.5, 2.0, 0.1], 48));
    assert_eq!((still.moving, still.outcome()), (0, Outcome::Undecided));
    // The share decides at the threshold: 34 of 48 is 71 %, 33 of 48 is 69 %.
    let mut d = cadence([4.0, 0.1, 5.0, 3.0, 6.0], 48);
    for g in 0..14 {
        d[g * 5 + 1] = 4.0;
    }
    assert_eq!(Stretch::of(0.0, &d).outcome(), Outcome::Pass);
    d[14 * 5 + 1] = 4.0;
    assert_eq!(Stretch::of(0.0, &d).outcome(), Outcome::Fail);
}

#[test]
fn the_verdict_needs_two_passes_and_no_failure() {
    let pass = Stretch::of(0.0, &cadence([4.0, 0.1, 5.0, 3.0, 6.0], 48));
    let fail = Stretch::of(0.0, &cadence([4.0; 5], 48));
    let open = Stretch::of(0.0, &cadence([0.1; 5], 48));
    assert_eq!(verdict(&[]), None);
    assert_eq!(verdict(&[pass.clone()]), None);
    // Two passes allow the removal, the final word waits for all six.
    assert!(provisional(&[pass.clone(), pass.clone()]));
    assert_eq!(verdict(&[pass.clone(), pass.clone()]), None);
    let mut six = vec![pass.clone(), open.clone(), pass.clone()];
    six.extend([open.clone(), open.clone(), open.clone()]);
    assert_eq!(verdict(&six), Some(true));
    // A failure anywhere decides no at once, also after a provisional yes.
    let late = [pass.clone(), pass.clone(), fail.clone()];
    assert!(!provisional(&late));
    assert_eq!(verdict(&late), Some(false));
    assert_eq!(verdict(&[fail.clone()]), Some(false));
    let mut one = vec![open.clone(); 5];
    one.push(pass);
    assert!(!provisional(&one));
    assert_eq!(verdict(&one), Some(false));
}

struct Packets {
    streams: Vec<StreamInfo>,
    pts: std::vec::IntoIter<i64>,
}
impl Demuxer for Packets {
    fn attachments(&self) -> &[Attachment] {
        &[]
    }
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn duration(&self) -> Option<Duration> {
        None
    }
    fn seek(&mut self, _: Duration, _: SeekMode) -> rpv_core::Result<()> {
        unreachable!()
    }
    fn read_packet(&mut self) -> rpv_core::Result<Option<Packet>> {
        Ok(self.pts.next().map(|pts| Packet {
            stream: 0,
            pts: Some(pts),
            dts: None,
            duration: None,
            keyframe: false,
            data: vec![],
        }))
    }
}

/// Packet times of `count` pictures at `num/den` seconds, in milliseconds, in the decode
/// order of an IBBP stream.
fn stored(num: f64, den: f64, count: usize) -> Packets {
    let mut order = Vec::new();
    for i in (0..count).step_by(3) {
        order.extend([i + 2, i, i + 1]);
    }
    Packets {
        streams: vec![StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec: Codec::H264,
            time_base: Rational { num: 1, den: 1000 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: vec![],
            width: 1440,
            height: 1080,
            sample_rate: 0,
            channels: 0,
        }],
        pts: order
            .into_iter()
            .map(|i| (i as f64 * num / den * 1000.0).round() as i64)
            .collect::<Vec<_>>()
            .into_iter(),
    }
}

#[test]
fn the_stored_rate_survives_millisecond_times_and_reordering() {
    for (num, den, inside) in [
        (1001.0, 30000.0, true),
        (634.0, 19001.0, true),
        (1.0, 30.0, true),
        (1001.0, 24000.0, false),
        (1001.0, 60000.0, false),
        (1.0, 25.0, false),
    ] {
        let mut demux = stored(num, den, 300);
        let info = demux.streams[0].clone();
        let step = stored_step(&mut demux, &info).unwrap();
        assert!(
            (step - num / den).abs() < 0.0002,
            "{num}/{den}: step {step}"
        );
        assert_eq!(
            (1.0 / step / RATE - 1.0).abs() <= RATE_TOLERANCE,
            inside,
            "{num}/{den}"
        );
    }
    let mut short = stored(1001.0, 30000.0, 9);
    let info = short.streams[0].clone();
    assert_eq!(stored_step(&mut short, &info), None);
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rpv-cadence-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_verdict_has_its_own_entry_beside_the_grain_entries() {
    let dir = folder("entry");
    let cache = dir.join("cache");
    let file = dir.join("episode.mkv");
    fs::write(&file, b"not a video").unwrap();
    assert_eq!(cached(&file, &cache), None);
    let key = identity(&file).unwrap();
    // A grain entry of the same file stays byte for byte.
    fs::create_dir_all(&cache).unwrap();
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let grain = cache.join(format!("{hex}.grain4"));
    fs::write(&grain, b"RPVC\x04grain entry").unwrap();
    save(&cache, &key, true).unwrap();
    assert_eq!(cached(&file, &cache), Some(true));
    save(&cache, &key, false).unwrap();
    assert_eq!(cached(&file, &cache), Some(false));
    assert_eq!(fs::read(&grain).unwrap(), b"RPVC\x04grain entry");
    let mut names: Vec<_> = fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [format!("{hex}.cadence1"), format!("{hex}.grain4")]);
    // A damaged or foreign entry reads as no entry.
    fs::write(cache.join(format!("{hex}.cadence1")), b"RPVK\x01short").unwrap();
    assert_eq!(cached(&file, &cache), None);
    // Another file's identity never reads this entry.
    fs::write(&file, b"changed and longer").unwrap();
    save(&cache, &key, true).unwrap();
    assert_eq!(cached(&file, &cache), None);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_codec_without_a_scan_decoder_never_passes_the_gate() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ogg/a.ogv");
    if let Ok(gate) = gate(&path) {
        panic!("a Theora fixture passed the gate: {gate:?}");
    }
}

/// A picture of the stage tests: its stored index and the drawing it shows.
type Picture = (usize, u8);

fn luma(p: &Picture) -> Option<Vec<u8>> {
    Some(vec![p.1; 16])
}

/// `count` stored pictures of 24 fps drawings with one repeat in every five (at `phase`), at
/// `step` seconds and ticks of `tick` seconds.
fn pulldown(count: usize, phase: usize, step: f64, tick: f64) -> Vec<(i64, Picture)> {
    let mut drawing = 0usize;
    (0..count)
        .map(|i| {
            if i % 5 != phase || i == 0 {
                drawing += 1;
            }
            let pts = (i as f64 * step / tick).round() as i64;
            (pts, (i, (drawing * 37 % 200) as u8 + 20))
        })
        .collect()
}

fn run(dedup: &mut Dedup<Picture>, input: &[(i64, Picture)]) -> Vec<(i64, Picture)> {
    let mut out = Vec::new();
    for &(pts, p) in input {
        out.extend(dedup.push(pts, p, luma));
    }
    out.extend(dedup.flush());
    out
}

fn state(value: u8) -> Arc<AtomicU8> {
    Arc::new(AtomicU8::new(value))
}

fn base(tick_den: i64, tick_num: i64) -> rpv_core::Rational {
    rpv_core::Rational {
        num: tick_num,
        den: tick_den,
    }
}

#[test]
fn clean_pulldown_leaves_four_evenly_spaced_pictures_without_drift() {
    for (step, num, den) in [
        (1001.0 / 30000.0, 1001, 30000),
        (634.0 / 19001.0, 634, 19001),
        (1001.0 / 30000.0, 1, 1000),
        (634.0 / 19001.0, 1, 1000),
    ] {
        let tick = num as f64 / den as f64;
        let input = pulldown(10_000, 3, step, tick);
        let mut dedup = Dedup::new(state(YES), step, base(den, num));
        let out = run(&mut dedup, &input);
        assert_eq!(out.len(), 8_000, "{num}/{den}");
        // Every drawing once, in order: only the repeats left.
        assert!(
            out.windows(2)
                .all(|w| w[0].1.1 != w[1].1.1 && w[0].1.0 < w[1].1.0)
        );
        let new = 1.25 * step / tick;
        for w in out.windows(2) {
            let d = (w[1].0 - w[0].0) as f64;
            assert!(
                (d - new).abs() <= 1.5,
                "{num}/{den}: step {d} ticks against {new}"
            );
        }
        // No drift: the last kept picture sits where 8000 even steps put it.
        let last = out.last().unwrap().0 as f64 * tick;
        assert!(
            (last - 7_999.0 * 1.25 * step).abs() <= 1.5 * tick,
            "{num}/{den}: end {last}"
        );
    }
}

#[test]
fn exactly_one_picture_leaves_groups_with_no_repeat_or_two() {
    let step = 1001.0 / 30000.0;
    let tick = 0.001;
    // Group 1: five new drawings, the closest to its predecessor (a 2-code change) leaves.
    // Group 2: two repeats, the first leaves and the second stays. Group 3: one repeat.
    let values: [u8; 15] = [
        10, 60, 110, 112, 200, 50, 50, 50, 120, 30, 90, 140, 140, 200, 30,
    ];
    let input: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| ((i as f64 * step / tick).round() as i64, (i, v)))
        .collect();
    let mut dedup = Dedup::new(state(YES), step, base(1000, 1));
    let out = run(&mut dedup, &input);
    let kept: Vec<usize> = out.iter().map(|o| o.1.0).collect();
    assert_eq!(kept, [0, 1, 2, 4, 5, 7, 8, 9, 10, 11, 13, 14]);
}

#[test]
fn a_no_verdict_and_an_irregular_group_leave_the_pictures_untouched() {
    let step = 1001.0 / 30000.0;
    let input = pulldown(400, 2, step, 0.001);
    for value in [NO, UNKNOWN] {
        let mut dedup = Dedup::new(state(value), step, base(1000, 1));
        assert_eq!(run(&mut dedup, &input), input);
    }
    // A missing stored picture: that group spans five steps and passes unchanged.
    let mut gap = pulldown(16, 3, step, 0.001);
    gap.remove(7);
    let mut dedup = Dedup::new(state(YES), step, base(1000, 1));
    let out = run(&mut dedup, &gap);
    assert_eq!(&out[4..9], &gap[5..10]);
    assert_eq!(out.len(), 4 + 5 + 4);
}

#[test]
fn the_first_picture_comes_out_at_once_and_seek_and_end_keep_their_times() {
    let step = 1001.0 / 30000.0;
    let input = pulldown(13, 3, step, 0.001);
    let mut dedup = Dedup::new(state(YES), step, base(1000, 1));
    // One-picture pump: the anchor picture is queued before the group is complete.
    assert_eq!(dedup.push(input[0].0, input[0].1, luma), vec![input[0]]);
    assert!(dedup.push(input[1].0, input[1].1, luma).is_empty());
    assert!(dedup.push(input[2].0, input[2].1, luma).is_empty());
    // Seek: the held pictures are gone and the next one anchors again.
    dedup.reset();
    assert_eq!(dedup.push(input[6].0, input[6].1, luma), vec![input[6]]);
    for &(pts, p) in &input[7..13] {
        dedup.push(pts, p, luma);
    }
    // End of file: the partial group (pictures 11 and 12) leaves with its stored times.
    assert_eq!(dedup.flush(), input[11..13].to_vec());
}

#[test]
fn the_verdict_starts_and_stops_the_removal_at_a_group() {
    let step = 634.0 / 19001.0;
    let input = pulldown(40, 3, step, 0.001);
    let verdict = state(UNKNOWN);
    let mut dedup = Dedup::new(verdict.clone(), step, base(1000, 1));
    let mut out = Vec::new();
    for (n, &(pts, p)) in input.iter().enumerate() {
        match n {
            7 => verdict.store(PROVISIONAL, Ordering::Release),
            // Mid-group: that group still loses its repeat, the next ones pass.
            19 => verdict.store(NO, Ordering::Release),
            _ => (),
        }
        out.extend(dedup.push(pts, p, luma));
    }
    out.extend(dedup.flush());
    let kept: Vec<usize> = out.iter().map(|o| o.1.0).collect();
    let mut want: Vec<usize> = (0..7).collect();
    // Groups 7..12, 12..17 and 17..22 each lose the picture equal to its predecessor.
    want.extend((7..22).filter(|i| i % 5 != 3));
    want.extend(22..40);
    assert_eq!(kept, want);
    assert_eq!(&out[..7], &input[..7]);
    assert_eq!(&out[out.len() - 18..], &input[22..]);
}

#[test]
fn a_file_the_software_decoder_refuses_is_cached_no_and_opens_as_today() {
    // Field-coded H.264 (JVT conformance camp_mot_fld0_full, 20 pictures at 30000/1001 in
    // Matroska): inside the gate, refused by the software decoder at its first picture.
    let file =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cadence/field-pictures.mkv");
    let cache = folder("refused").join("cache");
    let open = open(&file, cache.clone()).expect("inside the gate");
    let mut p = crate::playback::Playback::open(&file).unwrap();
    p.set_cadence(open).unwrap();
    assert!(
        p.advance(0.0).is_err(),
        "the software decoder took field pictures"
    );
    drop(p);
    assert!(refuse(&file, &cache));
    assert_eq!(cached(&file, &cache), Some(false));
    assert!(
        super::open(&file, cache).is_none(),
        "the next open goes straight to today's path"
    );
}

#[test]
fn a_time_base_too_coarse_for_the_new_step_is_outside_the_gate() {
    let step = 1001.0 / 30000.0;
    assert!(too_coarse(base(30000, 1001), step), "one tick per picture");
    assert!(too_coarse(base(90, 1), step));
    assert!(!too_coarse(base(1000, 1), step), "Matroska milliseconds");
    assert!(!too_coarse(base(30000, 1), step));
    assert!(!too_coarse(base(90000, 1), step));
}

#[test]
fn nominal_step_and_duration_use_fast_mkv_open() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
    assert!(is_mkv(&path));
    let step = nominal_step(&path).expect("matrix-h264-aac.mkv nominal step");
    assert!(
        step > 0.01 && step < 0.1,
        "unexpected MKV frame step: {step}"
    );
    let dur = crate::playback::duration_of(&path).expect("matrix-h264-aac.mkv duration");
    assert!(dur > 1.0, "unexpected MKV duration: {dur}");
}
