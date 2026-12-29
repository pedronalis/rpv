//! Cross-platform `test-data/` generator and H.264 FATE conformance fetcher.
//!
//! Unifies `generate-media.sh`, `generate-containers.py`, `generate-ts.sh`,
//! `generate-avi.sh`, `avi-opendml.py`, `generate-mp4-edge.sh`,
//! `generate-mkv-edge.sh`, `controls.mkv`, the 6 H.264 FATE vectors used by
//! `rpv --lib`, and `h5-review/*` with zero external crate dependencies.

mod binary;
mod sha256;
mod tools;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tools::{
    Tools, discover_tools, find_arial_font, non_empty, run_ffmpeg, run_mkvmerge, should_generate,
};

struct Options {
    out: PathBuf,
    force: bool,
    no_mkvmerge: bool,
}

const FATE_BASE_URL: &str = "https://fate-suite.ffmpeg.org/h264-conformance";

const H264_FATE_VECTORS: &[(&str, &str)] = &[
    (
        "BA1_Sony_D.jsv",
        "90c84dee7e57151b80918e4b81910d33885fba2ce131fa119e1753c1892086fc",
    ),
    (
        "BA_MW_D.264",
        "47c59fbe8de6edad04457b8b412579d10cf6ecf87393f252cb2493f9c20dca32",
    ),
    (
        "CABA1_Sony_D.jsv",
        "eade82fff74fba464a7fbd89bd455b867877a6dce657f2f438e3a06662582cec",
    ),
    (
        "FM1_BT_B.h264",
        "0d55226469e9515a4b80a086f3f419e9407ce452422b7afc3c04220f9cbe2568",
    ),
    (
        "FRext/HPCV_BRCM_A.264",
        "87858e53b1d9b121efaf3e6f8adec967e7b74c0c9e2223e3b7e8b81c448d4176",
    ),
    (
        "MIDR_MW_D.264",
        "b39ba07a9734328a61d23ebc798ce32a17d6a88290d92501e94e5da731ba2a49",
    ),
];

const SAMPLE_SRT: &str = "\
1
00:00:00,000 --> 00:00:01,500
Ação e vídeo

2
00:00:01,000 --> 00:00:02,000
日本語の字幕
";

const SAMPLE_ASS: &str = "\
[Script Info]
ScriptType: v4.00+
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,40,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\\an8}مرحبا بالعالم
";

fn default_out_dir() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("../..").join("test-data")
}

fn parse_args() -> Result<Option<Options>, String> {
    let mut out = default_out_dir();
    let mut force = false;
    let mut no_mkvmerge = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!(
                    "Usage: rpv-test-data [--out <dir>] [--force] [--no-mkvmerge]\n\n\
                     Generates synthetic test-data fixtures and downloads the 6 H.264 FATE\n\
                     conformance vectors (2.48 MiB) required by `cargo test -p rpv --lib`.\n\n\
                     Environment overrides: RPV_FFMPEG, RPV_FFPROBE, RPV_MKVMERGE, RPV_CURL, RPV_TEST_FONT"
                );
                return Ok(None);
            }
            Some("--out") => {
                let value = args.next().ok_or("--out requires a directory path")?;
                out = PathBuf::from(value);
            }
            Some("--force") => force = true,
            Some("--no-mkvmerge") => no_mkvmerge = true,
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy())),
        }
    }
    Ok(Some(Options {
        out,
        force,
        no_mkvmerge,
    }))
}

#[derive(Default)]
struct Stats {
    generated: usize,
    skipped: usize,
}

fn a(s: &str) -> &OsStr {
    OsStr::new(s)
}

fn p(path: &Path) -> &OsStr {
    path.as_os_str()
}

fn generate_media(tools: &Tools, out: &Path, force: bool, stats: &mut Stats) -> Result<(), String> {
    for (name, encoder, pixel, extra) in [
        ("h264", "libx264", "yuv420p", &["-preset", "ultrafast"][..]),
        (
            "hevc",
            "libx265",
            "yuv420p10le",
            &[
                "-preset",
                "ultrafast",
                "-x265-params",
                "pools=4:frame-threads=2",
            ][..],
        ),
        (
            "av1",
            "libsvtav1",
            "yuv420p",
            &["-preset", "12", "-svtav1-params", "lp=4"][..],
        ),
    ] {
        let target = out.join(format!("{name}.mkv"));
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        let mut args = vec![
            a("-threads"),
            a("4"),
            a("-f"),
            a("lavfi"),
            a("-i"),
            a("testsrc2=size=320x180:rate=24000/1001:duration=2"),
            a("-c:v"),
            a(encoder),
        ];
        args.extend(extra.iter().map(|s| a(s)));
        args.extend([a("-threads"), a("4"), a("-pix_fmt"), a(pixel)]);
        run_ffmpeg(tools, &target, &args)?;
        stats.generated += 1;
    }

    for codec in ["aac", "ac3", "eac3", "libopus", "flac"] {
        let target = out.join(format!("{codec}.mka"));
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        run_ffmpeg(
            tools,
            &target,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=48000:duration=2"),
                a("-c:a"),
                a(codec),
                a("-threads"),
                a("4"),
            ],
        )?;
        stats.generated += 1;
    }

    let center = out.join("center.mka");
    if should_generate(&center, force) {
        run_ffmpeg(
            tools,
            &center,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("aevalsrc=0|0|0.2*sin(2*PI*440*t)|0|0|0:s=48000:d=0.1:c=5.1"),
                a("-c:a"),
                a("flac"),
                a("-threads"),
                a("4"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }
    Ok(())
}

fn write_text_utf8(
    path: &Path,
    content: &str,
    force: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    if !should_generate(path, force) {
        stats.skipped += 1;
        return Ok(());
    }
    fs::write(path, content.as_bytes()).map_err(|e| format!("write {}: {e}", path.display()))?;
    stats.generated += 1;
    Ok(())
}

fn generate_containers(
    tools: &Tools,
    out: &Path,
    force: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let srt = out.join("sample.srt");
    let ass = out.join("sample.ass");
    write_text_utf8(&srt, SAMPLE_SRT, force, stats)?;
    write_text_utf8(&ass, SAMPLE_ASS, force, stats)?;

    let font = find_arial_font().ok_or_else(|| {
        "could not find a TrueType font to attach to matrix-*.mkv; set RPV_TEST_FONT to a .ttf path"
            .to_string()
    })?;
    let font_filename = font
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("arial.ttf");
    let font_meta = format!("filename={font_filename}");

    for video in ["h264", "hevc", "av1"] {
        let video_in = out.join(format!("{video}.mkv"));
        for audio in ["aac", "ac3", "eac3", "libopus", "flac"] {
            let audio_in = out.join(format!("{audio}.mka"));
            let target = out.join(format!("matrix-{video}-{audio}.mkv"));
            if !should_generate(&target, force) {
                stats.skipped += 1;
                continue;
            }
            run_ffmpeg(
                tools,
                &target,
                &[
                    a("-threads"),
                    a("4"),
                    a("-i"),
                    p(&video_in),
                    a("-i"),
                    p(&audio_in),
                    a("-i"),
                    p(&srt),
                    a("-i"),
                    p(&ass),
                    a("-map"),
                    a("0:v"),
                    a("-map"),
                    a("1:a"),
                    a("-map"),
                    a("2:s"),
                    a("-map"),
                    a("3:s"),
                    a("-c"),
                    a("copy"),
                    a("-metadata:s:a:0"),
                    a("language=jpn"),
                    a("-metadata:s:s:0"),
                    a("language=por"),
                    a("-metadata:s:s:1"),
                    a("language=ara"),
                    a("-attach"),
                    p(&font),
                    a("-metadata:s:t:0"),
                    a("mimetype=application/x-truetype-font"),
                    a("-metadata:s:t:0"),
                    a(&font_meta),
                ],
            )?;
            stats.generated += 1;
        }
    }

    let aac_mka = out.join("aac.mka");
    for video in ["h264", "hevc", "av1"] {
        let video_in = out.join(format!("{video}.mkv"));
        for fragmented in [false, true] {
            let suffix = if fragmented { "-fragmented" } else { "" };
            let target = out.join(format!("{video}{suffix}.mp4"));
            if !should_generate(&target, force) {
                stats.skipped += 1;
                continue;
            }
            let mut args = vec![
                a("-threads"),
                a("4"),
                a("-i"),
                p(&video_in),
                a("-i"),
                p(&aac_mka),
                a("-map"),
                a("0:v"),
                a("-map"),
                a("1:a"),
                a("-c"),
                a("copy"),
            ];
            if fragmented {
                args.extend([
                    a("-movflags"),
                    a("frag_keyframe+empty_moov+default_base_moof"),
                ]);
            }
            run_ffmpeg(tools, &target, &args)?;
            stats.generated += 1;
        }
    }

    for (src_name, dst_name) in [
        ("matrix-h264-aac.mkv", "truncated.mkv"),
        ("h264.mp4", "truncated.mp4"),
    ] {
        let dst = out.join(dst_name);
        if !should_generate(&dst, force) {
            stats.skipped += 1;
            continue;
        }
        let data = fs::read(out.join(src_name)).map_err(|e| format!("read {src_name}: {e}"))?;
        fs::write(&dst, &data[..data.len() / 2])
            .map_err(|e| format!("write {}: {e}", dst.display()))?;
        stats.generated += 1;
    }

    let h264_mkv = out.join("h264.mkv");
    let no_dur = out.join("no-duration.mkv");
    if should_generate(&no_dur, force) {
        run_ffmpeg(
            tools,
            &no_dur,
            &[
                a("-threads"),
                a("4"),
                a("-i"),
                p(&h264_mkv),
                a("-c"),
                a("copy"),
                a("-live"),
                a("1"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let audio_tail = out.join("audio-tail.mkv");
    if should_generate(&audio_tail, force) {
        run_ffmpeg(
            tools,
            &audio_tail,
            &[
                a("-threads"),
                a("4"),
                a("-i"),
                p(&h264_mkv),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=sample_rate=48000:duration=3"),
                a("-c:v"),
                a("copy"),
                a("-c:a"),
                a("aac"),
                a("-threads"),
                a("4"),
                a("-live"),
                a("1"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let h264_mp4 = out.join("h264.mp4");
    for (name, extra) in [
        (
            "h264-multifragment.mp4",
            &[
                "-movflags",
                "frag_keyframe+empty_moov+default_base_moof",
                "-frag_duration",
                "500000",
            ][..],
        ),
        (
            "h264-explicit-base.mp4",
            &[
                "-movflags",
                "frag_keyframe+empty_moov",
                "-frag_duration",
                "500000",
            ][..],
        ),
        ("h264-offset.mp4", &["-output_ts_offset", "0.5"][..]),
        ("h264-faststart.mp4", &["-movflags", "faststart"][..]),
    ] {
        let target = out.join(name);
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        let mut args = vec![
            a("-threads"),
            a("4"),
            a("-i"),
            p(&h264_mp4),
            a("-map"),
            a("0"),
            a("-c"),
            a("copy"),
        ];
        args.extend(extra.iter().map(|s| a(s)));
        run_ffmpeg(tools, &target, &args)?;
        stats.generated += 1;
    }

    let wide = out.join("h264-wide.mp4");
    if should_generate(&wide, force) {
        let blob = fs::read(&h264_mp4).map_err(|e| format!("read h264.mp4: {e}"))?;
        let widened = binary::wide_movie(&blob)?;
        fs::write(&wide, widened).map_err(|e| format!("write h264-wide.mp4: {e}"))?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    for codec in ["ac3", "eac3", "libopus", "flac"] {
        let target = out.join(format!("mp4-{codec}.mp4"));
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        let audio_in = out.join(format!("{codec}.mka"));
        run_ffmpeg(
            tools,
            &target,
            &[
                a("-threads"),
                a("4"),
                a("-i"),
                p(&h264_mkv),
                a("-i"),
                p(&audio_in),
                a("-map"),
                a("0:v"),
                a("-map"),
                a("1:a"),
                a("-c"),
                a("copy"),
                a("-strict"),
                a("-2"),
            ],
        )?;
        stats.generated += 1;
    }

    for (codec, encoder) in [("vp9", "libvpx-vp9"), ("mpeg4", "mpeg4")] {
        let target = out.join(format!("mp4-{codec}.mp4"));
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        run_ffmpeg(
            tools,
            &target,
            &[
                a("-threads"),
                a("4"),
                a("-i"),
                p(&h264_mkv),
                a("-i"),
                p(&aac_mka),
                a("-map"),
                a("0:v"),
                a("-map"),
                a("1:a"),
                a("-c:v"),
                a(encoder),
                a("-threads"),
                a("4"),
                a("-c:a"),
                a("copy"),
            ],
        )?;
        stats.generated += 1;
    }

    let mp4_mp3 = out.join("mp4-mp3.mp4");
    if should_generate(&mp4_mp3, force) {
        run_ffmpeg(
            tools,
            &mp4_mp3,
            &[
                a("-threads"),
                a("4"),
                a("-i"),
                p(&h264_mp4),
                a("-map"),
                a("0:v"),
                a("-map"),
                a("0:a"),
                a("-c:v"),
                a("copy"),
                a("-c:a"),
                a("libmp3lame"),
                a("-threads"),
                a("4"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    Ok(())
}

fn generate_ts(tools: &Tools, out: &Path, force: bool, stats: &mut Stats) -> Result<(), String> {
    let ts_h264 = out.join("ts-h264-aac.ts");
    if should_generate(&ts_h264, force) {
        run_ffmpeg(
            tools,
            &ts_h264,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=25"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=48000"),
                a("-t"),
                a("3"),
                a("-c:v"),
                a("libx264"),
                a("-preset"),
                a("ultrafast"),
                a("-g"),
                a("25"),
                a("-c:a"),
                a("aac"),
                a("-b:a"),
                a("128k"),
                a("-metadata:s:a:0"),
                a("language=por"),
                a("-f"),
                a("mpegts"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let ts_m2ts = out.join("ts-h264-aac.m2ts");
    if should_generate(&ts_m2ts, force) {
        run_ffmpeg(
            tools,
            &ts_m2ts,
            &[
                a("-i"),
                p(&ts_h264),
                a("-c"),
                a("copy"),
                a("-mpegts_m2ts_mode"),
                a("1"),
                a("-f"),
                a("mpegts"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let ts_hevc = out.join("ts-hevc-ac3.ts");
    if should_generate(&ts_hevc, force) {
        run_ffmpeg(
            tools,
            &ts_hevc,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=25"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=330:sample_rate=48000"),
                a("-t"),
                a("3"),
                a("-c:v"),
                a("libx265"),
                a("-preset"),
                a("ultrafast"),
                a("-x265-params"),
                a("log-level=error"),
                a("-g"),
                a("25"),
                a("-c:a"),
                a("ac3"),
                a("-b:a"),
                a("192k"),
                a("-metadata:s:a:0"),
                a("language=eng"),
                a("-f"),
                a("mpegts"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let ts_mpeg2 = out.join("ts-mpeg2-mp2.ts");
    if should_generate(&ts_mpeg2, force) {
        run_ffmpeg(
            tools,
            &ts_mpeg2,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=25"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=48000"),
                a("-t"),
                a("3"),
                a("-c:v"),
                a("mpeg2video"),
                a("-q:v"),
                a("4"),
                a("-g"),
                a("15"),
                a("-c:a"),
                a("mp2"),
                a("-b:a"),
                a("192k"),
                a("-metadata:s:a:0"),
                a("language=spa"),
                a("-f"),
                a("mpegts"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let ts_eac3 = out.join("ts-eac3.ts");
    if should_generate(&ts_eac3, force) {
        run_ffmpeg(
            tools,
            &ts_eac3,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=25"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=550:sample_rate=48000"),
                a("-t"),
                a("2"),
                a("-c:v"),
                a("libx264"),
                a("-preset"),
                a("ultrafast"),
                a("-g"),
                a("25"),
                a("-c:a"),
                a("eac3"),
                a("-b:a"),
                a("192k"),
                a("-f"),
                a("mpegts"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let ts_dts = out.join("ts-dts.ts");
    if should_generate(&ts_dts, force) {
        run_ffmpeg(
            tools,
            &ts_dts,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=25"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=600:sample_rate=48000"),
                a("-t"),
                a("2"),
                a("-c:v"),
                a("libx264"),
                a("-preset"),
                a("ultrafast"),
                a("-g"),
                a("25"),
                a("-c:a"),
                a("dca"),
                a("-strict"),
                a("-2"),
                a("-b:a"),
                a("768k"),
                a("-f"),
                a("mpegts"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let ts_bytes = fs::read(&ts_h264).map_err(|e| format!("read ts-h264-aac.ts: {e}"))?;
    for n in [100usize, 1000, 5000] {
        let target = out.join(format!("ts-trunc-{n}.ts"));
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        let end = ts_bytes.len().saturating_sub(n);
        fs::write(&target, &ts_bytes[..end])
            .map_err(|e| format!("write {}: {e}", target.display()))?;
        stats.generated += 1;
    }

    Ok(())
}

fn generate_avi(tools: &Tools, out: &Path, force: bool, stats: &mut Stats) -> Result<(), String> {
    let entries: &[(&str, &str, &str, &[&str])] = &[
        (
            "gen-mpeg4-mp3.avi",
            "testsrc2=size=320x180:rate=25",
            "sine=frequency=440:sample_rate=48000",
            &[
                "-c:v",
                "mpeg4",
                "-vtag",
                "XVID",
                "-bf",
                "2",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "128k",
            ],
        ),
        (
            "gen-mpeg4-ac3.avi",
            "testsrc2=size=320x180:rate=25",
            "sine=frequency=440:sample_rate=48000",
            &[
                "-c:v", "mpeg4", "-vtag", "XVID", "-bf", "2", "-c:a", "ac3", "-b:a", "192k",
            ],
        ),
        (
            "gen-mpeg4-pcm.avi",
            "testsrc2=size=320x180:rate=25",
            "sine=frequency=440:sample_rate=48000",
            &[
                "-c:v",
                "mpeg4",
                "-vtag",
                "XVID",
                "-bf",
                "2",
                "-c:a",
                "pcm_s16le",
            ],
        ),
        (
            "gen-h264-mp3vbr.avi",
            "testsrc2=size=320x180:rate=30000/1001",
            "sine=frequency=440:sample_rate=44100",
            &[
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "libmp3lame",
                "-q:a",
                "4",
            ],
        ),
        (
            "gen-mjpeg-pcm.avi",
            "testsrc2=size=320x180:rate=25",
            "sine=frequency=440:sample_rate=48000",
            &["-c:v", "mjpeg", "-q:v", "5", "-c:a", "pcm_s16le"],
        ),
    ];

    for (name, vsrc, asrc, codec_args) in entries {
        let target = out.join(name);
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        let mut args = vec![
            a("-threads"),
            a("2"),
            a("-f"),
            a("lavfi"),
            a("-i"),
            a(vsrc),
            a("-f"),
            a("lavfi"),
            a("-i"),
            a(asrc),
            a("-t"),
            a("2"),
        ];
        args.extend(codec_args.iter().map(|s| a(s)));
        run_ffmpeg(tools, &target, &args)?;
        stats.generated += 1;
    }

    let base_avi_path = out.join("gen-mpeg4-mp3.avi");
    let opendml = out.join("avi-opendml.avi");
    let noindex = out.join("avi-noindex.avi");
    let truncated = out.join("avi-truncated.avi");

    if should_generate(&opendml, force) {
        let src = fs::read(&base_avi_path).map_err(|e| format!("read gen-mpeg4-mp3.avi: {e}"))?;
        let built = binary::build_opendml_avi(&src)?;
        fs::write(&opendml, built).map_err(|e| format!("write avi-opendml.avi: {e}"))?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    if should_generate(&noindex, force) {
        let src = fs::read(&base_avi_path).map_err(|e| format!("read gen-mpeg4-mp3.avi: {e}"))?;
        let stripped = binary::strip_avi_idx1(&src)?;
        fs::write(&noindex, stripped).map_err(|e| format!("write avi-noindex.avi: {e}"))?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    if should_generate(&truncated, force) {
        let src = fs::read(&noindex).map_err(|e| format!("read avi-noindex.avi: {e}"))?;
        let cut = src.len() * 3 / 5;
        fs::write(&truncated, &src[..cut]).map_err(|e| format!("write avi-truncated.avi: {e}"))?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    Ok(())
}

fn generate_mp4_edge(
    tools: &Tools,
    out: &Path,
    force: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let mp4_alac = out.join("mp4-alac.mp4");
    if should_generate(&mp4_alac, force) {
        run_ffmpeg(
            tools,
            &mp4_alac,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=24000/1001"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=44100"),
                a("-t"),
                a("3"),
                a("-c:v"),
                a("libx264"),
                a("-preset"),
                a("veryfast"),
                a("-c:a"),
                a("alac"),
                a("-sample_fmt"),
                a("s16p"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let mov_aac51 = out.join("mov-aac51.mov");
    if should_generate(&mov_aac51, force) {
        run_ffmpeg(
            tools,
            &mov_aac51,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=24000/1001"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=48000"),
                a("-t"),
                a("3"),
                a("-c:v"),
                a("libx264"),
                a("-preset"),
                a("veryfast"),
                a("-c:a"),
                a("aac"),
                a("-ac"),
                a("6"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    for codec in ["s24le", "s24be", "s32le", "f32le"] {
        let target = out.join(format!("mov-pcm-{codec}.mov"));
        if !should_generate(&target, force) {
            stats.skipped += 1;
            continue;
        }
        let pcm_codec = format!("pcm_{codec}");
        run_ffmpeg(
            tools,
            &target,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=48000"),
                a("-t"),
                a("0.25"),
                a("-ac"),
                a("2"),
                a("-c:a"),
                a(&pcm_codec),
                a("-f"),
                a("mov"),
            ],
        )?;
        stats.generated += 1;
    }

    Ok(())
}

fn generate_mkv_edge(
    tools: &Tools,
    out: &Path,
    force: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let pcm24 = out.join("pcm24.mka");
    if should_generate(&pcm24, force) {
        run_ffmpeg(
            tools,
            &pcm24,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=48000"),
                a("-t"),
                a("2"),
                a("-c:a"),
                a("pcm_s24le"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let pcm16be = out.join("pcm16be.mka");
    if should_generate(&pcm16be, force) {
        run_ffmpeg(
            tools,
            &pcm16be,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=44100"),
                a("-t"),
                a("2"),
                a("-c:a"),
                a("pcm_s16be"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let vfw_xvid = out.join("vfw-xvid.mkv");
    let zlib_subs = out.join("zlib-subs.mkv");
    if tools.mkvmerge.is_none() {
        if should_generate(&vfw_xvid, force) || should_generate(&zlib_subs, force) {
            eprintln!("note: skipping vfw-xvid.mkv and zlib-subs.mkv (--no-mkvmerge)");
        }
        return Ok(());
    }

    if should_generate(&vfw_xvid, force) {
        let tmp_avi = out.join("vfw-source.avi");
        run_ffmpeg(
            tools,
            &tmp_avi,
            &[
                a("-threads"),
                a("4"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=320x180:rate=24000/1001"),
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("sine=frequency=440:sample_rate=48000"),
                a("-t"),
                a("3"),
                a("-c:v"),
                a("mpeg4"),
                a("-vtag"),
                a("XVID"),
                a("-q:v"),
                a("5"),
                a("-c:a"),
                a("pcm_s16le"),
            ],
        )?;
        let res = run_mkvmerge(tools, &vfw_xvid, &[p(&tmp_avi)]);
        let _ = fs::remove_file(&tmp_avi);
        res?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    if should_generate(&zlib_subs, force) {
        let h264_mkv = out.join("h264.mkv");
        let ass = out.join("sample.ass");
        let srt = out.join("sample.srt");
        run_mkvmerge(
            tools,
            &zlib_subs,
            &[
                p(&h264_mkv),
                a("--compression"),
                a("0:zlib"),
                p(&ass),
                a("--compression"),
                a("0:zlib"),
                p(&srt),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    Ok(())
}

fn generate_controls(
    tools: &Tools,
    out: &Path,
    force: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let controls = out.join("controls.mkv");
    if !should_generate(&controls, force) {
        stats.skipped += 1;
        return Ok(());
    }
    let h264_mkv = out.join("h264.mkv");
    // `-stream_loop 59` reproduces the exact 56.028 s timeline asserted by playback tests;
    // `-f concat` produces 56.056 s and fails the ±1 ms check.
    run_ffmpeg(
        tools,
        &controls,
        &[
            a("-stream_loop"),
            a("59"),
            a("-i"),
            p(&h264_mkv),
            a("-c"),
            a("copy"),
        ],
    )?;
    stats.generated += 1;
    Ok(())
}

fn fetch_fate_vectors(
    tools: &Tools,
    out: &Path,
    force: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let fate_dir = out.join("conformance/h264/fate");
    for &(rel, expected_sha) in H264_FATE_VECTORS {
        let target = fate_dir.join(rel);
        if !force && non_empty(&target) {
            let bytes = fs::read(&target).map_err(|e| format!("read {}: {e}", target.display()))?;
            if sha256::sha256_hex(&bytes) == expected_sha {
                stats.skipped += 1;
                continue;
            }
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let url = format!("{FATE_BASE_URL}/{rel}");
        let output = Command::new(&tools.curl)
            .args(["-fsSL", "--retry", "3", "-o"])
            .arg(&target)
            .arg(&url)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("run curl for {url}: {e}"))?;
        if !output.status.success() {
            let _ = fs::remove_file(&target);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("failed to download {url}: {}", stderr.trim()));
        }
        let bytes = fs::read(&target).map_err(|e| format!("read {}: {e}", target.display()))?;
        let actual_sha = sha256::sha256_hex(&bytes);
        if actual_sha != expected_sha {
            let _ = fs::remove_file(&target);
            return Err(format!(
                "SHA-256 mismatch for {rel}: expected {expected_sha}, got {actual_sha}"
            ));
        }
        stats.generated += 1;
    }
    Ok(())
}

fn generate_h5_review(
    tools: &Tools,
    out: &Path,
    force: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let dir = out.join("h5-review");
    let h264_1080 = dir.join("h264-1080-g12.mkv");
    if should_generate(&h264_1080, force) {
        run_ffmpeg(
            tools,
            &h264_1080,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=1920x1080:rate=24"),
                a("-frames:v"),
                a("40"),
                a("-c:v"),
                a("libx264"),
                a("-preset"),
                a("veryfast"),
                a("-g"),
                a("12"),
                a("-sc_threshold"),
                a("0"),
                a("-bf"),
                a("2"),
                a("-pix_fmt"),
                a("yuv420p"),
                a("-threads"),
                a("4"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let hevc_g20 = dir.join("hevc-g20.mkv");
    if should_generate(&hevc_g20, force) {
        run_ffmpeg(
            tools,
            &hevc_g20,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=640x360:rate=24"),
                a("-frames:v"),
                a("80"),
                a("-c:v"),
                a("libx265"),
                a("-preset"),
                a("veryfast"),
                a("-x265-params"),
                a(
                    "keyint=20:min-keyint=20:scenecut=0:bframes=3:b-adapt=0:open-gop=1:pools=4:frame-threads=2",
                ),
                a("-pix_fmt"),
                a("yuv420p"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let h264_bframes = dir.join("h264-bframes.avi");
    if should_generate(&h264_bframes, force) {
        run_ffmpeg(
            tools,
            &h264_bframes,
            &[
                a("-f"),
                a("lavfi"),
                a("-i"),
                a("testsrc2=size=640x360:rate=24"),
                a("-frames:v"),
                a("60"),
                a("-c:v"),
                a("libx264"),
                a("-preset"),
                a("veryfast"),
                a("-bf"),
                a("3"),
                a("-g"),
                a("30"),
                a("-b_strategy"),
                a("0"),
                a("-pix_fmt"),
                a("yuv420p"),
                a("-threads"),
                a("4"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let hevc_avi = dir.join("hevc-g20.avi");
    if should_generate(&hevc_avi, force) {
        run_ffmpeg(
            tools,
            &hevc_avi,
            &[
                a("-i"),
                p(&hevc_g20),
                a("-c"),
                a("copy"),
                a("-vtag"),
                a("HEVC"),
            ],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    let ba_novui = dir.join("ba-novui.avi");
    if should_generate(&ba_novui, force) {
        let ba_src = out.join("conformance/h264/fate/BA_MW_D.264");
        run_ffmpeg(
            tools,
            &ba_novui,
            &[a("-r"), a("25"), a("-i"), p(&ba_src), a("-c"), a("copy")],
        )?;
        stats.generated += 1;
    } else {
        stats.skipped += 1;
    }

    Ok(())
}

fn run() -> Result<(), String> {
    let Some(opts) = parse_args()? else {
        return Ok(());
    };
    let tools = discover_tools(opts.no_mkvmerge)?;
    fs::create_dir_all(&opts.out).map_err(|e| format!("create {}: {e}", opts.out.display()))?;

    let mut stats = Stats::default();
    generate_media(&tools, &opts.out, opts.force, &mut stats)?;
    generate_containers(&tools, &opts.out, opts.force, &mut stats)?;
    generate_ts(&tools, &opts.out, opts.force, &mut stats)?;
    generate_avi(&tools, &opts.out, opts.force, &mut stats)?;
    generate_mp4_edge(&tools, &opts.out, opts.force, &mut stats)?;
    generate_mkv_edge(&tools, &opts.out, opts.force, &mut stats)?;
    generate_controls(&tools, &opts.out, opts.force, &mut stats)?;
    fetch_fate_vectors(&tools, &opts.out, opts.force, &mut stats)?;
    generate_h5_review(&tools, &opts.out, opts.force, &mut stats)?;

    println!(
        "rpv-test-data: {} generated/downloaded, {} already present in {}",
        stats.generated,
        stats.skipped,
        opts.out.display()
    );
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::H264_FATE_VECTORS;
    use std::fs;
    use std::path::Path;

    #[test]
    fn fate_hashes_match_conformance_manifest() {
        let manifest =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/conformance.sha256");
        let text = fs::read_to_string(&manifest).unwrap();
        for &(rel, expected) in H264_FATE_VECTORS {
            let suffix = format!("  test-data/conformance/h264/fate/{rel}");
            let line = text
                .lines()
                .find(|l| l.ends_with(&suffix))
                .unwrap_or_else(|| panic!("missing {rel} in conformance.sha256"));
            let hash = line.split_whitespace().next().unwrap();
            assert_eq!(hash, expected, "hash mismatch for {rel}");
        }
    }
}
