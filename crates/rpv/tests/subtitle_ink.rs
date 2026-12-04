//! CPU-only, opt-in comparison on the union of visible subtitle ink.
use rpv_assrender::{FontSelector, Image, Renderer};
use rpv_core::{Codec, Demuxer};
use std::{fmt::Write as _, fs, io::Read, path::Path, process::Command};

#[derive(Default, Debug)]
struct Difference {
    ink: u64,
    outside_tolerance: u64,
    absolute: u64,
    coverage: u64,
}
impl Difference {
    fn compare(a: &[u8], b: &[u8]) -> Self {
        assert_eq!(a.len(), b.len());
        let mut result = Self::default();
        for (a, b) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
            if a[3] == 0 && b[3] == 0 {
                continue;
            }
            result.ink += 1;
            let mut worst = 0;
            for channel in 0..4 {
                let delta = a[channel].abs_diff(b[channel]);
                result.absolute += u64::from(delta);
                worst = worst.max(delta);
            }
            result.outside_tolerance += u64::from(worst > 12);
            result.coverage += u64::from((a[3] != 0) != (b[3] != 0));
        }
        result
    }
    fn add(&mut self, other: &Self) {
        self.ink += other.ink;
        self.outside_tolerance += other.outside_tolerance;
        self.absolute += other.absolute;
        self.coverage += other.coverage;
    }
    fn within(&self) -> f64 {
        if self.ink == 0 {
            100.0
        } else {
            100.0 * (self.ink - self.outside_tolerance) as f64 / self.ink as f64
        }
    }
    fn mean(&self) -> f64 {
        self.absolute as f64 / (self.ink * 4).max(1) as f64
    }
}
#[test]
fn empty_background_cannot_hide_missing_black_or_white_ink() {
    let mut a = [0; 64];
    let b = [0; 64];
    a[..4].copy_from_slice(&[0, 0, 0, 255]);
    let d = Difference::compare(&a, &b);
    assert_eq!(d.ink, 1);
    assert_eq!(d.coverage, 1);
    assert_eq!(d.within(), 0.0);
    assert_eq!(d.mean(), 63.75);
    a[..4].copy_from_slice(&[255; 4]);
    assert_eq!(Difference::compare(&a, &b).mean(), 255.0);
    assert_eq!(Difference::compare(&b, &b).ink, 0);
}

fn blend(images: &[Image], [width, height]: [u32; 2]) -> Vec<u8> {
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    for image in images {
        let alpha = 255 - (image.color & 255);
        let color = [
            image.color >> 24,
            (image.color >> 16) & 255,
            (image.color >> 8) & 255,
            255,
        ];
        for y in 0..image.h as i32 {
            let py = image.y + y;
            if !(0..height as i32).contains(&py) {
                continue;
            }
            for x in 0..image.w as i32 {
                let px = image.x + x;
                if !(0..width as i32).contains(&px) {
                    continue;
                }
                let k =
                    u32::from(image.mask[y as usize * image.stride as usize + x as usize]) * alpha;
                let offset = (py as usize * width as usize + px as usize) * 4;
                for channel in 0..4 {
                    let old = u32::from(pixels[offset + channel]);
                    pixels[offset + channel] =
                        ((k * color[channel] + (65025 - k) * old + 32512) / 65025) as u8;
                }
            }
        }
    }
    pixels
}
fn write_preview(path: &Path, pixels: &[u8], [width, height]: [u32; 2]) {
    let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
    for pixel in pixels.as_chunks::<4>().0 {
        for &c in &pixel[..3] {
            ppm.push((u32::from(c) + (255 - u32::from(pixel[3])) * 48 / 255).min(255) as u8);
        }
    }
    fs::write(path, ppm).unwrap();
}
fn u32le(reader: &mut impl Read) -> u32 {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}
fn u64le(reader: &mut impl Read) -> u64 {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes).unwrap();
    u64::from_le_bytes(bytes)
}
fn oracle_frame(reader: &mut impl Read, time: i64) -> Vec<Image> {
    assert_eq!(u64le(reader) as i64, time);
    let _elapsed = u64le(reader);
    let count = u32le(reader);
    assert!(count < 100_000);
    (0..count)
        .map(|_| {
            let (x, y) = (u32le(reader) as i32, u32le(reader) as i32);
            let (w, h, stride, color) =
                (u32le(reader), u32le(reader), u32le(reader), u32le(reader));
            assert!(u64::from(stride) * u64::from(h) <= 128 * 1024 * 1024);
            let mut bytes = vec![0; stride as usize * h as usize];
            reader.read_exact(&mut bytes).unwrap();
            Image {
                x,
                y,
                w,
                h,
                stride,
                color,
                mask: bytes.into(),
            }
        })
        .collect()
}

#[test]
#[ignore = "real episodes and libass development package; see docs/testing-external-corpora.md"]
fn three_real_episodes_union_of_ink() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = std::env::var_os("RPV_INK_OUTPUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target/phase3-8/ink"));
    fs::create_dir_all(&output).unwrap();
    let oracle = output.join("raster-oracle");
    assert!(
        Command::new("cc")
            .args(["-O2", "-o"])
            .arg(&oracle)
            .arg(root.join("crates/rpv/tests/ink_oracle_packets.c"))
            .arg("-lass")
            .status()
            .unwrap()
            .success()
    );
    let materials = [
        (
            "bokurano18",
            "/media/SSD/Animes/Bokurano/Bokurano 18 - Realidade.mkv",
        ),
        (
            "guin14",
            "/media/SSD/Animes/Guin.Saga.S01.1080p.Bluray.FLAC.2.0.10bit.x265-gc7/Guin.Saga.S01E14.1080p.Bluray.FLAC.2.0.10bit.x265-gc7.mkv",
        ),
        (
            "orangetown03",
            "/media/SSD/Animes/One Pace/[One Pace][8-21] Orange Town [1080p]/[One Pace][19-21] Orange Town 03 [1080p][9C115EE6].mkv",
        ),
    ];
    let selected = std::env::var("RPV_INK_EPISODE").ok();
    assert!(
        selected
            .as_ref()
            .is_none_or(|name| materials.iter().any(|(key, _)| key == name))
    );
    let capture = std::env::var("RPV_INK_CAPTURE_MS")
        .ok()
        .map(|s| s.parse::<i64>().expect("capture milliseconds"));
    for (name, media) in materials {
        if selected.as_ref().is_some_and(|key| key != name) {
            continue;
        }
        let dir = output.join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut demux = rpv_mkv::MkvDemuxer::open(Path::new(media)).unwrap();
        let stream = demux
            .streams()
            .iter()
            .find(|s| s.codec == Codec::Ass)
            .unwrap()
            .clone();
        let attachments = demux.attachments().to_vec();
        let video = demux
            .streams()
            .iter()
            .find(|s| s.kind == rpv_core::StreamKind::Video)
            .unwrap();
        let [_, _, width, height] = rpv::display_shape::rect(
            [2560, 1440],
            [video.width, video.height],
            demux.display_shape(video.index),
        );
        let (width, height) = (width as u32, height as u32);
        let size = [width, height];
        let script_text = String::from_utf8(stream.extradata.clone()).unwrap();
        let mut packets = vec![];
        let mut events = vec![];
        let mut times = std::collections::BTreeSet::new();
        let mut intervals = vec![];
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != stream.index {
                continue;
            }
            let Some(cue) = rpv::subtitle::ass_packet(&packet, stream.time_base) else {
                continue;
            };
            let rich = cue.ass.unwrap();
            let event = &rich.event;
            let first = (cue.start * 1000.0).round() as i64;
            let last = (cue.end * 1000.0).round() as i64;
            intervals.push((first, last));
            // Exercise sub-frame effects and off-grid cue boundaries as well as dialogue.
            if event.text.contains("\\k")
                || event.text.contains("\\t(")
                || event.text.contains("\\move")
                || !event.effect.is_empty()
            {
                times.insert(first + (last - first) / 3);
                times.insert(first + (last - first) * 2 / 3);
            }
            for boundary in [first, last] {
                times.insert(boundary.saturating_sub(1));
                times.insert(boundary);
                times.insert(boundary.saturating_add(1));
            }
            times.insert(first + (last - first) / 2);
            packets.push((rich.start_ms, rich.end_ms - rich.start_ms, packet.data));
            events.push(rich);
        }
        let end = intervals.iter().map(|(_, e)| *e).max().unwrap();
        times.extend(
            (0..end)
                .step_by(500)
                .filter(|t| intervals.iter().any(|(a, b)| a <= t && t < b)),
        );
        // Every cue boundary and midpoint, plus FX thirds and the regular 0.5 s grid.
        // This includes empty intervals and dynamic cues shorter than one refresh.
        if let Some(time) = capture {
            times.insert(time);
        }
        let times: Vec<_> = times.into_iter().collect();
        assert!(times.len() >= 100, "insufficient real instants");
        let script = rpv_ass::parse_script(&script_text);
        let mut manifest = String::new();
        for (i, a) in attachments.iter().enumerate() {
            let file = dir.join(format!("attachment-{i}.font"));
            fs::write(&file, &a.data).unwrap();
            writeln!(manifest, "{}\t{}", a.name, file.display()).unwrap();
        }
        for (i, font) in script.fonts.iter().enumerate() {
            let file = dir.join(format!("embedded-{i}.font"));
            fs::write(&file, &font.data).unwrap();
            writeln!(manifest, "{}\t{}", font.name, file.display()).unwrap();
        }
        fs::write(dir.join("episode.ass"), script_text).unwrap();
        let mut chunks = (packets.len() as u32).to_le_bytes().to_vec();
        for (start, duration, data) in packets {
            chunks.extend(start.to_le_bytes());
            chunks.extend(duration.to_le_bytes());
            chunks.extend((data.len() as u32).to_le_bytes());
            chunks.extend(data);
        }
        fs::write(dir.join("episode.ass.chunks"), chunks).unwrap();
        fs::write(dir.join("fonts.txt"), manifest).unwrap();
        fs::write(
            dir.join("times.txt"),
            times.iter().map(|t| format!("{t}\n")).collect::<String>(),
        )
        .unwrap();
        assert!(
            Command::new(&oracle)
                .arg(dir.join("episode.ass"))
                .arg(dir.join("fonts.txt"))
                .arg(dir.join("times.txt"))
                .args([width.to_string(), height.to_string()])
                .arg(dir.join("oracle.bin"))
                .status()
                .unwrap()
                .success()
        );
        let mut reader = std::io::BufReader::new(fs::File::open(dir.join("oracle.bin")).unwrap());
        let mut magic = [0; 4];
        reader.read_exact(&mut magic).unwrap();
        assert_eq!(&magic, b"RPVR");
        assert_eq!((u32le(&mut reader), u32le(&mut reader)), (width, height));
        let mut renderer = Renderer::new(&script, FontSelector::new(&attachments, &script.fonts));
        renderer.set_frame_size(width, height, width, height);
        renderer.sync_events(&events.iter().map(|e| e.as_ref()).collect::<Vec<_>>());
        let mut total = Difference::default();
        let mut csv =
            String::from("time_ms,ink_pixels,within_12_percent,mae_rgba,coverage_difference\n");
        let mut worst = (100.0, 0);
        for time in times.iter().copied() {
            let theirs = blend(&oracle_frame(&mut reader, time), size);
            let ours = blend(&renderer.render(time).images, size);
            let d = Difference::compare(&ours, &theirs);
            if capture == Some(time) {
                write_preview(&dir.join(format!("capture-{time}-rpv.ppm")), &ours, size);
                write_preview(
                    &dir.join(format!("capture-{time}-libass.ppm")),
                    &theirs,
                    size,
                );
            }
            writeln!(
                csv,
                "{time},{},{:.6},{:.6},{}",
                d.ink,
                d.within(),
                d.mean(),
                d.coverage
            )
            .unwrap();
            if d.ink > 0 && d.within() < worst.0 {
                worst = (d.within(), time);
                write_preview(&dir.join("worst-rpv.ppm"), &ours, size);
                write_preview(&dir.join("worst-libass.ppm"), &theirs, size);
            }
            total.add(&d);
        }
        let summary = format!(
            "episode={name}\narea={width}x{height}\nframes={}\nink_pixels={}\nwithin_12_percent={:.6}\nmae_rgba={:.6}\ncoverage_difference={}\n",
            times.len(),
            total.ink,
            total.within(),
            total.mean(),
            total.coverage
        );
        let descriptions = events
            .iter()
            .filter(|e| e.start_ms <= worst.1 && worst.1 < e.end_ms)
            .map(|e| {
                format!(
                    "style={} effect={} text={}\n",
                    e.event.style, e.event.effect, e.event.text
                )
            })
            .collect::<String>();
        fs::write(
            dir.join("worst.txt"),
            format!(
                "time_ms={}\nwithin_12_percent={:.6}\n{descriptions}",
                worst.1, worst.0
            ),
        )
        .unwrap();
        fs::write(dir.join("ink.csv"), csv).unwrap();
        fs::write(dir.join("summary.txt"), &summary).unwrap();
        eprintln!("{summary}");
        assert!(total.ink > 0);
        // Measured differences are reported, not hidden behind a whole-frame percentage gate.
    }
}

#[test]
#[ignore = "libass development package, C compiler and AddressSanitizer"]
fn oracle_handles_an_unpadded_final_mask_row() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = root.join("target/phase3-8/ink-oracle-guard");
    fs::create_dir_all(&output).unwrap();
    let binary = output.join("guard");
    assert!(
        Command::new("clang")
            .args([
                "-g",
                "-O1",
                "-fsanitize=address",
                "-fno-omit-frame-pointer",
                "-o"
            ])
            .arg(&binary)
            .arg(root.join("crates/rpv/tests/ink_oracle_guard.c"))
            .arg("-lass")
            .status()
            .unwrap()
            .success()
    );
    fs::write(output.join("fonts.txt"), "").unwrap();
    fs::write(output.join("times.txt"), "0\n").unwrap();
    let result = Command::new(&binary)
        .arg(root.join("crates/rpv-assrender/tests/fixtures/sample.ass"))
        .arg(output.join("fonts.txt"))
        .arg(output.join("times.txt"))
        .args(["10", "10"])
        .arg(output.join("result.bin"))
        .env("ASAN_OPTIONS", "detect_leaks=0:abort_on_error=1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut reader = std::io::BufReader::new(fs::File::open(output.join("result.bin")).unwrap());
    let mut header = [0; 12];
    reader.read_exact(&mut header).unwrap();
    let images = oracle_frame(&mut reader, 0);
    assert_eq!(images.len(), 1);
    assert_eq!((images[0].w, images[0].h, images[0].stride), (1, 2, 1));
    assert_eq!(images[0].mask.as_ref(), &[255, 127]);
}
