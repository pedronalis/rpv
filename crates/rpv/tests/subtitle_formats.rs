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
    assert_eq!(image.bytes.as_ref(), [255; 16]);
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
        attachments: Arc::new(vec![]),
        cues: vec![cue],
        screen: [3840, 2400],
        video: [3840, 2160],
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
    assert_eq!(bitmap.images[0].bytes.as_ref(), [17, 34, 51, 255].repeat(4));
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
    assert_eq!(bitmap.images[0].bytes.as_ref(), [255; 16]);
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
