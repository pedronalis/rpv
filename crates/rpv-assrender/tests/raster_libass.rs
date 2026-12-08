//! Compares rasterized frames with libass at 1920x1080.
//!
//! The C oracle (`raster-oracle.c`) renders each requested instant with libass and dumps the
//! `ASS_Image` list. Both sides are composited with libass's own blending formula from
//! `test/test.c`, then compared pixel by pixel. The report keeps the percentage of pixels whose
//! largest channel difference is at most 12/255 and the mean absolute difference.
//!
//! The checked-in `tests/fixtures/sample.ass` runs in the normal test. The real episodes from `/media/SSD/Animes`
//! run 600 instants each by default (`RPV_RASTER_QUICK` lowers that to 120); the full every-0.5s
//! pass is `full_real_episodes_match_libass`, which is `#[ignore]` because it renders every frame
//! of five episodes.
#![allow(clippy::chunks_exact_to_as_chunks)]

use rpv_ass::{EventKind, Script, parse_script};
use rpv_assrender::{FontSelector, Image, Renderer};
use rpv_core::{Codec, Demuxer, Packet, Rational, StreamKind};
use rpv_mkv::MkvDemuxer;
use std::{
    fmt::Write as _,
    fs,
    io::{BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    str,
    time::Instant,
};

const EPISODES: &[&str] = &[
    "/media/SSD/Animes/Bokurano/Bokurano 18 - Realidade.mkv",
    "/media/SSD/Animes/One Pace/[One Pace][8-21] Orange Town [1080p]/[One Pace][19-21] Orange Town 03 [1080p][9C115EE6].mkv",
    "/media/SSD/Animes/Ghost in the Shell SAC/[OZC]Ghost in the Shell Stand Alone Complex E11 'Portraitz'.mkv",
    "/media/SSD/Animes/Guin.Saga.S01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7/Guin.Saga.S01E14.1080p.Bluray.FLAC.2.0.10bit.x265-gc7.mkv",
    "/media/SSD/Animes/[Erai-raws] Ashita no Joe - 01 ~ 79 [1080p CR WEB-DL AVC EAC3][MultiSub]/[Erai-raws] Ashita no Joe - 44 [1080p CR WEB-DL AVC EAC3][MultiSub][74781C02].mkv",
];

const SAMPLE: &str = "tests/fixtures/sample.ass";
const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const TOLERANCE: i32 = 12;

#[test]
fn sample_ass_matches_libass() {
    let Some(oracle) = Oracle::build() else {
        eprintln!("skipping: libass development files or a C compiler are not available");
        return;
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(SAMPLE);
    let text = fs::read_to_string(&path).unwrap();
    let script = parse_script(&text);
    let mut renderer = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
    renderer.set_frame_size(WIDTH, HEIGHT, WIDTH, HEIGHT);
    let times: Vec<i64> = (0..2200)
        .step_by(250)
        .filter(|&time| {
            script.events.iter().any(|event| {
                i64::from(event.start_cs) * 10 <= time && time < i64::from(event.end_cs) * 10
            })
        })
        .collect();
    let stats = compare_script(
        &oracle,
        "sample",
        &text,
        &[],
        &script,
        &mut renderer,
        &times,
        false,
    );
    stats.print("sample");
    assert!(!stats.frames.is_empty(), "sample produced no frames");
    assert!(
        stats.within_percent() >= 99.0,
        "sample: only {:.3}% of pixels are within {TOLERANCE}/255",
        stats.within_percent()
    );
}

/// Synthetic bold against a face libass loads from an attachment, so both sides are guaranteed to
/// use the same regular-only outline and only the `FT_Outline_Embolden` displacement differs.
#[test]
fn synthetic_bold_matches_libass() {
    let font = Path::new("/usr/share/fonts/msttcore/tahoma.ttf");
    if !font.exists() {
        eprintln!("skipping: Tahoma is not installed");
        return;
    }
    let Some(oracle) = Oracle::build() else {
        eprintln!("skipping: libass development files or a C compiler are not available");
        return;
    };
    let attachments: [rpv_core::Attachment; 0] = [];
    let header = "\u{feff}[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\nScaledBorderAndShadow: yes\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Tahoma,96,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,0,0,2,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    let ass = format!(
        "{header}Dialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,Synthetic bold glyphs HAMBURGEFONTSIV\n"
    );
    let script = parse_script(&ass);
    let selector = FontSelector::new(&attachments, &script.fonts);
    if let Some(face) = selector.select("Tahoma", 700, false, 'S') {
        eprintln!(
            "ours picks {} {:?} weight {}",
            face.family, face.path, face.weight
        );
    }
    let mut renderer = Renderer::new(&script, selector);
    renderer.set_frame_size(WIDTH, HEIGHT, WIDTH, HEIGHT);
    let times: Vec<i64> = (0..2000).step_by(400).collect();
    let stats = compare_script(
        &oracle,
        "synthetic-bold",
        &ass,
        &[],
        &script,
        &mut renderer,
        &times,
        false,
    );
    stats.print("synthetic bold");
    assert!(
        stats.within_percent() >= 99.0,
        "synthetic bold: only {:.3}% of pixels are within {TOLERANCE}/255",
        stats.within_percent()
    );
}

/// Dynamic-frame cases generated on the fly: the transition effects and the time-changing tags
/// whose layout and rasterization must match libass at every instant.
#[test]
fn dynamic_effects_match_libass() {
    let Some(oracle) = Oracle::build() else {
        eprintln!("skipping: libass development files or a C compiler are not available");
        return;
    };
    let header = "\u{feff}[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\nScaledBorderAndShadow: yes\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,64,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,3,2,2,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    let cases: &[(&str, &str, &str)] = &[
        (
            "banner-rtl",
            "Banner;10;0;0",
            "This is a banner rolling to the left",
        ),
        (
            "banner-ltr",
            "Banner;10;1;0",
            "This is a banner rolling to the right",
        ),
        (
            "banner-multiline",
            "Banner;10;0;0",
            r"short line\Nlonger second line",
        ),
        (
            "scroll-up",
            "Scroll up;900;100;10",
            "This line scrolls from the bottom to the top",
        ),
        (
            "scroll-down",
            "Scroll down;100;900;10",
            "This line scrolls from the top to the bottom",
        ),
        (
            "move",
            "",
            r"{\move(100,100,1800,900)}A moving subtitle line",
        ),
        ("fade", "", r"{\fad(1200,1200)}A fading subtitle line"),
        ("karaoke", "", r"{\kf80}Ka{\kf80}ra{\kf80}o{\kf80}ke line"),
        (
            "transform-colour",
            "",
            r"{\t(0,3000,\c&H00FF00&)}An animated colour line",
        ),
        (
            "transform-blur",
            "",
            r"{\t(0,3000,\blur10)}An animated blur line",
        ),
        (
            "transform-scale",
            "",
            r"{\t(0,3000,\fscx200\fscy200)}An animated scale line",
        ),
        (
            "transform-size",
            "",
            r"{\t(0,3000,\fs120)}An animated size line",
        ),
    ];
    let times: Vec<i64> = (500..4000).step_by(250).collect();
    let mut total = Stats::default();
    for (name, effect, text) in cases {
        let ass =
            format!("{header}Dialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,{effect},{text}\n");
        let script = parse_script(&ass);
        let mut renderer = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
        renderer.set_frame_size(WIDTH, HEIGHT, WIDTH, HEIGHT);
        let stats = compare_script(
            &oracle,
            name,
            &ass,
            &[],
            &script,
            &mut renderer,
            &times,
            true,
        );
        stats.print(name);
        assert!(
            stats.within_percent() >= 99.0,
            "{name}: only {:.3}% of pixels are within {TOLERANCE}/255",
            stats.within_percent()
        );
        total.merge(&stats);
    }
    total.print("dynamic effects");
}

/// `BorderStyle 3`: the opaque box behind the text, solid and half seen, with and without a
/// shadow.
#[test]
fn opaque_boxes_and_bold_match_libass() {
    let Some(oracle) = Oracle::build() else {
        eprintln!("skipping: libass development files or a C compiler are not available");
        return;
    };
    let cases = [
        ("box-solid", "&H00000000", "&H00000000", "0", "3,10,0"),
        ("box-half", "&H00402418", "&H80402418", "0", "3,10,0"),
        ("box-shadow", "&H00000000", "&H80000000", "0", "3,6,4"),
        ("box-colours", "&H80402418", "&H000000FF", "0", "3,10,0"),
        (
            "box-colours-shadow",
            "&H80402418",
            "&H000000FF",
            "0",
            "3,10,6",
        ),
        (
            "box-no-border-shadow",
            "&H00402418",
            "&H000000FF",
            "0",
            "3,0,4",
        ),
        // Noto Sans is only a variable font here: bold must pick its "Bold" named instance.
        ("outline-bold", "&H00000000", "&H80000000", "-1", "1,3,1.5"),
    ];
    let times = [1000];
    let mut total = Stats::default();
    for (name, outline, back, bold, widths) in cases {
        let ass = format!(
            "\u{feff}[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\nScaledBorderAndShadow: yes\nWrapStyle: 0\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Noto Sans,61,&H00FFFFFF,&H000000FF,{outline},{back},{bold},0,0,0,100,100,0,0,{widths},2,192,192,90,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,Mas se a CIA ficar com o assassino,\\Nesses casos vão ficar abertos\n"
        );
        let script = parse_script(&ass);
        let mut renderer = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
        renderer.set_frame_size(WIDTH, HEIGHT, WIDTH, HEIGHT);
        let stats = compare_script(
            &oracle,
            name,
            &ass,
            &[],
            &script,
            &mut renderer,
            &times,
            true,
        );
        stats.print(name);
        assert!(
            stats.within_percent() >= 99.0,
            "{name}: only {:.3}% of pixels are within {TOLERANCE}/255",
            stats.within_percent()
        );
        total.merge(&stats);
    }
    total.print("opaque boxes and bold");
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn real_episodes_match_libass() {
    real_episodes(false);
}

#[test]
#[ignore]
fn full_real_episodes_match_libass() {
    real_episodes(true);
}

fn real_episodes(full: bool) {
    let only = std::env::var("RPV_RASTER_EPISODE").ok();
    let episodes: Vec<&str> = EPISODES
        .iter()
        .copied()
        .filter(|path| Path::new(path).exists())
        .enumerate()
        .filter(|(index, _)| {
            only.as_deref()
                .and_then(|value| value.parse::<usize>().ok())
                .is_none_or(|wanted| wanted == *index)
        })
        .map(|(_, path)| path)
        .collect();
    if episodes.is_empty() {
        eprintln!("skipping: real episodes not present under /media/SSD/Animes");
        return;
    }
    let Some(oracle) = Oracle::build() else {
        eprintln!("skipping: libass development files or a C compiler are not available");
        return;
    };
    let quick = std::env::var_os("RPV_RASTER_QUICK").is_some();
    let cap = if full {
        usize::MAX
    } else if quick {
        120
    } else {
        600
    };
    let mut total = Stats::default();
    let mut plain = Stats::default();
    let mut fancy = Stats::default();
    for (index, path) in episodes.iter().enumerate() {
        let dir = oracle.root.join(format!("episode-{index}"));
        fs::create_dir_all(&dir).unwrap();
        let Some(material) = extract_episode(Path::new(path), &dir) else {
            eprintln!("{path}: no ASS subtitle track, skipping");
            continue;
        };
        let ass_path = dir.join("episode.ass");
        fs::write(&ass_path, &material.ass).unwrap();
        let fonts_path = dir.join("fonts.txt");
        fs::write(&fonts_path, &material.manifest).unwrap();
        let script = parse_script(&material.ass);
        let mut renderer = Renderer::new(
            &script,
            FontSelector::new(&material.attachments, &script.fonts),
        );
        renderer.set_frame_size(WIDTH, HEIGHT, WIDTH, HEIGHT);

        // Only instants where the track actually shows something: empty frames would count as
        // trivially identical pixels.
        let mut times: Vec<i64> = (0..material.duration_ms)
            .step_by(500)
            .filter(|&time| {
                material
                    .events
                    .iter()
                    .any(|(start, end, _)| *start <= time && time < *end)
            })
            .collect();
        if times.is_empty() {
            times.push(0);
        }
        if times.len() > cap {
            // Sample evenly across the whole episode, still on the 0.5 s grid.
            times = times
                .iter()
                .copied()
                .step_by(times.len().div_ceil(cap))
                .collect();
        }
        let classified: Vec<bool> = times
            .iter()
            .map(|&time| material.fancy_visible(&script, time))
            .collect();
        let stats = compare_script_at(
            &oracle,
            &format!("episode-{index}"),
            &ass_path,
            &fonts_path,
            &script,
            &mut renderer,
            &times,
            true,
        );
        let mut episode_plain = Stats::default();
        let mut episode_fancy = Stats::default();
        for (i, &fancy_frame) in classified.iter().enumerate() {
            if let Some(frame) = stats.frames_detail.get(i) {
                if fancy_frame {
                    episode_fancy.add(frame);
                } else {
                    episode_plain.add(frame);
                }
            }
        }
        eprintln!(
            "{}: {:.3}% within 12/255, mean {:.4}/255, {} frames, worst {:.1} ms CPU",
            path,
            stats.within_percent(),
            stats.mean_difference(),
            stats.frames.len(),
            stats.worst_ms
        );
        eprintln!(
            "  versus libass: worst {:.2}x at {} ms ({:.2} ms ours, {:.2} ms libass), {} frames > 1.5x; frames > 40 ms: {}",
            stats.worst_ratio,
            stats.worst_ratio_time,
            stats.worst_ratio_ms,
            stats.worst_ratio_libass_ms,
            stats.max_ratio_frames,
            stats.over_40_ms
        );
        eprintln!(
            "  versus libass (libass >= 0.5 ms): worst {:.2}x at {} ms ({:.2} ms vs {:.2} ms), {} frames > 1.5x",
            stats.worst_ratio_slow,
            stats.worst_ratio_slow_time,
            stats.worst_ratio_slow_ms,
            stats.worst_ratio_slow_libass_ms,
            stats.slow_over_cap
        );
        eprintln!(
            "  cached path: {} frames, mean {:.4} ms vs libass {:.4} ms, worst {:.2}x, {} frames > 2x (libass >= 0.5 ms)",
            stats.cached_frames,
            stats.cached_ms / stats.cached_frames.max(1) as f64,
            stats.cached_libass_ms / stats.cached_frames.max(1) as f64,
            stats.cached_worst_ratio,
            stats.cached_over_2x
        );
        if episode_plain.pixels > 0 {
            eprintln!(
                "  plain dialogue: {:.3}% within 12/255",
                episode_plain.within_percent()
            );
        }
        if episode_fancy.pixels > 0 {
            eprintln!(
                "  signs/karaoke/vector: {:.3}% within 12/255",
                episode_fancy.within_percent()
            );
        }
        for frame in stats.worst_frames() {
            eprintln!("  worst frame: {frame}");
        }
        for frame in stats.slowest_frames() {
            eprintln!("  slowest frame: {frame}");
        }
        total.merge(&stats);
        plain.merge(&episode_plain);
        fancy.merge(&episode_fancy);
    }
    eprintln!(
        "all episodes: {:.3}% within 12/255, mean {:.4}/255, {} frames",
        total.within_percent(),
        total.mean_difference(),
        total.frames.len()
    );
    eprintln!(
        "  plain dialogue: {:.3}% within 12/255 ({} pixels)",
        plain.within_percent(),
        plain.pixels
    );
    if total.static_frames > 0 {
        eprintln!(
            "  static frames: {} mean {:.3} ms vs libass {:.3} ms ({:.2}x)",
            total.static_frames,
            total.static_ms / total.static_frames as f64,
            total.static_libass_ms / total.static_frames as f64,
            total.static_ms / total.static_libass_ms.max(f64::MIN_POSITIVE),
        );
    }
    if total.dynamic_frames > 0 {
        eprintln!(
            "  dynamic frames: {} mean {:.3} ms vs libass {:.3} ms ({:.2}x), worst {:.2}x, {} > 2x (libass >= 0.2 ms)",
            total.dynamic_frames,
            total.dynamic_ms / total.dynamic_frames as f64,
            total.dynamic_libass_ms / total.dynamic_frames as f64,
            total.dynamic_ms / total.dynamic_libass_ms.max(f64::MIN_POSITIVE),
            total.dynamic_worst_ratio,
            total.dynamic_over_2x,
        );
    }
    for (cause, frames, ms, libass_ms) in total.dynamic_causes() {
        eprintln!(
            "  dynamic {cause}: {frames} frames mean {:.3} ms vs libass {:.3} ms ({:.2}x)",
            ms / frames as f64,
            libass_ms / frames as f64,
            ms / libass_ms.max(f64::MIN_POSITIVE),
        );
    }
    eprintln!(
        "  timing: worst {:.2} ms, {} frames > 40 ms; mean {:.3} ms vs libass {:.3} ms ({:.2}x); worst ratio {:.2}x (libass >= 0.5 ms: {:.2}x at {} ms, {} frames > 1.5x)",
        total.worst_ms,
        total.over_40_ms,
        total.total_ms / total.timing_frames.max(1) as f64,
        total.total_libass_ms / total.timing_frames.max(1) as f64,
        total.total_ms / total.total_libass_ms.max(f64::MIN_POSITIVE),
        total.worst_ratio,
        total.worst_ratio_slow,
        total.worst_ratio_slow_time,
        total.slow_over_cap
    );
    eprintln!(
        "  cached path: {} frames, mean {:.4} ms vs libass {:.4} ms, worst {:.2}x, {} frames > 2x (libass >= 0.5 ms)",
        total.cached_frames,
        total.cached_ms / total.cached_frames.max(1) as f64,
        total.cached_libass_ms / total.cached_frames.max(1) as f64,
        total.cached_worst_ratio,
        total.cached_over_2x
    );
    if fancy.pixels > 0 {
        eprintln!(
            "  signs/karaoke/vector: {:.3}% within 12/255",
            fancy.within_percent()
        );
    }
    assert!(!total.frames.is_empty(), "no real-episode frames compared");
    assert!(
        plain.within_percent() >= 99.0,
        "plain dialogue: only {:.3}% of pixels are within {TOLERANCE}/255",
        plain.within_percent()
    );
    assert!(
        total.within_percent() >= 93.0,
        "all frames: only {:.3}% of pixels are within {TOLERANCE}/255",
        total.within_percent()
    );
}

#[allow(clippy::too_many_arguments)]
fn compare_script(
    oracle: &Oracle,
    name: &str,
    ass: &str,
    attachments: &[(String, std::path::PathBuf)],
    script: &Script,
    renderer: &mut Renderer,
    times: &[i64],
    measure: bool,
) -> Stats {
    let dir = oracle.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let ass_path = dir.join("script.ass");
    fs::write(&ass_path, ass).unwrap();
    let fonts_path = dir.join("fonts.txt");
    let mut manifest = String::new();
    for (font_name, file) in attachments {
        let _ = writeln!(manifest, "{font_name}\t{}", file.display());
    }
    fs::write(&fonts_path, manifest).unwrap();
    compare_script_at(
        oracle,
        name,
        &ass_path,
        &fonts_path,
        script,
        renderer,
        times,
        measure,
    )
}

#[allow(clippy::too_many_arguments)]
fn compare_script_at(
    oracle: &Oracle,
    name: &str,
    ass_path: &Path,
    fonts_path: &Path,
    script: &Script,
    renderer: &mut Renderer,
    times: &[i64],
    measure: bool,
) -> Stats {
    let dir = oracle.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let plan_path = dir.join("plan.txt");
    let mut plan = String::new();
    for time in times {
        let _ = writeln!(plan, "{time}");
    }
    fs::write(&plan_path, plan).unwrap();
    let output = dir.join("oracle.bin");
    oracle.run(ass_path, fonts_path, &plan_path, &output);

    let file = fs::File::open(&output).unwrap();
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"RPVR");
    let width = read_u32(&mut reader);
    let height = read_u32(&mut reader);
    assert_eq!((width, height), (WIDTH, HEIGHT));

    let mut stats = Stats::default();
    let mut theirs = Canvas::new(width, height);
    let mut ours = Canvas::new(width, height);
    for (index, &time) in times.iter().enumerate() {
        let (oracle_images, oracle_ns) = read_images(&mut reader);
        let started = Instant::now();
        let frame = renderer.render(time);
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        theirs.clear();
        for image in &oracle_images {
            theirs.blend(
                image.x,
                image.y,
                image.w,
                image.h,
                image.stride,
                &image.mask,
                image.color,
            );
        }
        ours.clear();
        for image in frame.images.iter() {
            ours.blend(
                image.x,
                image.y,
                image.w,
                image.h,
                image.stride,
                &image.mask,
                image.color,
            );
        }
        if std::env::var_os("RPV_RASTER_DUMP").is_some() {
            for (side, canvas) in [("libass", &theirs), ("ours", &ours)] {
                let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
                // Over a mid grey, so black and white ink both show.
                for px in canvas.data.chunks_exact(4) {
                    let a = 255 - u32::from(px[3]);
                    ppm.extend(
                        px[..3]
                            .iter()
                            .map(|&c| (u32::from(c) + 128 * a / 255) as u8),
                    );
                }
                fs::write(dir.join(format!("{time}-{side}.ppm")), ppm).unwrap();
            }
        }
        let detail = theirs.compare(&ours);
        let cause = if detail.differing > 0 {
            classify_frame(script, time)
        } else {
            "identical"
        };
        stats.add_frame(time, detail, cause);
        if measure && !frame.changed {
            stats.add_cached_timing(elapsed, oracle_ns as f64 / 1.0e6);
        }
        if measure {
            stats.add_timing(
                time,
                elapsed,
                oracle_ns as f64 / 1.0e6,
                has_time_dependent_effect(script, time),
            );
        }
        if index == 0 {
            eprintln!(
                "{name}: {} libass images, {} ours at {time} ms",
                oracle_images.len(),
                frame.images.len()
            );
        }
    }
    stats
}

/// Whether any event visible at `time` carries a tag or transition effect whose value changes
/// with the timestamp. Used to split the timing table into static and dynamic paths.
fn has_time_dependent_effect(script: &Script, time: i64) -> bool {
    script.events.iter().any(|event| {
        let start = i64::from(event.start_cs) * 10;
        let end = i64::from(event.end_cs) * 10;
        if !(start <= time && time < end) {
            return false;
        }
        event.text.contains("\\t")
            || event.text.contains("\\move")
            || event.text.contains("\\fad")
            || event.text.contains("\\k")
            || event.text.contains("\\K")
            || event.effect.starts_with("Banner;")
            || event.effect.starts_with("Scroll up;")
            || event.effect.starts_with("Scroll down;")
    })
}

fn classify_frame(script: &Script, time: i64) -> &'static str {
    // Report the effect most likely to explain an edge mismatch first: a sign with both a
    // vector clip and a Gaussian blur differs because of the blur, not because of the clip.
    let mut cause = "dialogue";
    for event in &script.events {
        if event.kind != EventKind::Dialogue {
            continue;
        }
        let start = i64::from(event.start_cs) * 10;
        let end = i64::from(event.end_cs) * 10;
        if !(start <= time && time < end) {
            continue;
        }
        if event.text.contains("\\p") {
            return "vector drawing";
        }
        if event.text.contains("\\kf") || event.text.contains("\\K") || event.text.contains("\\ko")
        {
            return "karaoke";
        }
        if event.text.contains("\\blur") || event.text.contains("\\be") {
            return "blur";
        }
        if event.text.contains("\\frx")
            || event.text.contains("\\fry")
            || event.text.contains("\\fax")
            || event.text.contains("\\fay")
        {
            cause = "3d transform";
        } else if event.text.contains("\\clip(") || event.text.contains("\\iclip(") {
            cause = "vector clip";
        } else if event.text.contains("\\k") {
            cause = "karaoke";
        }
    }
    cause
}

struct Oracle {
    binary: PathBuf,
    root: PathBuf,
}

impl Oracle {
    fn build() -> Option<Self> {
        if !has_libass_dev() || !has_cc() {
            return None;
        }
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = manifest_dir.join("../../target/raster-oracle");
        fs::create_dir_all(&root).ok()?;
        let binary = root.join("raster-oracle");
        let source = manifest_dir.join("tests/raster-oracle.c");
        let status = Command::new("cc")
            .args(["-O2", "-o"])
            .arg(&binary)
            .arg(&source)
            .arg("-lass")
            .status()
            .ok()?;
        status.success().then_some(Self { binary, root })
    }

    fn run(&self, ass: &Path, fonts: &Path, plan: &Path, output: &Path) {
        let status = Command::new(&self.binary)
            .arg(ass)
            .arg(fonts)
            .arg(plan)
            .arg(WIDTH.to_string())
            .arg(HEIGHT.to_string())
            .arg(output)
            .stdout(Stdio::null())
            .status()
            .expect("oracle runs");
        assert!(status.success(), "raster oracle failed");
    }
}

fn read_u32(reader: &mut impl Read) -> u32 {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

fn read_i32(reader: &mut impl Read) -> i32 {
    read_u32(reader) as i32
}

fn read_u64(reader: &mut impl Read) -> u64 {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes).unwrap();
    u64::from_le_bytes(bytes)
}

fn read_images(reader: &mut impl Read) -> (Vec<Image>, u64) {
    let _time = read_u64(reader) as i64;
    let render_ns = read_u64(reader);
    let count = read_u32(reader);
    let mut images = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let x = read_i32(reader);
        let y = read_i32(reader);
        let w = read_u32(reader);
        let h = read_u32(reader);
        let stride = read_u32(reader);
        let color = read_u32(reader);
        let mut mask = vec![0u8; stride as usize * h as usize];
        reader.read_exact(&mut mask).unwrap();
        images.push(Image {
            x,
            y,
            w,
            h,
            stride,
            mask: mask.into(),
            color,
        });
    }
    (images, render_ns)
}

struct Canvas {
    width: u32,
    height: u32,
    /// Premultiplied RGBA, like libass's own test program before the final unpremultiply.
    data: Vec<u8>,
    touched: Option<(i32, i32, i32, i32)>,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Self {
        Canvas {
            width,
            height,
            data: vec![0; width as usize * height as usize * 4],
            touched: None,
        }
    }

    fn clear(&mut self) {
        if let Some((x0, y0, x1, y1)) = self.touched {
            let stride = self.width as usize * 4;
            for y in y0.max(0)..y1.min(self.height as i32) {
                let start = y as usize * stride + x0.max(0) as usize * 4;
                let end = y as usize * stride + x1.min(self.width as i32) as usize * 4;
                self.data[start..end].fill(0);
            }
        }
        self.touched = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn blend(&mut self, x: i32, y: i32, w: u32, h: u32, stride: u32, mask: &[u8], color: u32) {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = (
            (x + w as i32).min(self.width as i32),
            (y + h as i32).min(self.height as i32),
        );
        if x1 > x0 && y1 > y0 {
            self.touched = Some(match self.touched {
                None => (x0, y0, x1, y1),
                Some((ax, ay, bx, by)) => (ax.min(x0), ay.min(y0), bx.max(x1), by.max(y1)),
            });
        }
        let r = (color >> 24) & 0xff;
        let g = (color >> 16) & 0xff;
        let b = (color >> 8) & 0xff;
        let alpha = 255 - (color & 0xff);
        let rounding = 255 * 255 / 2;
        for row in 0..h as i32 {
            let py = y + row;
            if py < 0 || py >= self.height as i32 {
                continue;
            }
            for col in 0..w as i32 {
                let px = x + col;
                if px < 0 || px >= self.width as i32 {
                    continue;
                }
                let coverage = u32::from(mask[row as usize * stride as usize + col as usize]);
                let k = coverage * alpha;
                let index = (py as usize * self.width as usize + px as usize) * 4;
                for (channel, source) in [(0, r), (1, g), (2, b), (3, 255)] {
                    let dst = u32::from(self.data[index + channel]);
                    self.data[index + channel] =
                        ((k * source + (255 * 255 - k) * dst + rounding) / (255 * 255)) as u8;
                }
            }
        }
    }

    #[allow(clippy::chunks_exact_to_as_chunks)]
    fn compare(&self, other: &Canvas) -> FrameDiff {
        let mut differing = 0u64;
        let mut total_difference = 0u64;
        let mut interior = 0u64;
        let mut partial = 0u64;
        let mut coverage = 0u64;
        let bbox = match (self.touched, other.touched) {
            (None, None) => None,
            (a, b) => {
                let a = a.unwrap_or((0, 0, 0, 0));
                let b = b.unwrap_or((0, 0, 0, 0));
                Some((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
            }
        };
        if let Some((x0, y0, x1, y1)) = bbox {
            let x0 = x0.max(0) as usize;
            let x1 = x1.min(self.width as i32).max(0) as usize;
            let y0 = y0.max(0) as usize;
            let y1 = y1.min(self.height as i32).max(0) as usize;
            let row_pixels = x1.saturating_sub(x0);
            for y in y0..y1 {
                let start = (y * self.width as usize + x0) * 4;
                let end = start + row_pixels * 4;
                let a = &self.data[start..end];
                let b = &other.data[start..end];
                for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
                    let mut worst = 0i32;
                    for channel in 0..4 {
                        let delta = i32::from(pa[channel]) - i32::from(pb[channel]);
                        worst = worst.max(delta.abs());
                        total_difference += delta.unsigned_abs() as u64;
                    }
                    if worst > TOLERANCE {
                        differing += 1;
                        if pa[3] == 255 && pb[3] == 255 {
                            interior += 1;
                        } else {
                            partial += 1;
                        }
                        if (pa[3] > 0) != (pb[3] > 0) {
                            coverage += 1;
                        }
                    }
                }
            }
        }
        FrameDiff {
            differing,
            checked: u64::from(self.width) * u64::from(self.height),
            total_difference,
            interior,
            partial,
            coverage,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameDiff {
    differing: u64,
    checked: u64,
    total_difference: u64,
    /// Differing pixels where both canvases are fully opaque.
    interior: u64,
    /// Differing pixels where at least one canvas is partially transparent.
    partial: u64,
    /// Pixels covered by only one of the two canvases.
    coverage: u64,
}

/// A frame exceeds the task's cap when it takes 1.5x libass or more, unless libass itself is
/// below a floor where scheduling noise dominates the ratio.
fn ratio_over_cap(ours_ms: f64, libass_ms: f64) -> bool {
    libass_ms >= 0.2 && ours_ms > 1.5 * libass_ms
}

#[derive(Default)]
struct Stats {
    frames: Vec<FrameRecord>,
    frames_detail: Vec<FrameDiff>,
    pixels: u64,
    differing: u64,
    total_difference: u64,
    worst_ms: f64,
    total_ms: f64,
    total_libass_ms: f64,
    timing_frames: usize,
    /// Worst ratio of our render time to libass's on the same instant.
    worst_ratio: f64,
    worst_ratio_time: i64,
    worst_ratio_ms: f64,
    worst_ratio_libass_ms: f64,
    /// Worst ratio per episode, used for the report.
    max_ratio_frames: usize,
    /// Frames that took more than the task's absolute 40 ms cap.
    over_40_ms: usize,
    /// Worst ratio restricted to frames where libass itself took at least 0.5 ms, so timer
    /// noise on a 20 us cached frame does not dominate the comparison.
    worst_ratio_slow: f64,
    worst_ratio_slow_time: i64,
    worst_ratio_slow_ms: f64,
    worst_ratio_slow_libass_ms: f64,
    slow_over_cap: usize,
    /// Frames where the renderer returned its previous image list unchanged.
    cached_frames: usize,
    cached_ms: f64,
    cached_libass_ms: f64,
    cached_worst_ratio: f64,
    cached_over_2x: usize,
    dynamic_frames: usize,
    dynamic_ms: f64,
    dynamic_libass_ms: f64,
    dynamic_worst_ratio: f64,
    dynamic_over_2x: usize,
    static_frames: usize,
    static_ms: f64,
    static_libass_ms: f64,
}

struct FrameRecord {
    time: i64,
    cause: &'static str,
    percent: f64,
    mean: f64,
    ms: f64,
    libass_ms: f64,
    interior: u64,
    partial: u64,
    coverage: u64,
    dynamic: bool,
}

impl Stats {
    fn add_frame(&mut self, time: i64, diff: FrameDiff, cause: &'static str) {
        let percent = if diff.checked == 0 {
            100.0
        } else {
            (diff.checked - diff.differing) as f64 * 100.0 / diff.checked as f64
        };
        let mean = if diff.checked == 0 {
            0.0
        } else {
            diff.total_difference as f64 / diff.checked as f64 / 4.0
        };
        self.frames.push(FrameRecord {
            time,
            cause,
            percent,
            mean,
            ms: 0.0,
            libass_ms: 0.0,
            interior: diff.interior,
            partial: diff.partial,
            coverage: diff.coverage,
            dynamic: false,
        });
        self.frames_detail.push(diff);
        self.pixels += diff.checked;
        self.differing += diff.differing;
        self.total_difference += diff.total_difference;
    }

    fn add_cached_timing(&mut self, ms: f64, libass_ms: f64) {
        self.cached_frames += 1;
        self.cached_ms += ms;
        self.cached_libass_ms += libass_ms;
        if libass_ms > 0.0 {
            let ratio = ms / libass_ms;
            self.cached_worst_ratio = self.cached_worst_ratio.max(ratio);
            if libass_ms >= 0.5 && ratio > 2.0 {
                self.cached_over_2x += 1;
            }
        }
    }

    fn add_timing(&mut self, time: i64, ms: f64, libass_ms: f64, dynamic: bool) {
        if dynamic {
            self.dynamic_frames += 1;
            self.dynamic_ms += ms;
            self.dynamic_libass_ms += libass_ms;
            if libass_ms >= 0.2 {
                let ratio = ms / libass_ms;
                self.dynamic_worst_ratio = self.dynamic_worst_ratio.max(ratio);
                if ratio > 2.0 {
                    self.dynamic_over_2x += 1;
                }
            }
        } else {
            self.static_frames += 1;
            self.static_ms += ms;
            self.static_libass_ms += libass_ms;
        }
        self.worst_ms = self.worst_ms.max(ms);
        self.total_ms += ms;
        self.total_libass_ms += libass_ms;
        self.timing_frames += 1;
        if let Some(last) = self.frames.last_mut() {
            last.ms = ms;
            last.libass_ms = libass_ms;
            last.dynamic = dynamic;
        }
        if libass_ms > 0.0 {
            let ratio = ms / libass_ms;
            if ratio > self.worst_ratio {
                self.worst_ratio = ratio;
                self.worst_ratio_time = time;
                self.worst_ratio_ms = ms;
                self.worst_ratio_libass_ms = libass_ms;
            }
        }
        if ratio_over_cap(ms, libass_ms) {
            self.max_ratio_frames += 1;
        }
        if ms > 40.0 {
            self.over_40_ms += 1;
        }
        if libass_ms >= 0.5 {
            let ratio = ms / libass_ms;
            if ratio > self.worst_ratio_slow {
                self.worst_ratio_slow = ratio;
                self.worst_ratio_slow_time = time;
                self.worst_ratio_slow_ms = ms;
                self.worst_ratio_slow_libass_ms = libass_ms;
            }
            if ratio > 1.5 {
                self.slow_over_cap += 1;
            }
        }
    }

    fn add(&mut self, diff: &FrameDiff) {
        self.pixels += diff.checked;
        self.differing += diff.differing;
        self.total_difference += diff.total_difference;
        self.frames_detail.push(*diff);
    }

    fn merge(&mut self, other: &Stats) {
        self.pixels += other.pixels;
        self.differing += other.differing;
        self.total_difference += other.total_difference;
        self.worst_ms = self.worst_ms.max(other.worst_ms);
        self.total_ms += other.total_ms;
        self.total_libass_ms += other.total_libass_ms;
        self.timing_frames += other.timing_frames;
        if other.worst_ratio > self.worst_ratio {
            self.worst_ratio = other.worst_ratio;
            self.worst_ratio_time = other.worst_ratio_time;
            self.worst_ratio_ms = other.worst_ratio_ms;
            self.worst_ratio_libass_ms = other.worst_ratio_libass_ms;
        }
        self.max_ratio_frames += other.max_ratio_frames;
        self.over_40_ms += other.over_40_ms;
        self.slow_over_cap += other.slow_over_cap;
        self.cached_frames += other.cached_frames;
        self.cached_ms += other.cached_ms;
        self.cached_libass_ms += other.cached_libass_ms;
        self.cached_worst_ratio = self.cached_worst_ratio.max(other.cached_worst_ratio);
        self.cached_over_2x += other.cached_over_2x;
        self.dynamic_frames += other.dynamic_frames;
        self.dynamic_ms += other.dynamic_ms;
        self.dynamic_libass_ms += other.dynamic_libass_ms;
        self.dynamic_worst_ratio = self.dynamic_worst_ratio.max(other.dynamic_worst_ratio);
        self.dynamic_over_2x += other.dynamic_over_2x;
        self.static_frames += other.static_frames;
        self.static_ms += other.static_ms;
        self.static_libass_ms += other.static_libass_ms;
        if other.worst_ratio_slow > self.worst_ratio_slow {
            self.worst_ratio_slow = other.worst_ratio_slow;
            self.worst_ratio_slow_time = other.worst_ratio_slow_time;
            self.worst_ratio_slow_ms = other.worst_ratio_slow_ms;
            self.worst_ratio_slow_libass_ms = other.worst_ratio_slow_libass_ms;
        }
        self.frames
            .extend(other.frames.iter().map(|frame| FrameRecord {
                time: frame.time,
                cause: frame.cause,
                percent: frame.percent,
                mean: frame.mean,
                ms: frame.ms,
                libass_ms: frame.libass_ms,
                interior: frame.interior,
                partial: frame.partial,
                coverage: frame.coverage,
                dynamic: frame.dynamic,
            }));
        self.frames_detail.extend_from_slice(&other.frames_detail);
    }

    fn within_percent(&self) -> f64 {
        if self.pixels == 0 {
            100.0
        } else {
            (self.pixels - self.differing) as f64 * 100.0 / self.pixels as f64
        }
    }

    fn mean_difference(&self) -> f64 {
        if self.pixels == 0 {
            0.0
        } else {
            self.total_difference as f64 / self.pixels as f64
        }
    }

    /// Per-cause timing for dynamic frames where libass actually did work.
    fn dynamic_causes(&self) -> Vec<(&'static str, usize, f64, f64)> {
        let mut rows: Vec<(&'static str, usize, f64, f64)> = Vec::new();
        for frame in &self.frames {
            if !frame.dynamic || frame.libass_ms < 0.2 {
                continue;
            }
            if let Some(row) = rows.iter_mut().find(|row| row.0 == frame.cause) {
                row.1 += 1;
                row.2 += frame.ms;
                row.3 += frame.libass_ms;
            } else {
                rows.push((frame.cause, 1, frame.ms, frame.libass_ms));
            }
        }
        rows.sort_by(|a, b| b.2.total_cmp(&a.2));
        rows
    }

    fn print(&self, name: &str) {
        eprintln!(
            "{name}: {:.3}% within 12/255, mean {:.4}/255, {} frames",
            self.within_percent(),
            self.mean_difference(),
            self.frames.len()
        );
        if self.timing_frames > 0 {
            eprintln!(
                "  CPU per frame: mean {:.2} ms, worst {:.2} ms",
                self.total_ms / self.timing_frames as f64,
                self.worst_ms
            );
            eprintln!(
                "  worst vs libass: {:.2}x at {} ms ({:.2} ms ours, {:.2} ms libass), {} frames > 1.5x",
                self.worst_ratio,
                self.worst_ratio_time,
                self.worst_ratio_ms,
                self.worst_ratio_libass_ms,
                self.max_ratio_frames
            );
        }
        if self.dynamic_frames + self.static_frames > 0 {
            if self.static_frames > 0 {
                eprintln!(
                    "  static frames: {} mean {:.3} ms vs libass {:.3} ms ({:.2}x)",
                    self.static_frames,
                    self.static_ms / self.static_frames as f64,
                    self.static_libass_ms / self.static_frames as f64,
                    self.static_ms / self.static_libass_ms.max(f64::MIN_POSITIVE),
                );
            }
            if self.dynamic_frames > 0 {
                eprintln!(
                    "  dynamic frames: {} mean {:.3} ms vs libass {:.3} ms ({:.2}x), worst {:.2}x, {} > 2x (libass >= 0.2 ms)",
                    self.dynamic_frames,
                    self.dynamic_ms / self.dynamic_frames as f64,
                    self.dynamic_libass_ms / self.dynamic_frames as f64,
                    self.dynamic_ms / self.dynamic_libass_ms.max(f64::MIN_POSITIVE),
                    self.dynamic_worst_ratio,
                    self.dynamic_over_2x,
                );
            }
        }
        for frame in self.worst_frames() {
            eprintln!("  worst frame: {frame}");
        }
    }

    fn slowest_frames(&self) -> Vec<String> {
        let mut slow: Vec<&FrameRecord> = self.frames.iter().collect();
        slow.sort_by(|a, b| b.ms.total_cmp(&a.ms));
        slow.into_iter()
            .take(5)
            .map(|frame| {
                format!(
                    "{}ms {}: {:.2}% within, ours {:.2} ms vs libass {:.2} ms",
                    frame.time, frame.cause, frame.percent, frame.ms, frame.libass_ms
                )
            })
            .collect()
    }

    fn worst_frames(&self) -> Vec<String> {
        let mut worst: Vec<&FrameRecord> = self.frames.iter().collect();
        worst.sort_by(|a, b| a.percent.total_cmp(&b.percent));
        worst
            .into_iter()
            .take(5)
            .map(|frame| {
                format!(
                    "{}ms {}: {:.2}% within (mean {:.2}/255, ours {:.2} ms vs libass {:.2} ms, interior {}, partial {}, coverage {})",
                    frame.time,
                    frame.cause,
                    frame.percent,
                    frame.mean,
                    frame.ms,
                    frame.libass_ms,
                    frame.interior,
                    frame.partial,
                    frame.coverage
                )
            })
            .collect()
    }
}

struct Material {
    ass: String,
    manifest: String,
    attachments: Vec<rpv_core::Attachment>,
    duration_ms: i64,
    events: Vec<(i64, i64, String)>,
}

impl Material {
    fn fancy_visible(&self, script: &Script, time: i64) -> bool {
        let _ = script;
        self.events.iter().any(|(start, end, text)| {
            *start <= time
                && time < *end
                && (text.contains("\\k")
                    || text.contains("\\K")
                    || text.contains("\\p")
                    || text.contains("\\clip(")
                    || text.contains("\\iclip(")
                    || text.contains("\\fr")
                    || text.contains("\\fa")
                    || text.contains("\\blur")
                    || text.contains("\\be")
                    || text.contains("\\t("))
        })
    }
}

fn extract_episode(path: &Path, dir: &Path) -> Option<Material> {
    let mut demuxer = MkvDemuxer::open(path).ok()?;
    let attachments = demuxer.attachments().to_vec();
    let streams: Vec<_> = demuxer
        .streams()
        .iter()
        .filter(|stream| stream.kind == StreamKind::Subtitle && stream.codec == Codec::Ass)
        .cloned()
        .collect();
    let stream = streams.first()?;
    let header = String::from_utf8_lossy(&stream.extradata).into_owned();
    let mut events = Vec::new();
    while let Some(packet) = demuxer.read_packet().ok()? {
        if packet.stream != stream.index {
            continue;
        }
        if let Some(event) = ass_packet(&packet, stream.time_base) {
            events.push(event);
        }
    }
    let duration_ms = events
        .iter()
        .map(|event: &PacketEvent| event.end_ms)
        .max()
        .unwrap_or(0);
    let mut ass = header;
    if !ass.ends_with('\n') {
        ass.push('\n');
    }
    ass.push_str("[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");
    let mut event_text = Vec::new();
    for event in &events {
        event_text.push((event.start_ms, event.end_ms, event.text.clone()));
        let _ = writeln!(
            ass,
            "Dialogue: {},{},{},{},{},{},{},{},{},{}",
            event.layer,
            timecode(event.start_ms),
            timecode(event.end_ms),
            event.style,
            event.name,
            event.margin_l,
            event.margin_r,
            event.margin_v,
            event.effect,
            event.text
        );
    }

    let mut manifest = String::new();
    let font_dir = dir.join("fonts");
    fs::create_dir_all(&font_dir).ok()?;
    for (index, attachment) in attachments.iter().enumerate() {
        let file = font_dir.join(format!("a{index:03}.font"));
        if fs::write(&file, &attachment.data).is_ok() {
            let _ = writeln!(manifest, "{}\t{}", attachment.name, file.display());
        }
    }
    // Embedded [Fonts] data must be registered with libass too.
    let parsed = parse_script(&ass);
    for (index, font) in parsed.fonts.iter().enumerate() {
        let file = font_dir.join(format!("e{index:03}.font"));
        if fs::write(&file, &font.data).is_ok() {
            let _ = writeln!(manifest, "{}\t{}", font.name, file.display());
        }
    }
    Some(Material {
        ass,
        manifest,
        attachments,
        duration_ms,
        events: event_text,
    })
}

struct PacketEvent {
    layer: i32,
    start_ms: i64,
    end_ms: i64,
    style: String,
    name: String,
    margin_l: String,
    margin_r: String,
    margin_v: String,
    effect: String,
    text: String,
}

fn ass_packet(packet: &Packet, time_base: Rational) -> Option<PacketEvent> {
    let data = str::from_utf8(&packet.data)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    let fields: Vec<&str> = data.splitn(9, ',').collect();
    if fields.len() != 9 {
        return None;
    }
    let start_ms = to_ms(packet.pts?, time_base);
    let end_ms = packet
        .duration
        .map(|duration| start_ms + to_ms(duration, time_base))
        .filter(|end| *end > start_ms)
        .unwrap_or(start_ms + 5000);
    Some(PacketEvent {
        layer: fields[1].trim().parse().unwrap_or(0),
        start_ms,
        end_ms,
        style: fields[2].trim().to_string(),
        name: fields[3].trim().to_string(),
        margin_l: fields[4].trim().to_string(),
        margin_r: fields[5].trim().to_string(),
        margin_v: fields[6].trim().to_string(),
        effect: fields[7].trim().to_string(),
        text: fields[8].to_string(),
    })
}

fn to_ms(value: i64, time_base: Rational) -> i64 {
    let numerator = time_base.num;
    let denominator = time_base.den.max(1);
    (value.saturating_mul(numerator).saturating_mul(1000) / denominator).max(0)
}

fn timecode(ms: i64) -> String {
    let ms = ms.max(0);
    let hours = ms / 3_600_000;
    let minutes = (ms / 60_000) % 60;
    let seconds = (ms / 1000) % 60;
    let centiseconds = (ms / 10) % 100;
    format!("{hours}:{minutes:02}:{seconds:02}.{centiseconds:02}")
}

fn has_libass_dev() -> bool {
    Command::new("pkg-config")
        .args(["--exists", "libass"])
        .status()
        .is_ok_and(|status| status.success())
}

fn has_cc() -> bool {
    Command::new("cc")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}
