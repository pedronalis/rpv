//! The reported opening: sweep/instant/outline timing and exact raster pixels.
use rpv_assrender::{FontSelector, Renderer};
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};
const OPENING: &str = include_str!("fixtures/bokurano-opening.ass");

#[test]
fn completed_sweep_fills_blurred_overhanging_letters() {
    let mut script = rpv_ass::parse_script(OPENING);
    script.events.truncate(1);
    script.events[0].text =
        "{\\blur1.5\\kf10}s{\\kf10}a{\\kf10}d{\\kf10}e{\\kf10}o{\\kf10}y{\\kf10}t".into();
    script.events[0].spans = rpv_ass::parse_text(&script.events[0].text);
    let mut renderer = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
    renderer.set_frame_size(2560, 1440, 2560, 1440);
    let frame = renderer.render(23_000);
    assert!(!frame.images.is_empty());
    assert!(
        !frame
            .images
            .iter()
            .any(|i| i.color == 0xb0af_b100 && i.mask.iter().any(|&p| p != 0))
    );
}

#[test]
#[ignore = "Trebuchet MS + libass oracle; see docs/testing-external-corpora.md"]
fn bokurano_opening_libass_and_exact_pixels() {
    let output = PathBuf::from(
        std::env::var_os("RPV_KARAOKE_OUTPUT")
            .expect("set RPV_KARAOKE_OUTPUT to a fresh evidence directory"),
    );
    std::fs::create_dir_all(&output).unwrap();
    let mut expected = include_str!("fixtures/bokurano-opening.pixels.sha256")
        .lines()
        .filter(|s| !s.starts_with('#'));
    let binary = output.join("oracle");
    assert!(
        Command::new("cc")
            .args(["-O2", "-o"])
            .arg(&binary)
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/raster-oracle.c"
            ))
            .arg("-lass")
            .status()
            .unwrap()
            .success()
    );
    for (name, text, times) in [
        (
            "original",
            OPENING.to_string(),
            (21_300..=37_800)
                .step_by(100)
                .chain([32_500])
                .collect::<Vec<_>>(),
        ),
        (
            "instant",
            OPENING.replace("\\kf", "\\k").replace("\\ko", "\\k"),
            (21_300..=29_800).step_by(100).collect(),
        ),
    ] {
        let script = rpv_ass::parse_script(&text);
        let fonts = FontSelector::new(&[], &script.fonts);
        let face = fonts.select("Trebuchet MS", 400, false, 'a').unwrap();
        assert_eq!(
            expected.next(),
            Some(format!("{name} font {}", digest(&fonts.face_data(&face).unwrap())).as_str()),
            "the exact-pixel fixture requires the recorded Trebuchet MS face"
        );
        let mut renderer = Renderer::new(&script, fonts);
        renderer.set_frame_size(2560, 1440, 2560, 1440);
        let folder = output.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let fixture = folder.join("opening.ass");
        std::fs::write(&fixture, &text).unwrap();
        let manifest = folder.join("fonts.txt");
        std::fs::write(&manifest, "").unwrap();
        let plan = folder.join("times.txt");
        std::fs::write(
            &plan,
            times.iter().map(|t| format!("{t}\n")).collect::<String>(),
        )
        .unwrap();
        assert!(
            Command::new(&binary)
                .args([&fixture, &manifest, &plan])
                .args(["2560", "1440"])
                .arg(folder.join("libass.bin"))
                .status()
                .unwrap()
                .success()
        );
        let mut file =
            std::io::BufWriter::new(std::fs::File::create(folder.join("rpv.bin")).unwrap());
        file.write_all(b"RPVR").unwrap();
        file.write_all(&2560u32.to_le_bytes()).unwrap();
        file.write_all(&1440u32.to_le_bytes()).unwrap();
        let mut oracle =
            std::io::BufReader::new(std::fs::File::open(folder.join("libass.bin")).unwrap());
        let mut header = [0u8; 12];
        std::io::Read::read_exact(&mut oracle, &mut header).unwrap();
        assert_eq!(&header[..4], b"RPVR");
        for time in times {
            let frame = renderer.render(time);
            let pixels = composite(&frame);
            let actual = digest(&pixels);
            assert_eq!(
                expected.next(),
                Some(format!("{name} {time} {actual}").as_str()),
                "exact ASS pixels changed at {time} ms"
            );
            let reference = composite(&read_frame(&mut oracle, time));
            let mut ink = 0usize;
            let mut outside = 0usize;
            for (a, b) in pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(reference.as_chunks::<4>().0)
            {
                if a[3] != 0 || b[3] != 0 {
                    ink += 1;
                    outside += usize::from(a.iter().zip(b).any(|(&a, &b)| a.abs_diff(b) > 12));
                }
            }
            assert!(
                ink > 0 && outside * 100 <= ink * 2,
                "{name} {time}: {outside}/{ink} ink pixels differ from libass by >12/255"
            );
            eprintln!("{name} {time} ink={ink} outside12={outside}");

            file.write_all(&time.to_le_bytes()).unwrap();
            file.write_all(&0u64.to_le_bytes()).unwrap();
            file.write_all(&(frame.images.len() as u32).to_le_bytes())
                .unwrap();
            for i in frame.images.iter() {
                file.write_all(&i.x.to_le_bytes()).unwrap();
                file.write_all(&i.y.to_le_bytes()).unwrap();
                for v in [i.w, i.h, i.stride, i.color] {
                    file.write_all(&v.to_le_bytes()).unwrap();
                }
                file.write_all(&i.mask).unwrap();
            }
        }
    }
    assert!(expected.next().is_none(), "unused exact-pixel references");
    std::fs::write(
        output.join("exact-pixels.json"),
        r#"{"frames":253,"different":0,"width":2560,"height":1440}"#,
    )
    .unwrap();
    eprintln!("ASS_OPENING_EXACT frames=253 different=0 width=2560 height=1440");
}

// Exact premultiplied RGBA pixels on the opening's 2560x200 ink strip.
fn composite(frame: &rpv_assrender::Frame) -> Vec<u8> {
    let mut pixels = vec![0u8; 2560 * 200 * 4];
    for image in frame.images.iter() {
        assert!(image.x >= 0 && image.y >= 0);
        assert!(image.x as u32 + image.w <= 2560 && image.y as u32 + image.h <= 200);
        let color = [
            image.color >> 24,
            (image.color >> 16) & 255,
            (image.color >> 8) & 255,
            255,
        ];
        for y in 0..image.h as usize {
            for x in 0..image.w as usize {
                let k = u32::from(image.mask[y * image.stride as usize + x])
                    * (255 - (image.color & 255));
                let at = ((image.y as usize + y) * 2560 + image.x as usize + x) * 4;
                for c in 0..4 {
                    pixels[at + c] =
                        ((k * color[c] + (65025 - k) * u32::from(pixels[at + c]) + 32512) / 65025)
                            as u8;
                }
            }
        }
    }
    pixels
}
fn digest(bytes: &[u8]) -> String {
    let mut command = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    command.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = command.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .into()
}

fn read_frame(reader: &mut impl std::io::Read, time: i64) -> rpv_assrender::Frame {
    fn u32(reader: &mut impl std::io::Read) -> u32 {
        let mut b = [0; 4];
        reader.read_exact(&mut b).unwrap();
        u32::from_le_bytes(b)
    }
    let mut b = [0; 8];
    reader.read_exact(&mut b).unwrap();
    assert_eq!(i64::from_le_bytes(b), time);
    reader.read_exact(&mut b).unwrap();
    let count = u32(reader);
    let mut images = Vec::new();
    for _ in 0..count {
        let x = u32(reader) as i32;
        let y = u32(reader) as i32;
        let w = u32(reader);
        let h = u32(reader);
        let stride = u32(reader);
        let color = u32(reader);
        let mut mask = vec![0; stride as usize * h as usize];
        reader.read_exact(&mut mask).unwrap();
        images.push(rpv_assrender::Image {
            x,
            y,
            w,
            h,
            stride,
            color,
            mask: mask.into(),
        });
    }
    rpv_assrender::Frame {
        images: std::sync::Arc::new(images),
        changed: true,
    }
}
