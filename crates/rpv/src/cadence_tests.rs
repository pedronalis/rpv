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
    assert_eq!(verdict(&[pass.clone(), pass.clone()]), Some(true));
    assert_eq!(
        verdict(&[open.clone(), pass.clone(), open.clone(), pass.clone()]),
        Some(true)
    );
    assert_eq!(verdict(&[pass.clone(), fail.clone()]), Some(false));
    assert_eq!(verdict(&[fail.clone()]), Some(false));
    let five = vec![open.clone(); 5];
    assert_eq!(verdict(&five), None);
    let mut six = five;
    six.push(pass);
    assert_eq!(verdict(&six), Some(false));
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
