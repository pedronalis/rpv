use rpv::{rich_subtitle::Format, subtitle_decode::SubtitleDecoder};
use rpv_core::*;
fn stream(codec: Codec) -> StreamInfo {
    StreamInfo {
        index: 2,
        kind: StreamKind::Subtitle,
        codec,
        time_base: Rational { num: 1, den: 1000 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: vec![],
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    }
}
fn packet(data: &[u8]) -> Packet {
    Packet {
        stream: 2,
        pts: Some(1000),
        dts: None,
        duration: None,
        keyframe: true,
        data: data.to_vec(),
    }
}
#[test]
fn pgs_uses_its_canvas_and_an_empty_display_set_clears() {
    let info = stream(Codec::Pgs);
    let mut decoder = SubtitleDecoder::new(&info);
    let cue = decoder
        .decode(&info, &packet(include_bytes!("fixtures/white.pgs")))
        .expect("PGS display set must reach the player");
    assert_eq!(cue.start, 1.0);
    assert!(cue.end.is_infinite());
    let bitmap = cue.bitmap.unwrap();
    assert_eq!(bitmap.canvas, [1920, 1080]);
    assert_eq!(bitmap.images.len(), 1);
    let image = &bitmap.images[0];
    assert_eq!(
        (image.x, image.y, image.width, image.height),
        (100, 200, 2, 2)
    );
    assert_eq!(image.format, Format::Rgba);
    assert_eq!(image.bytes.as_slice(), [255; 16]);
    let clear = decoder
        .decode(
            &info,
            &packet(&[0x16, 0, 11, 7, 128, 4, 56, 16, 0, 2, 0, 0, 0, 0, 0x80, 0, 0]),
        )
        .expect("clear");
    assert!(clear.bitmap.unwrap().images.is_empty());
}
#[test]
fn bitmap_worker_scales_source_canvas_into_letterboxed_video() {
    use rpv::rich_subtitle::{Scene, SubtitleWorker};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    let info = stream(Codec::Pgs);
    let cue = SubtitleDecoder::new(&info)
        .decode(&info, &packet(include_bytes!("fixtures/white.pgs")))
        .unwrap();
    let scene = Arc::new(Scene {
        id: 1,
        generation: 1,
        header: String::new(),
        forced: None,
        adjust: rpv::sub_style::SubAdjust::default(),
        use_margins: false,
        reposition: None,
        attachments: Arc::default(),
        cues: vec![cue],
        screen: [3840, 2400],
        video: [3840, 2160],
        shape: None,
        video_matrix: None,
        secondary: None,
    });
    let mut worker = SubtitleWorker::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    let frame = loop {
        if let Some(f) = worker.request(scene.clone(), 1100, 6)
            && !f.images.is_empty()
        {
            break f;
        }
        assert!(
            Instant::now() < deadline,
            "bitmap subtitles were not composed"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let image = &frame.images[0];
    assert_eq!((image.x, image.y, image.display), (200, 520, [4, 4]));
}

mod vob {
    fn area_bytes(x1: u16, x2: u16, y1: u16, y2: u16) -> [u8; 6] {
        [
            (x1 >> 4) as u8,
            (((x1 & 0x0f) << 4) | (x2 >> 8)) as u8,
            (x2 & 0xff) as u8,
            (y1 >> 4) as u8,
            (((y1 & 0x0f) << 4) | (y2 >> 8)) as u8,
            (y2 & 0xff) as u8,
        ]
    }

    /// A 2x2 two-bit SPU at (10, 20), every pixel palette index 1.
    pub fn two_bit_spu(menu: bool) -> Vec<u8> {
        let mut data = vec![0, 0, 0, 4];
        data.extend_from_slice(&100u16.to_be_bytes()); // command date
        data.extend_from_slice(&0u16.to_be_bytes()); // next command list
        if menu {
            data.push(0x00);
        }
        data.push(0x01); // start display time from the command date
        data.push(0x02); // end display time from the command date
        data.push(0x03); // colormap: cm[0]=0, cm[1]=1, cm[2]=2, cm[3]=3
        data.extend_from_slice(&[0x32, 0x10]);
        data.push(0x04); // alpha: all four entries 0xf
        data.extend_from_slice(&[0xff, 0xff]);
        data.push(0x05); // area
        data.extend_from_slice(&area_bytes(10, 11, 20, 21));
        data.push(0x06); // bitmap offsets
        let offsets = data.len();
        data.extend_from_slice(&[0, 0, 0, 0]);
        data.push(0xff);
        let first = data.len();
        data.push(0x90); // run of two pixels of color 1
        let second = data.len();
        data.push(0x90);
        data[offsets..offsets + 2].copy_from_slice(&(first as u16).to_be_bytes());
        data[offsets + 2..offsets + 4].copy_from_slice(&(second as u16).to_be_bytes());
        let size = data.len() as u16;
        data[0..2].copy_from_slice(&size.to_be_bytes());
        data
    }
}
mod dvb {
    fn segment(kind: u8, page: u16, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0x0f, kind];
        out.extend_from_slice(&page.to_be_bytes());
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn page(version: u8, state: u8, regions: &[(u8, u16, u16)]) -> Vec<u8> {
        let mut body = vec![1, (version << 4) | (state << 2)];
        for &(id, x, y) in regions {
            body.extend_from_slice(&[id, 0]);
            body.extend_from_slice(&x.to_be_bytes());
            body.extend_from_slice(&y.to_be_bytes());
        }
        segment(0x10, 1, &body)
    }

    /// A 2x2 four-bit region filled by a single object at its top-left corner.
    fn complete_parts(version: u8, x: u16, y: u16) -> Vec<Vec<u8>> {
        let mut region = vec![0, 0];
        region.extend_from_slice(&2u16.to_be_bytes());
        region.extend_from_slice(&2u16.to_be_bytes());
        region.extend_from_slice(&[0x08, 0, 0, 0]);
        region.extend_from_slice(&0x1234u16.to_be_bytes());
        region.push(0xc0);
        region.push(0);
        region.extend_from_slice(&0u16.to_be_bytes());
        let clut = segment(
            0x12,
            1,
            &[
                0, 0x41, 0, 128, 128, 0, // transparent
                1, 0x41, 235, 128, 128, 0, // white
            ],
        );
        let object = segment(
            0x13,
            1,
            &[0x12, 0x34, 0x00, 0x00, 0x03, 0x00, 0x00, 0x11, 0x11, 0x00],
        );
        vec![
            page(version, 1, &[(0, x, y)]),
            segment(0x11, 1, &region),
            clut,
            object,
        ]
    }

    pub fn complete_packet(version: u8, x: u16, y: u16) -> Vec<u8> {
        let mut parts = complete_parts(version, x, y);
        parts.push(segment(0x80, 1, &[0]));
        parts.concat()
    }
}

#[test]
fn vobsub_keeps_palette_canvas_and_relative_display_time() {
    let mut info = stream(Codec::VobSub);
    info.extradata = b"palette: 000000, 112233, 445566, 778899\nsize: 720x480\n".to_vec();
    let mut p = packet(&vob::two_bit_spu(false));
    p.duration = Some(3000);
    let cue = SubtitleDecoder::new(&info)
        .decode(&info, &p)
        .expect("VobSub must reach the player");
    assert!((cue.start - 2.137).abs() < 0.001);
    assert_eq!(cue.end, 4.0);
    let bitmap = cue.bitmap.unwrap();
    assert_eq!(bitmap.canvas, [720, 480]);
    assert_eq!((bitmap.images[0].x, bitmap.images[0].y), (10, 20));
    assert_eq!(
        bitmap.images[0].bytes.as_slice(),
        [17, 34, 51, 255].repeat(4)
    );
}
#[test]
fn dvb_definition_sets_canvas_instead_of_assuming_video_resolution() {
    let info = stream(Codec::DvbSub);
    let mut data = vec![0x0f, 0x14, 0, 1, 0, 5, 0, 7, 127, 4, 55]; // 1920x1080 minus one
    data.extend(dvb::complete_packet(1, 5, 6));
    let cue = SubtitleDecoder::new(&info)
        .decode(&info, &packet(&data))
        .expect("DVB must reach the player");
    let bitmap = cue.bitmap.unwrap();
    assert_eq!(bitmap.canvas, [1920, 1080]);
    assert_eq!((bitmap.images[0].x, bitmap.images[0].y), (5, 6));
    assert_eq!(bitmap.images[0].bytes.as_slice(), [255; 16]);
}
#[test]
fn webvtt_is_parsed_instead_of_drawing_markup() {
    let mut info = stream(Codec::WebVtt);
    info.extradata = b"WEBVTT\n\n".to_vec();
    let mut p = packet(b"<i>Hello</i> &amp; <b>world</b>");
    p.duration = Some(2000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    assert_eq!(cue.text, "Hello & world");
    assert!(
        cue.ass
            .as_ref()
            .is_some_and(|e| e.event.text.contains("\\i1") && e.event.text.contains("\\b1")),
        "VTT emphasis must reach rasterization"
    );
}
#[test]
fn matroska_and_webm_deliver_their_distinct_vtt_packet_layouts() {
    for name in ["vtt-matroska.mkv", "vtt-webm.mkv"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let mut reader = rpv::subtitle_decode::SubtitleReader::open(&path, 0).unwrap();
        let mut cues = vec![];
        reader.read_until(1.0, &mut cues).unwrap();
        let cue = cues.remove(0);
        assert_eq!(cue.text, "Hello");
        assert!(
            cue.ass.unwrap().event.text.contains("\\pos(384.00,108.00)"),
            "VTT positioning was lost between demux and renderer"
        );
    }
}
#[test]
fn webvtt_literals_cannot_become_ass_controls() {
    let info = stream(Codec::WebVtt);
    let mut p = packet(br"Literal \N \n \h {\b1} text");
    p.duration = Some(2000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    let event = cue.ass.unwrap();
    let literal = event
        .event
        .spans
        .iter()
        .filter_map(|span| {
            if let rpv_ass::Span::Text(text) = span {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect::<String>();
    assert_eq!(literal, r"Literal \N \n \h {\b1} text");
    assert!(
        !event
            .event
            .spans
            .iter()
            .any(|s| matches!(s, rpv_ass::Span::Break(_))),
        "VTT text must not inject line breaks into ASS"
    );
}
#[test]
fn nested_webvtt_emphasis_restores_its_parent_state() {
    let info = stream(Codec::WebVtt);
    let mut p = packet(b"<i>a <i>b</i> c</i>");
    p.duration = Some(2000);
    let event = SubtitleDecoder::new(&info)
        .decode(&info, &p)
        .unwrap()
        .ass
        .unwrap();
    let mut italic = false;
    let mut pieces = vec![];
    for span in &event.event.spans {
        match span {
            rpv_ass::Span::Tags(tags) => {
                for tag in tags {
                    if let rpv_ass::Tag::Italic(Some(value)) = tag {
                        italic = *value;
                    }
                }
            }
            rpv_ass::Span::Text(text) => pieces.push((text.as_str(), italic)),
            _ => (),
        }
    }
    assert_eq!(pieces, vec![("a ", true), ("b", true), (" c", true)]);
}
#[test]
fn webvtt_size_and_box_anchors_reach_layout() {
    let info = stream(Codec::WebVtt);
    let mut p = packet(b"A long subtitle which needs wrapping");
    p.duration = Some(2000);
    let mut d = SubtitleDecoder::new(&info);
    let small = d
        .decode_with_side(&info, &p, Some(b"size:10% position:50%\n"), false)
        .unwrap()
        .ass
        .unwrap();
    assert_eq!((small.event.margin_l, small.event.margin_r), (864, 864));
    let anchored = d
        .decode_with_side(
            &info,
            &p,
            Some(b"size:10% position:20%,line-right line:10%,center align:start\n"),
            false,
        )
        .unwrap()
        .ass
        .unwrap();
    assert_eq!(
        (anchored.event.margin_l, anchored.event.margin_r),
        (192, 1536)
    );
    assert!(anchored.event.text.contains("\\an4\\pos(192.00,108.00)"));
}
#[test]
fn webvtt_regions_and_vertical_direction_reach_layout() {
    let mut info = stream(Codec::WebVtt);
    info.extradata=b"WEBVTT\n\nREGION\nid:box\nwidth:50%\nlines:3\nregionanchor:0%,100%\nviewportanchor:10%,90%\n".to_vec();
    let mut p = packet(b"Region text");
    p.duration = Some(2000);
    let mut d = SubtitleDecoder::new(&info);
    let region = d
        .decode_with_side(&info, &p, Some(b"region:box\n"), false)
        .unwrap()
        .ass
        .unwrap();
    assert_eq!((region.event.margin_l, region.event.margin_r), (192, 768));
    assert!(
        region
            .event
            .text
            .contains("\\clip(192.00,792.00,1152.00,972.00)")
    );
    let vertical = d
        .decode_with_side(&info, &p, Some(b"vertical:rl size:50%\n"), false)
        .unwrap()
        .ass
        .unwrap();
    assert!(
        vertical.event.text.contains("\\frz270"),
        "vertical Latin text must reach the rotation pipeline"
    );
    assert_eq!(vertical.event.margin_l + vertical.event.margin_r, 1380);
}

#[test]
fn webvtt_start_auto_position_and_vertical_percentage_follow_the_viewport() {
    let info = stream(Codec::WebVtt);
    let mut p = packet(b"Latin");
    p.duration = Some(2000);
    let mut decoder = SubtitleDecoder::new(&info);
    let start = decoder
        .decode_with_side(&info, &p, Some(b"align:start size:20%\n"), false)
        .unwrap()
        .ass
        .unwrap();
    assert_eq!((start.event.margin_l, start.event.margin_r), (960, 576));
    let vertical = decoder
        .decode_with_side(&info, &p, Some(b"vertical:rl line:10%,center\n"), false)
        .unwrap()
        .ass
        .unwrap();
    assert!(
        vertical.event.text.contains("\\pos(192.00,540.00)"),
        "{}",
        vertical.event.text
    );
}

fn vtt_fill_colors(cue: &rpv::subtitle::Cue, time: i64) -> Vec<u32> {
    let script = rpv_ass::parse_script(rpv::subtitle_vtt::HEADER);
    let mut renderer =
        rpv_assrender::Renderer::new(&script, rpv_assrender::FontSelector::new(&[], &[]));
    renderer.set_frame_size(1920, 1080, 1920, 1080);
    renderer.push_event(cue.ass.as_ref().unwrap());
    let frame = renderer.render(time);
    let mut images: Vec<_> = frame.images.iter().filter(|i| i.color >> 8 != 0).collect();
    images.sort_by_key(|i| i.x);
    images.into_iter().map(|i| i.color >> 8).collect()
}

fn vtt_visibility_colors(style: &str, text: &str, time: i64) -> Vec<u32> {
    let mut info = stream(Codec::WebVtt);
    info.extradata = format!("WEBVTT\n\nSTYLE\n{style}\n\n").into_bytes();
    let mut p = packet(text.as_bytes());
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    let scene = std::sync::Arc::new(rpv::rich_subtitle::Scene {
        id: 1,
        generation: 1,
        header: rpv::subtitle_vtt::HEADER.to_owned(),
        forced: None,
        adjust: rpv::sub_style::SubAdjust::default(),
        use_margins: false,
        attachments: std::sync::Arc::default(),
        cues: vec![cue],
        screen: [1920, 1080],
        video: [1920, 1080],
        shape: None,
        video_matrix: None,
        reposition: None,
        secondary: None,
    });
    let mut worker = rpv::rich_subtitle::SubtitleWorker::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(frame) = worker.request(scene.clone(), time, 6) {
            let mut images: Vec<_> = frame.images.iter().filter(|i| i.color >> 8 != 0).collect();
            images.sort_by_key(|i| i.x);
            return images.into_iter().map(|i| i.color >> 8).collect();
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn webvtt_visibility_inherits_but_a_descendant_can_become_visible() {
    assert_eq!(
        vtt_visibility_colors(
            "::cue { visibility: hidden; } ::cue(.show) { visibility: visible; color: red; }",
            "A<c.show>B<c.hide>C</c>D</c>E",
            1500,
        ),
        vec![0xff0000],
    );
    for hidden in ["hidden", "collapse", "HIDDEN"] {
        assert!(
            vtt_visibility_colors(
                &format!("::cue {{ visibility: {hidden}; }}"),
                "NO INK",
                1500,
            )
            .is_empty()
        );
    }
}

#[test]
fn webvtt_visibility_cascade_resets_and_invalid_values_preserve_the_winner() {
    assert_eq!(
        vtt_visibility_colors(
            "::cue { visibility: hidden; } ::cue(.reset) { visibility: initial; color: lime; } ::cue(.keep) { visibility: unset; } ::cue(.reset) { visibility: invalid; } ::cue(.forced) { visibility: hidden !important; } ::cue(c.forced) { visibility: visible; }",
            "A<c.reset>B<c.keep>C</c></c><c.forced>D</c>E",
            1500,
        ),
        vec![0x00ff00],
    );
}

#[test]
fn webvtt_temporal_visibility_keeps_color_changes_and_switches_at_boundaries() {
    let css = "::cue(c:future) { visibility: hidden; } ::cue(c:past) { visibility: collapse; } ::cue(.red) { color: red; } ::cue(.green) { color: lime; }";
    let text = "<c.red>BEFORE</c><00:02.000><c.green>AFTER</c>";
    assert_eq!(vtt_visibility_colors(css, text, 1999), vec![0xff0000]);
    assert_eq!(
        vtt_visibility_colors(css, text, 2000),
        vec![0xff0000, 0x00ff00]
    );
    assert_eq!(vtt_visibility_colors(css, text, 2001), vec![0x00ff00]);
}
#[test]
fn webvtt_class_colors_reach_the_raster_and_restore_the_parent() {
    let mut info = stream(Codec::WebVtt);
    info.extradata = b"WEBVTT\n\nSTYLE\n::cue { color: white; }\n::cue(.red) { color: red; }\n::cue(c.red) { color: blue; }\n\n".to_vec();
    let mut p = packet(b"<c.red>A<i>B</i></c>C");
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    let colors = vtt_fill_colors(&cue, 1500);
    assert!(colors.len() >= 3, "{colors:x?}");
    assert!(
        colors[..colors.len() - 1].iter().all(|c| *c == 0x0000ff),
        "{colors:x?}"
    );
    assert_eq!(colors.last(), Some(&0xffffff));
}
#[test]
fn webvtt_default_classes_work_without_an_author_style() {
    let info = stream(Codec::WebVtt);
    let mut p = packet(b"<c.red>A</c><c.cyan>B</c>");
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    assert_eq!(vtt_fill_colors(&cue, 1500), vec![0xff0000, 0x00ffff]);
}
#[test]
fn webvtt_timestamp_pseudo_classes_switch_at_the_real_internal_boundaries() {
    let mut info = stream(Codec::WebVtt);
    info.extradata = b"WEBVTT\n\nSTYLE\n::cue(:past) { color: blue; }\n::cue(:future) { color: red; font-size: 1px; }\n\n".to_vec();
    let mut p = packet(b"<c>A</c><00:00:02.000><c><i>B</i></c><00:00:03.000><c>C</c>");
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    assert_eq!(
        vtt_fill_colors(&cue, 1500),
        vec![0xffffff, 0xff0000, 0xff0000]
    );
    assert_eq!(
        vtt_fill_colors(&cue, 2000),
        vec![0xffffff, 0xffffff, 0xff0000]
    );
    assert_eq!(
        vtt_fill_colors(&cue, 2001),
        vec![0x0000ff, 0xffffff, 0xff0000]
    );
    assert_eq!(
        vtt_fill_colors(&cue, 3001),
        vec![0x0000ff, 0x0000ff, 0xffffff]
    );
}

#[test]
fn webvtt_color_cascade_honors_important_and_ignores_invalid_selectors() {
    for (style, expected) in [
        ("::cue { color: red !IMPORTANT; color: blue; }", 0xff0000),
        (
            "::cue() { color: blue; } ::cue(c:hover) { color: blue; }",
            0xff0000,
        ),
        ("::cue(c.red) { color:#123; }", 0x112233),
        ("::cue(c.red) { color:red; color:#+ab; }", 0xff0000),
        ("::cue(c.red) { color:red; color:#+123ab; }", 0xff0000),
    ] {
        let mut info = stream(Codec::WebVtt);
        info.extradata = format!("WEBVTT\n\nSTYLE\n{style}\n\n").into_bytes();
        // A direct text node inherits the root rule; default red belongs to c.red itself.
        let mut p = packet(if style.contains("IMPORTANT") {
            b"A"
        } else {
            b"<c.red>A</c>"
        });
        p.duration = Some(2000);
        let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
        assert_eq!(vtt_fill_colors(&cue, 1500), vec![expected], "{style}");
    }
}

#[test]
fn webvtt_text_is_inherited_and_cannot_match_element_selectors() {
    let mut info = stream(Codec::WebVtt);
    info.extradata =
        b"WEBVTT\n\nSTYLE\n::cue(c.red){color:blue} ::cue(*){color:yellow}\n\n".to_vec();
    let mut p = packet(b"<c.red>A</c>");
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    assert_eq!(vtt_fill_colors(&cue, 1500), vec![0x0000ff]);
    info.extradata =
        b"WEBVTT\n\nSTYLE\n::cue(:past){color:blue} ::cue(:future){color:red}\n\n".to_vec();
    p.data = b"No match<00:00:02.000>no elements".to_vec();
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    for time in [1500, 2000, 2001, 3000] {
        assert!(vtt_fill_colors(&cue, time).iter().all(|c| *c == 0xffffff));
    }
}

fn projection_child_status(test: &str, variable: &str, mode: &str) -> std::process::ExitStatus {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test])
        .env(variable, mode)
        .stdout(std::process::Stdio::null());
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    {
        use std::os::unix::process::CommandExt;
        #[repr(C)]
        struct Limit {
            soft: u64,
            hard: u64,
        }
        unsafe extern "C" {
            fn setrlimit(resource: i32, limit: *const Limit) -> i32;
        }
        // SAFETY: this child-only pre_exec hook calls the async-signal-safe
        // setrlimit syscall on scalar stack data, without locks/allocation.
        unsafe {
            command.pre_exec(|| {
                if setrlimit(4, &Limit { soft: 0, hard: 0 }) != 0
                    || setrlimit(0, &Limit { soft: 2, hard: 3 }) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().unwrap();
    // Linux enforces 2 seconds of actual CPU work via RLIMIT_CPU, independent
    // of scheduler waits. Non-Linux runners lack setrlimit and use wall-clock
    // time, so give Windows debug + Defender spawn overhead 10 s (quadratic
    // matching regressions still take well over a minute).
    let seconds = if cfg!(all(target_os = "linux", target_pointer_width = "64")) {
        30
    } else {
        10
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            return child.wait().unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn projection_work_budget_does_not_charge_time_without_cpu() {
    const CHILD: &str = "RPV_TEST_PROJECTION_CPU_SLEEP";
    if std::env::var_os(CHILD).is_some() {
        std::thread::sleep(std::time::Duration::from_secs(3));
        return;
    }
    assert!(
        projection_child_status(
            "projection_work_budget_does_not_charge_time_without_cpu",
            CHILD,
            "1"
        )
        .success(),
        "scheduler/wait time was charged as projection work"
    );
}

#[test]
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn projection_work_budget_still_terminates_excess_cpu_work() {
    use std::os::unix::process::ExitStatusExt;
    const CHILD: &str = "RPV_TEST_PROJECTION_CPU_SPIN";
    if std::env::var_os(CHILD).is_some() {
        loop {
            std::hint::spin_loop();
        }
    }
    let status = projection_child_status(
        "projection_work_budget_still_terminates_excess_cpu_work",
        CHILD,
        "1",
    );
    assert_eq!(
        status.signal(),
        Some(24),
        "CPU budget did not deliver SIGXCPU: {status}"
    );
}

#[test]
fn webvtt_deep_static_styles_have_bounded_projection_work() {
    const CHILD: &str = "RPV_TEST_DEEP_VTT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let mut info = stream(Codec::WebVtt);
        info.extradata = format!(
            "WEBVTT\n\nSTYLE\n{}\n\n",
            "::cue(i){color:red}\n".repeat(4096)
        )
        .into_bytes();
        let mut text = String::new();
        for i in 0..128 {
            text.push_str(&format!("<00:00:01.{:03}><c>", i + 1));
        }
        text.push_str(&"<i>x</i>".repeat(1000));
        text.push_str(&"</c>".repeat(128));
        let mut p = packet(text.as_bytes());
        p.duration = Some(4000);
        let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
        assert_eq!(cue.text.len(), 1000);
        return;
    }
    assert!(
        projection_child_status(
            "webvtt_deep_static_styles_have_bounded_projection_work",
            CHILD,
            "1"
        )
        .success(),
        "static CSS projection exceeded its CPU/watchdog budget for a 12 KiB cue"
    );
}

#[test]
fn webvtt_classes_on_emphasis_and_ruby_nodes_reach_color_selectors() {
    for (markup, selector) in [
        ("<i.red>A</i>", "i.red"),
        ("<b.red>A</b>", "b.red"),
        ("<u.red>A</u>", "u.red"),
        ("<ruby.red>A</ruby>", "ruby.red"),
        ("<ruby><rt.red>A</rt></ruby>", "rt.red"),
    ] {
        let mut info = stream(Codec::WebVtt);
        info.extradata =
            format!("WEBVTT\n\nSTYLE\n::cue({selector}){{color:blue}}\n\n").into_bytes();
        let mut p = packet(markup.as_bytes());
        p.duration = Some(2000);
        let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
        assert_eq!(vtt_fill_colors(&cue, 1500), vec![0x0000ff], "{markup}");
    }
}

#[test]
fn webvtt_empty_styled_interval_has_no_text_or_raster_work() {
    let mut cue = rpv_webvtt::parse_bytes(b"WEBVTT\n\n00:01.000 --> 00:02.000\n<c.red>A</c>\n")
        .unwrap()
        .cues
        .remove(0);
    cue.end_ms = cue.start_ms;
    let projected = rpv::subtitle_vtt::project(&cue, &[]);
    assert!(
        !projected
            .spans
            .iter()
            .any(|span| matches!(span, rpv_ass::Span::Text(_)))
    );
}

#[test]
fn webvtt_root_pseudo_class_beats_a_later_unqualified_cue_rule() {
    let mut info = stream(Codec::WebVtt);
    info.extradata = b"WEBVTT\n\nSTYLE\n::cue(:root){color:blue} ::cue{color:red}\n\n".to_vec();
    let mut p = packet(b"A");
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    assert_eq!(vtt_fill_colors(&cue, 1500), vec![0x0000ff]);
}

#[test]
fn webvtt_many_classes_cannot_multiply_selector_matching_work() {
    const CHILD: &str = "RPV_TEST_MANY_VTT_CLASSES_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let mut info = stream(Codec::WebVtt);
        info.extradata = format!(
            "WEBVTT\n\nSTYLE\n::cue(c{}){{color:red}}\n\n",
            ".z".repeat(2048)
        )
        .into_bytes();
        let text = format!("<c{}.z>x</c>", ".a".repeat(2048)).repeat(1000);
        let mut p = packet(text.as_bytes());
        p.duration = Some(4000);
        let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
        assert_eq!(cue.text.len(), 1000);
        return;
    }
    assert!(
        projection_child_status(
            "webvtt_many_classes_cannot_multiply_selector_matching_work",
            CHILD,
            "1"
        )
        .success(),
        "class matching exceeded its CPU/watchdog budget for a 4 MiB cue"
    );
}

#[test]
fn webvtt_css_rgb_hex_alpha_and_named_colors_reach_the_raster() {
    for (css, expected) in [
        ("steelblue", 0x4682b400),
        ("rebeccapurple", 0x66339900),
        ("#f008", 0xff000077),
        ("#12345680", 0x1234567f),
        ("rgb(100%,0%,0%)", 0xff000000),
        ("rgba(255,0,0,0.5)", 0xff00007f),
        ("rgb(0 128 255 / 50%)", 0x0080ff7f),
        ("rgb(300 -20 128)", 0xff008000),
    ] {
        let mut info = stream(Codec::WebVtt);
        info.extradata = format!("WEBVTT\n\nSTYLE\n::cue{{color:{css}}}\n\n").into_bytes();
        let mut p = packet(b"A");
        p.duration = Some(4000);
        let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
        let script = rpv_ass::parse_script(rpv::subtitle_vtt::HEADER);
        let mut renderer =
            rpv_assrender::Renderer::new(&script, rpv_assrender::FontSelector::new(&[], &[]));
        renderer.set_frame_size(1920, 1080, 1920, 1080);
        renderer.push_event(cue.ass.as_ref().unwrap());
        let frame = renderer.render(1500);
        assert!(
            frame.images.iter().any(|i| i.color == expected),
            "{css}: {:?}",
            frame.images.iter().map(|i| i.color).collect::<Vec<_>>()
        );
    }
}

fn css_fill_color(value: &str) -> u32 {
    let mut info = stream(Codec::WebVtt);
    info.extradata = format!("WEBVTT\n\nSTYLE\n::cue{{color:lime;color:{value}}}\n\n").into_bytes();
    let mut p = packet(b"A");
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    let script = rpv_ass::parse_script(rpv::subtitle_vtt::HEADER);
    let mut renderer =
        rpv_assrender::Renderer::new(&script, rpv_assrender::FontSelector::new(&[], &[]));
    renderer.set_frame_size(1920, 1080, 1920, 1080);
    renderer.push_event(cue.ass.as_ref().unwrap());
    renderer
        .render(1500)
        .images
        .iter()
        .rev()
        .find(|i| i.color >> 8 != 0)
        .unwrap()
        .color
}

#[test]
fn webvtt_css_numbers_reject_trailing_dots() {
    for value in [
        "rgb(255. 0 0)",
        "rgba(255,0,0,1.)",
        "rgb(1.e2 0 0)",
        "rgb(NaN 0 0)",
        "rgba(255,0,0,inf)",
    ] {
        assert_eq!(css_fill_color(value), 0x00ff0000, "{value}");
    }
}

#[test]
fn webvtt_css_channels_clamp_overflowing_decimal_numbers() {
    for value in [
        "rgb(1e309 0 0)",
        "rgba(255,0,0,1e309)",
        "rgb(1e309 -1e309 0)",
    ] {
        assert_eq!(css_fill_color(value), 0xff000000, "{value}");
    }
}

#[test]
fn webvtt_css_percentages_round_at_the_final_byte() {
    assert_eq!(css_fill_color("rgb(50% 0% 0%)"), 0x80000000);
    assert_eq!(css_fill_color("rgb(90% 0% 0%)"), 0xe6000000);
}

#[test]
fn webvtt_currentcolor_wins_the_cascade_but_inherits_the_parent() {
    for (style, markup, expected) in [
        ("::cue { color: red; color: CURRENTcolor; }", "A", 0xffffff),
        (
            "::cue { color: cyan; } ::cue(.red) { color: red; color: currentColor; }",
            "<c.red>A</c>",
            0x00ffff,
        ),
        (
            "::cue { color: yellow; } ::cue(.red) { color: currentColor !important; color: red; }",
            "<c.red>A</c>",
            0xffff00,
        ),
    ] {
        let mut info = stream(Codec::WebVtt);
        info.extradata = format!("WEBVTT\n\nSTYLE\n{style}\n\n").into_bytes();
        let mut p = packet(markup.as_bytes());
        p.duration = Some(4000);
        let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
        assert_eq!(vtt_fill_colors(&cue, 1500), vec![expected], "{style}");
    }
}

#[test]
fn webvtt_currentcolor_tracks_animated_parent_colors() {
    let mut info = stream(Codec::WebVtt);
    info.extradata = b"WEBVTT\n\nSTYLE\n::cue(:past) { color: blue; }\n::cue(:future) { color: red; }\n::cue(b) { color: lime; color: currentColor; }\n\n".to_vec();
    let mut p = packet(b"<c><b>A</b><00:00:02.000><b>B</b></c>");
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    assert_eq!(vtt_fill_colors(&cue, 1500), vec![0xffffff, 0xff0000]);
    assert_eq!(vtt_fill_colors(&cue, 2001), vec![0x0000ff, 0xffffff]);
}

fn vtt_font_runs(style: &str, text: &str) -> Vec<(u16, bool)> {
    let mut info = stream(Codec::WebVtt);
    info.extradata = format!("WEBVTT\n\nSTYLE\n{style}\n\n").into_bytes();
    let mut p = packet(text.as_bytes());
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    let script = rpv_ass::parse_script(rpv::subtitle_vtt::HEADER);
    let mut renderer =
        rpv_assrender::Renderer::new(&script, rpv_assrender::FontSelector::new(&[], &[]));
    renderer.set_frame_size(1920, 1080, 1920, 1080);
    renderer.push_event(cue.ass.as_ref().unwrap());
    let frame = renderer.layout(1500);
    frame
        .events
        .iter()
        .flat_map(|e| &e.glyphs)
        .map(|g| (g.bold_weight, g.italic))
        .collect()
}

#[test]
fn webvtt_author_fonts_override_ua_emphasis_and_restore_the_parent() {
    assert_eq!(
        vtt_font_runs(
            "::cue { font-style: italic; font-weight: bold; } ::cue(.plain) { font-style: normal; font-weight: normal; }",
            "A<c.plain>B<i>C</i><b>D</b></c>E",
        ),
        vec![
            (700, true),
            (400, false),
            (400, true),
            (700, false),
            (700, true)
        ]
    );
    assert_eq!(
        vtt_font_runs(
            "::cue(b) { font-weight: normal; } ::cue(i) { font-style: normal; }",
            "<b>A<i>B</i></b>C"
        ),
        vec![(400, false), (400, false), (400, false)]
    );
}

#[test]
fn webvtt_font_cascade_is_per_property_with_specificity_and_important() {
    assert_eq!(
        vtt_font_runs(
            "::cue(.a) { color: red; font-weight: bold !important; font-weight: normal; font-style: normal; } ::cue(c.a) { color: blue; font-weight: normal; font-style: italic; } ::cue(.a) { color: lime; }",
            "<c.a>A</c>B",
        ),
        vec![(700, true), (400, false)]
    );
    assert_eq!(
        vtt_font_runs(
            "::cue(:root) { font-style: italic; } ::cue { font-style: normal; }",
            "A"
        ),
        vec![(400, true)]
    );
}

#[test]
fn webvtt_relative_font_weights_resolve_against_the_parent() {
    assert_eq!(
        vtt_font_runs(
            "::cue { font-weight: 500; } ::cue(.heavy) { font-weight: bolder; } ::cue(.light) { font-weight: lighter; }",
            "A<c.heavy>B<c.heavy>C</c><c.light>D</c></c><c.light>E</c>F",
        ),
        vec![
            (500, false),
            (700, false),
            (900, false),
            (400, false),
            (100, false),
            (500, false)
        ]
    );
}

#[test]
fn webvtt_font_inherit_and_initial_override_the_node_defaults() {
    assert_eq!(
        vtt_font_runs(
            "::cue { font-style: italic; font-weight: bold; } ::cue(.inherit) { font-style: inherit; font-weight: inherit; } ::cue(.reset) { font-style: initial; font-weight: initial; } ::cue(.unset) { font-style: unset; font-weight: unset; }",
            "<b.reset>A<i.inherit>B</i></b><i.reset>C<b.unset>D</b></i>E",
        ),
        vec![
            (400, false),
            (400, false),
            (400, false),
            (400, false),
            (700, true)
        ]
    );
}

#[test]
fn webvtt_temporal_selectors_cannot_change_fonts_or_erase_static_rules() {
    assert_eq!(
        vtt_font_runs(
            "::cue(.a) { font-weight: bold; font-style: italic; } ::cue(.a:past), ::cue(.a:future) { font-weight: normal !important; font-style: normal !important; color: red; }",
            "<00:01.100><c.a>A</c><00:03.000>",
        ),
        vec![(700, true)]
    );
}

#[test]
fn webvtt_font_weight_relative_boundaries_and_invalid_declarations() {
    for (weight, bolder, lighter) in [
        (100, 400, 100),
        (349, 400, 100),
        (350, 700, 100),
        (549, 700, 100),
        (550, 900, 400),
        (749, 900, 400),
        (750, 900, 700),
        (899, 900, 700),
        (900, 900, 700),
        (1000, 1000, 700),
    ] {
        assert_eq!(
            vtt_font_runs(
                &format!(
                    "::cue {{ font-weight: {weight}; }} ::cue(.b) {{ font-weight: bolder; }} ::cue(.l) {{ font-weight: lighter; }}"
                ),
                "<c.b>A</c><c.l>B</c>C",
            ),
            vec![(bolder, false), (lighter, false), (weight, false)],
            "inherited {weight}"
        );
    }
    for invalid in ["1001", "-700", "NaN", "inf", "700.", "700px"] {
        assert_eq!(
            vtt_font_runs(
                &format!(
                    "::cue {{ font-weight: BOLD; font-weight: {invalid}; font-style: ITALIC; font-style: upside-down; }}"
                ),
                "A"
            ),
            vec![(700, true)],
            "{invalid}"
        );
    }
}

#[test]
fn webvtt_css_font_size_scales_the_em_instead_of_ass_real_dimensions() {
    let mut info = stream(Codec::WebVtt);
    info.extradata = b"WEBVTT\n\nSTYLE\n::cue {font-size:28px}\n\n".to_vec();
    let mut p = packet("M\u{10fffd}".as_bytes());
    p.duration = Some(4000);
    let cue = SubtitleDecoder::new(&info).decode(&info, &p).unwrap();
    let header = rpv::subtitle_vtt::HEADER.replace("Default,Arial,", "Default,RPV CSS Metrics,");
    let script = rpv_ass::parse_script(&header);
    let font = Attachment {
        name: "css-metrics.ttf".into(),
        mime: "application/x-truetype-font".into(),
        data: std::sync::Arc::from(include_bytes!("fixtures/fonts/css-metrics.ttf").as_slice()),
    };
    let fallback = Attachment {
        name: "css-fallback.ttf".into(),
        mime: "application/x-truetype-font".into(),
        data: std::sync::Arc::from(include_bytes!("fixtures/fonts/css-fallback.ttf").as_slice()),
    };
    let mut renderer = rpv_assrender::Renderer::new(
        &script,
        rpv_assrender::FontSelector::new(&[font, fallback], &[]),
    );
    renderer.set_frame_size(1920, 1080, 1920, 1080);
    renderer.push_event(cue.ass.as_ref().unwrap());
    let layout = renderer.layout(1500);
    let glyph = &layout.events[0].glyphs[0];
    assert_eq!(glyph.font.family, "RPV CSS Metrics");
    // The synthetic M advances 1000 units in a 1000-unit em, while its win
    // ascender/descender span is 1250. CSS therefore advances 28px, not 22.4px.
    assert!(
        (glyph.advance - 28.0).abs() < 0.05,
        "CSS28px M advanced {}px",
        glyph.advance
    );
    assert_eq!(layout.events[0].glyphs.len(), 2);
    let fallback = &layout.events[0].glyphs[1];
    assert_eq!(fallback.font.family, "RPV CSS Fallback");
    assert!(
        (fallback.advance - 28.0).abs() < 0.1,
        "CSS fallback reused primary face's metrics: {}",
        fallback.advance
    );
    let mut ass = cue.ass.as_ref().unwrap().as_ref().clone();
    ass.read_order += 1;
    ass.event.spans = vec![
        rpv_ass::Span::Tags(vec![rpv_ass::Tag::FontSize(rpv_ass::FontSizeChange::Set(
            28.0,
        ))]),
        rpv_ass::Span::Text("M".into()),
    ];
    renderer.clear_events();
    renderer.push_event(&ass);
    let layout = renderer.layout(1500);
    assert!(
        (layout.events[0].glyphs[0].advance - 22.4).abs() < 0.05,
        "ASS REAL_DIM sizing changed"
    );
    ass.event.spans = vec![
        rpv_ass::Span::Tags(vec![rpv_ass::Tag::FontSize(rpv_ass::FontSizeChange::Em(
            28.0,
        ))]),
        rpv_ass::Span::Text("M".into()),
        rpv_ass::Span::Tags(vec![rpv_ass::Tag::FontSize(rpv_ass::FontSizeChange::Set(
            28.0,
        ))]),
        rpv_ass::Span::Text("M".into()),
        rpv_ass::Span::Tags(vec![rpv_ass::Tag::FontSize(rpv_ass::FontSizeChange::Em(
            28.0,
        ))]),
        rpv_ass::Span::Text("M".into()),
        rpv_ass::Span::Tags(vec![rpv_ass::Tag::Reset(None)]),
        rpv_ass::Span::Text("M".into()),
        rpv_ass::Span::Tags(vec![rpv_ass::Tag::FontSize(rpv_ass::FontSizeChange::Em(
            28.0,
        ))]),
        rpv_ass::Span::Text("M".into()),
        rpv_ass::Span::Tags(vec![rpv_ass::Tag::FontSize(rpv_ass::FontSizeChange::Style)]),
        rpv_ass::Span::Text("M".into()),
    ];
    renderer.clear_events();
    renderer.push_event(&ass);
    let layout = renderer.layout(1500);
    let glyphs = &layout.events[0].glyphs;
    assert_eq!(glyphs.len(), 6);
    for (glyph, advance) in glyphs.iter().zip([28.0, 22.4, 28.0, 38.4, 28.0, 38.4]) {
        assert!(
            (glyph.advance - advance).abs() < 0.05,
            "CSS mode leaked across an ASS reset: {}/{}",
            glyph.advance,
            advance
        );
    }
}
