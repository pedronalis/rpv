//! Regression: rich subtitles must be prepared off the presentation thread.
use rpv::rich_subtitle::{Scene, SubtitleWorker};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const HEADER: &str = "[Script Info]\nPlayResX: 384\nPlayResY: 288\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, Outline, Shadow, Alignment\nStyle: Default,Arial,20,&H00FFFFFF,0,0,7\n[Events]\n";
fn scene(id: u64) -> Arc<Scene> {
    let packet = rpv_core::Packet {
        stream: 2,
        pts: Some(1000),
        dts: None,
        duration: Some(1000),
        keyframe: true,
        data: b"0,0,Default,,0,0,0,,{\\p1\\an7\\pos(10,10)}m 0 0 l 60 0 60 40 0 40".to_vec(),
    };
    Arc::new(Scene {
        id,
        generation: id,
        header: HEADER.to_string(),
        forced: None,
        adjust: rpv::sub_style::SubAdjust::default(),
        use_margins: false,
        reposition: None,
        attachments: Arc::default(),
        cues: vec![
            rpv::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap(),
        ],
        screen: [768, 576],
        video: [384, 288],
        shape: None,
        video_matrix: None,
        secondary: None,
    })
}
#[test]
fn renders_r8_ahead_and_never_reuses_images_after_seek() {
    let mut worker = SubtitleWorker::new();
    let first = scene(1);
    let deadline = Instant::now() + Duration::from_secs(10);
    let image = loop {
        if let Some(frame) = worker.request(first.clone(), 1100, 6)
            && !frame.images.is_empty()
        {
            break frame;
        }
        assert!(Instant::now() < deadline, "subtitle worker did not render");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(
        image
            .images
            .iter()
            .any(|i| i.width >= 100 && i.height >= 60)
    );
    let ahead = loop {
        if let Some(frame) = worker.request(first.clone(), 1130, 6) {
            break frame;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(
        Arc::ptr_eq(&image.images[0].bytes, &ahead.images[0].bytes),
        "static masks must be reused"
    );
    assert!(
        worker
            .request(first.clone(), 2100, 6)
            .is_none_or(|f| f.images.is_empty()),
        "the same scene must expire its old image at the end boundary"
    );
    let mut empty = (*scene(2)).clone();
    empty.cues.clear();
    assert!(
        worker
            .request(Arc::new(empty), 1100, 6)
            .is_none_or(|f| f.images.is_empty()),
        "a seek must invalidate old queued images immediately"
    );
    assert!(
        worker
            .request(first, 2100, 6)
            .is_none_or(|f| f.images.is_empty()),
        "expired images must not survive an event boundary"
    );
}

#[test]
fn a_stopped_clock_receives_subtitles_at_off_grid_start_and_end_boundaries() {
    let mut worker = SubtitleWorker::new();
    let scene = scene(30);
    for (time, visible) in [(1000, true), (1001, true), (2000, false), (2001, false)] {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(frame) = worker.request(scene.clone(), time, 6) {
                assert_eq!(!frame.images.is_empty(), visible, "boundary {time}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "stopped clock never becomes ready at {time}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn resize_reuses_font_discovery_but_changes_raster_dimensions() {
    const CHILD: &str = "RPV_RESIZE_DISCOVERY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "resize_reuses_font_discovery_but_changes_raster_dimensions",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.matches("font faces discovered by cmap").count(),
            1,
            "resize repeated system-font discovery: {stderr}"
        );
        return;
    }
    let mut worker = SubtitleWorker::new();
    let mut scene = (*scene(40)).clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut previous_width = 0;
    for size in [[384, 288], [768, 576], [1152, 864]] {
        scene.id += 1;
        scene.screen = size;
        if previous_width > 0 {
            let previous = worker.request(Arc::new(scene.clone()), 1100, 6);
            assert!(
                previous.is_some_and(|f| !f.images.is_empty()),
                "resize blanked the current subtitle before raster finished"
            );
        }
        loop {
            if let Some(frame) = worker.request(Arc::new(scene.clone()), 1100, 6)
                && let Some(image) = frame.images.first()
                && image.width > previous_width
            {
                previous_width = image.width;
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn forced_look_changes_reuse_font_discovery() {
    const CHILD: &str = "RPV_LOOK_DISCOVERY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "forced_look_changes_reuse_font_discovery",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.matches("font faces discovered by cmap").count(),
            1,
            "forced look changes repeated system-font discovery: {stderr}"
        );
        return;
    }
    let mut worker = SubtitleWorker::new();
    let mut scene = (*scene(45)).clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    let looks = [
        None,
        Some(rpv::sub_style::Forced {
            style: "Default".into(),
            look: rpv::sub_style::find(&[], rpv::settings::SubSize::Medium, "yellow"),
        }),
        Some(rpv::sub_style::Forced {
            style: "Default".into(),
            look: rpv::sub_style::find(&[], rpv::settings::SubSize::Medium, "black-box"),
        }),
        Some(rpv::sub_style::Forced {
            style: "Default".into(),
            look: rpv::sub_style::find(&[], rpv::settings::SubSize::Medium, "classic"),
        }),
    ];
    for forced in looks {
        scene.id += 1;
        scene.forced = forced;
        loop {
            if let Some(frame) = worker.request(Arc::new(scene.clone()), 1100, 16)
                && !frame.images.is_empty()
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn padded_masks_pack_only_visible_pixels_and_reject_short_input() {
    use rpv::rich_subtitle::{Format, Image};
    let mut image = Image {
        x: -1,
        y: 0,
        width: 2,
        height: 2,
        stride: 4,
        display: [2, 2],
        bytes: Arc::new(vec![1, 2, 99, 99, 3, 4]),
        color: 0xff000080,
        format: Format::R8,
    };
    assert_eq!(image.pixels().unwrap(), vec![1, 2, 3, 4]);
    image.bytes = Arc::new(vec![1, 2, 99, 99, 3]);
    assert!(image.pixels().is_err());
    image.width = u32::MAX;
    assert!(image.pixels().is_err());
}

#[test]
fn a_future_cue_does_not_blank_the_current_subtitle() {
    let mut worker = SubtitleWorker::new();
    let first = scene(10);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if worker
            .request(first.clone(), 1100, 6)
            .is_some_and(|f| !f.images.is_empty())
        {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut next = (*first).clone();
    next.id = 11;
    let mut future = next.cues[0].clone();
    future.start = 5.0;
    future.end = 6.0;
    let mut event = (*future.ass.take().unwrap()).clone();
    event.read_order = 1;
    event.start_ms = 5000;
    event.end_ms = 6000;
    future.ass = Some(Arc::new(event));
    next.cues.push(future);
    assert!(
        worker
            .request(Arc::new(next), 1100, 6)
            .is_some_and(|f| !f.images.is_empty()),
        "normal read-ahead erased the current subtitle before the replacement was ready"
    );
}

#[test]
fn a_future_bitmap_may_close_the_current_interval_without_erasing_its_image() {
    use rpv::{
        rich_subtitle::{Format, Image},
        subtitle::{Bitmap, Cue},
    };
    let image = Image {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
        stride: 4,
        display: [1, 1],
        bytes: Arc::new(vec![255; 4]),
        color: 0,
        format: Format::Rgba,
    };
    let current = Cue {
        start: 1.0,
        end: f64::INFINITY,
        text: String::new(),
        styled_text: None,
        ass: None,
        webvtt: None,
        bitmap: Some(Bitmap {
            canvas: [384, 288],
            images: Arc::new(vec![image]),
        }),
    };
    let mut first = (*scene(20)).clone();
    first.cues = vec![current];
    let first = Arc::new(first);
    let mut worker = SubtitleWorker::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if worker
            .request(first.clone(), 1100, 6)
            .is_some_and(|f| !f.images.is_empty())
        {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut next = (*first).clone();
    next.id = 21;
    next.cues[0].end = 2.0;
    let mut future = next.cues[0].clone();
    future.start = 2.0;
    future.end = 3.0;
    next.cues.push(future);
    assert!(
        worker
            .request(Arc::new(next), 1100, 6)
            .is_some_and(|f| !f.images.is_empty()),
        "closing the old display set at a future PTS must not clear its current image"
    );
}

#[test]
fn full_lookahead_channel_keeps_a_boundary_available_to_a_stopped_clock() {
    let mut worker = SubtitleWorker::new();
    let mut s = (*scene(80)).clone();
    let original = s.cues[0].clone();
    s.cues = (0..=100)
        .map(|n| {
            let mut cue = original.clone();
            cue.start = (1000 + n) as f64 / 1000.0;
            cue.end = (1001 + n) as f64 / 1000.0;
            let e = Arc::make_mut(cue.ass.as_mut().unwrap());
            e.read_order = n;
            e.start_ms = 1000 + i64::from(n);
            e.end_ms = 1001 + i64::from(n);
            cue
        })
        .collect();
    let s = Arc::new(s);
    worker.request(s.clone(), 1000, 6);
    std::thread::sleep(Duration::from_secs(1));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(frame) = worker.request(s.clone(), 1100, 6) {
            assert!(!frame.images.is_empty());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a full lookahead channel lost the stopped-clock boundary"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn shrinking_a_window_reprojects_the_retained_bottom_caption_without_copying_masks() {
    let mut worker = SubtitleWorker::new();
    let mut s = (*scene(90)).clone();
    s.screen = [1152, 864];
    let event = &mut Arc::make_mut(s.cues[0].ass.as_mut().unwrap()).event;
    event.spans = rpv_ass::parse_text("{\\p1\\an1\\pos(10,280)}m 0 0 l 60 0 60 40 0 40");
    let deadline = Instant::now() + Duration::from_secs(3);
    let old = loop {
        if let Some(f) = worker.request(Arc::new(s.clone()), 1100, 6)
            && !f.images.is_empty()
        {
            break f;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(old.images[0].y > 288);
    s.id += 1;
    s.screen = [384, 288];
    let retained = worker
        .request(Arc::new(s), 1100, 6)
        .expect("resize blanked caption");

    for i in retained.images.iter() {
        assert!(
            i.x >= 0
                && i.y >= 0
                && i.x + (i.display[0] as i32) <= 384
                && i.y + (i.display[1] as i32) <= 288,
            "retained caption fell outside resized viewport: x={} y={} display={:?}",
            i.x,
            i.y,
            i.display
        );
    }
}

fn ruby_scene(text: &str, css: &str) -> Arc<Scene> {
    use rpv_core::{Codec, Packet, Rational, StreamInfo, StreamKind};
    let info = StreamInfo {
        index: 0,
        kind: StreamKind::Subtitle,
        codec: Codec::WebVtt,
        time_base: Rational { num: 1, den: 1000 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: format!("WEBVTT\n\nSTYLE\n{css}\n\n").into_bytes(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    };
    let p = Packet {
        stream: 0,
        pts: Some(1000),
        dts: None,
        duration: Some(3000),
        keyframe: true,
        data: text.as_bytes().to_vec(),
    };
    let cue = rpv::subtitle_decode::SubtitleDecoder::new(&info)
        .decode(&info, &p)
        .unwrap();
    Arc::new(Scene {
        id: 80,
        generation: 80,
        header: rpv::subtitle_vtt::HEADER.to_owned(),
        forced: None,
        adjust: rpv::sub_style::SubAdjust::default(),
        use_margins: false,
        reposition: None,
        attachments: Arc::default(),
        cues: vec![cue],
        screen: [1920, 1080],
        video: [1920, 1080],
        shape: None,
        video_matrix: None,
        secondary: None,
    })
}
fn ruby_frame(
    worker: &mut SubtitleWorker,
    scene: Arc<Scene>,
    time: i64,
) -> rpv::rich_subtitle::Frame {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(frame) = worker.request(scene.clone(), time, 6) {
            return frame;
        }
        assert!(Instant::now() < deadline, "ruby frame never became ready");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn vtt_sized_frame(css: &str, viewport: [u32; 2]) -> rpv::rich_subtitle::Frame {
    vtt_sized_text_frame(css, "MMMM", viewport)
}
fn vtt_sized_text_frame(css: &str, text: &str, viewport: [u32; 2]) -> rpv::rich_subtitle::Frame {
    let mut scene = (*ruby_scene(text, css)).clone();
    scene.screen = viewport;
    scene.video = viewport;
    ruby_frame(&mut SubtitleWorker::new(), Arc::new(scene), 1500)
}

fn white_ink_height(frame: &rpv::rich_subtitle::Frame) -> i32 {
    let mut top = i32::MAX;
    let mut bottom = i32::MIN;
    for image in frame.images.iter().filter(|i| i.color == 0xffffff00) {
        for y in 0..image.height as usize {
            if image.bytes
                [y * image.stride as usize..y * image.stride as usize + image.width as usize]
                .iter()
                .any(|v| *v != 0)
            {
                top = top.min(image.y + y as i32);
                bottom = bottom.max(image.y + y as i32);
            }
        }
    }
    if top > bottom { 0 } else { bottom - top + 1 }
}

#[test]
fn webvtt_css_pixel_font_size_survives_viewport_resize() {
    let small = white_ink_height(&vtt_sized_frame("::cue { font-size: 28px; }", [1280, 720]));
    let large = white_ink_height(&vtt_sized_frame("::cue { font-size: 28px; }", [1920, 1080]));
    assert!(small > 10, "missing sized text");
    assert!(
        (small - large).abs() <= 1,
        "px font scaled with viewport: {small} -> {large}"
    );
    let doubled = white_ink_height(&vtt_sized_frame("::cue { font-size: 56px; }", [1920, 1080]));
    assert!(
        (doubled - 2 * large).abs() <= 2,
        "font-size declaration was ignored: {large}/{doubled}"
    );
}

#[test]
fn webvtt_viewport_font_units_follow_the_actual_video_rectangle() {
    let short = white_ink_height(&vtt_sized_frame("::cue { font-size: 5vw; }", [800, 600]));
    let tall = white_ink_height(&vtt_sized_frame("::cue { font-size: 5vw; }", [800, 1200]));
    assert!(
        (short - tall).abs() <= 1,
        "vw used script width instead of viewport: {short}/{tall}"
    );
    let short = white_ink_height(&vtt_sized_frame("::cue { font-size: 5vh; }", [800, 600]));
    let tall = white_ink_height(&vtt_sized_frame("::cue { font-size: 5vh; }", [800, 1200]));
    assert!(
        (tall - 2 * short).abs() <= 2,
        "vh did not follow height: {short}/{tall}"
    );
    let default = white_ink_height(&vtt_sized_frame("", [800, 600]));
    assert!(
        (default - short).abs() <= 1,
        "default font is not 5vh: {default}/{short}"
    );
}

#[test]
fn webvtt_zero_font_size_produces_no_ink() {
    for zero in ["0", "-0", "+0", ".0", "0e0", "0px", "0em", "0%"] {
        let frame = vtt_sized_frame(&format!("::cue {{ font-size: {zero}; }}"), [800, 600]);
        assert!(
            frame.images.is_empty(),
            "zero-size CSS font {zero} fell back to the ASS default"
        );
    }
}

#[test]
fn webvtt_text_after_zero_size_restores_its_outline_and_shadow() {
    let css = "::cue {font-size:28px} ::cue(.zero) {font-size:0}";
    let control = vtt_sized_text_frame(css, "MMMM", [800, 600]);
    let restored = vtt_sized_text_frame(css, "<c.zero>X</c>MMMM", [800, 600]);
    assert_eq!(
        control.images.len(),
        restored.images.len(),
        "zero-size span leaked transparent outline/shadow to following text"
    );
    for (a, b) in control.images.iter().zip(restored.images.iter()) {
        assert_eq!(
            (a.color, a.x, a.y, a.width, a.height),
            (b.color, b.x, b.y, b.width, b.height)
        );
        assert_eq!(a.bytes, b.bytes);
    }
}

#[test]
fn webvtt_css_pixel_size_is_recomputed_on_the_same_worker_resize() {
    let mut scene = (*ruby_scene("MMMM", "::cue {font-size:28px}")).clone();
    scene.screen = [800, 600];
    scene.video = [800, 600];
    let mut worker = SubtitleWorker::new();
    let initial = ruby_frame(&mut worker, Arc::new(scene.clone()), 1500);
    let height = white_ink_height(&initial);
    scene.id += 1;
    scene.screen = [1600, 1200];
    let deadline = Instant::now() + Duration::from_secs(3);
    let scene = Arc::new(scene);
    loop {
        if let Some(frame) = worker.request(scene.clone(), 1500, 6)
            && frame.images.iter().any(|i| i.y > 1000)
        {
            assert!(
                (white_ink_height(&frame) - height).abs() <= 1,
                "resize retained the previous viewport's script font size"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "resize never rendered the new viewport"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn webvtt_relative_and_initial_font_sizes_use_the_computed_parent() {
    let css = "::cue {font-size:32px} ::cue(.big) {font-size:200%} ::cue(.twice) {font-size:2em} ::cue(.reset) {font-size:initial} ::cue(.inherit) {font-size:inherit}";
    let height = |text| white_ink_height(&vtt_sized_text_frame(css, text, [1600, 1200]));
    let base = height("MMMM");
    let doubled = height("<c.big>MMMM</c>");
    let quadrupled = height("<c.big><c.twice><i.inherit>MMMM</i></c></c>");
    let initial = height("<c.big><c.reset>MMMM</c></c>");
    assert!(
        (doubled - 2 * base).abs() <= 2,
        "percentage ignored: {base}/{doubled}"
    );
    assert!(
        (quadrupled - 4 * base).abs() <= 4,
        "em/inherit ignored: {base}/{quadrupled}"
    );
    assert!(
        (initial * 2 - base).abs() <= 2,
        "initial used the parent's size: {base}/{initial}"
    );
}
#[test]
fn webvtt_ruby_annotation_is_smaller_and_above_its_base() {
    let scene = ruby_scene("<ruby>WIDE<rt>read</rt></ruby>", "::cue(rt){color:red}");
    let mut worker = SubtitleWorker::new();
    let frame = ruby_frame(&mut worker, scene, 1500);
    if let Some(path) = std::env::var_os("RPV_RUBY_CAPTURE") {
        write_cpu_capture(&frame, std::path::Path::new(&path));
    }
    let base = frame
        .images
        .iter()
        .find(|i| i.color == 0xffffff00)
        .expect("white ruby base");
    let annotation = frame
        .images
        .iter()
        .find(|i| i.color == 0xff000000)
        .expect("red ruby annotation");
    assert!(
        annotation.height * 4 <= base.height * 3,
        "annotation did not use smaller type"
    );
    assert!(
        annotation.y + annotation.height as i32 <= base.y,
        "annotation is not above its base"
    );
    let base_center = base.x as f64 + base.width as f64 / 2.0;
    let annotation_center = annotation.x as f64 + annotation.width as f64 / 2.0;
    assert!(
        (base_center - annotation_center).abs() <= 4.0,
        "annotation is not centered over base: base=({},{},{},{}) anno=({},{},{},{})",
        base.x,
        base.y,
        base.width,
        base.height,
        annotation.x,
        annotation.y,
        annotation.width,
        annotation.height
    );
}

#[test]
fn ruby_pairs_follow_unicode_base_ranges_and_expire_after_seek() {
    let scene = ruby_scene(
        "<c.blue>é </c><ruby><c.lime>WWW</c><rt.one>one</rt><c.cyan>MMM</c><rt.two>two</rt></ruby>",
        "::cue(rt.one){color:red} ::cue(rt.two){color:yellow}",
    );
    let mut worker = SubtitleWorker::new();
    let frame = ruby_frame(&mut worker, scene.clone(), 1500);
    for (base, annotation) in [(0x00ff0000, 0xff000000), (0x00ffff00, 0xffff0000)] {
        let b = frame
            .images
            .iter()
            .find(|i| i.color == base)
            .expect("base color");
        let a = frame
            .images
            .iter()
            .find(|i| i.color == annotation)
            .expect("annotation color");
        assert!(a.y + a.height as i32 <= b.y);
        assert!(
            (2 * a.x + a.width as i32 - 2 * b.x - b.width as i32).abs() <= 8,
            "annotation associated with the wrong Unicode base range"
        );
    }
    let mut after = (*scene).clone();
    after.id += 1;
    after.generation += 1;
    after.cues.clear();
    let clear = ruby_frame(&mut worker, Arc::new(after), 1500);
    assert!(
        clear.images.is_empty(),
        "ruby survived seek to an empty scene"
    );
}
fn write_cpu_capture(frame: &rpv::rich_subtitle::Frame, path: &std::path::Path) {
    write_cpu_capture_size(frame, path, [1920, 1080]);
}
fn write_cpu_capture_size(
    frame: &rpv::rich_subtitle::Frame,
    path: &std::path::Path,
    viewport: [u32; 2],
) {
    use std::io::Write;
    let (w, h) = (viewport[0] as usize, viewport[1] as usize);
    let mut pixels = vec![24u8; w * h * 3];
    for image in frame.images.iter() {
        let color = image.color.to_be_bytes();
        for y in 0..image.height as usize {
            for x in 0..image.width as usize {
                let (dx, dy) = (image.x + x as i32, image.y + y as i32);
                if dx < 0 || dy < 0 || dx >= w as i32 || dy >= h as i32 {
                    continue;
                }
                let alpha = u32::from(image.bytes[y * image.stride as usize + x])
                    * (255 - u32::from(color[3]));
                let offset = (dy as usize * w + dx as usize) * 3;
                for c in 0..3 {
                    pixels[offset + c] = ((u32::from(pixels[offset + c]) * (65025 - alpha)
                        + u32::from(color[c]) * alpha
                        + 32512)
                        / 65025) as u8;
                }
            }
        }
    }
    let mut f = std::fs::File::create(path).unwrap();
    write!(f, "P6\n{w} {h}\n255\n").unwrap();
    f.write_all(&pixels).unwrap();
}

#[test]
fn webvtt_minmax_font_units_follow_both_viewport_dimensions() {
    for viewport in [[800, 600], [800, 1200]] {
        for (unit, pixels) in [
            ("vmin", viewport[0].min(viewport[1]) as f64 * 0.05),
            ("vmax", viewport[0].max(viewport[1]) as f64 * 0.05),
        ] {
            let frame = vtt_sized_frame(&format!("::cue {{font-size:5{unit}}}"), viewport);
            let control = vtt_sized_frame(&format!("::cue {{font-size:{pixels}px}}"), viewport);
            assert_eq!(
                white_ink_height(&frame),
                white_ink_height(&control),
                "{unit} used the wrong viewport dimension: {viewport:?}"
            );
            if let Some(directory) = std::env::var_os("RPV_MINMAX_CAPTURE") {
                let directory = std::path::Path::new(&directory);
                std::fs::create_dir_all(directory).unwrap();
                write_cpu_capture_size(
                    &frame,
                    &directory.join(format!("{unit}-{}x{}.ppm", viewport[0], viewport[1])),
                    viewport,
                );
                write_cpu_capture_size(
                    &control,
                    &directory.join(format!(
                        "{unit}-{}x{}-control.ppm",
                        viewport[0], viewport[1]
                    )),
                    viewport,
                );
            }
        }
    }
}

#[test]
fn webvtt_minmax_relative_descendants_keep_the_viewport_basis() {
    for viewport in [[800, 600], [800, 1200]] {
        let css =
            "::cue {font-size:4vmin} ::cue(.half) {font-size:150%} ::cue(.twice) {font-size:2em}";
        let actual = vtt_sized_text_frame(css, "<c.half><c.twice>MMMM</c></c>", viewport);
        let pixels = viewport[0].min(viewport[1]) as f64 * 0.12;
        let control = vtt_sized_frame(&format!("::cue {{font-size:{pixels}px}}"), viewport);
        assert_eq!(
            white_ink_height(&actual),
            white_ink_height(&control),
            "relative descendant lost its vmin basis: {viewport:?}"
        );
    }
}

#[test]
fn webvtt_minmax_font_size_recomputes_after_an_aspect_ratio_change() {
    let mut scene = (*ruby_scene("MMMM", "::cue {font-size:5vmax}")).clone();
    scene.screen = [800, 600];
    scene.video = [800, 600];
    let mut worker = SubtitleWorker::new();
    let first = ruby_frame(&mut worker, Arc::new(scene.clone()), 1500);
    let initial_control = vtt_sized_frame("::cue {font-size:40px}", [800, 600]);
    assert_eq!(white_ink_height(&first), white_ink_height(&initial_control));
    scene.id += 1;
    scene.screen = [800, 1200];
    scene.video = [800, 1200];
    let expected = white_ink_height(&vtt_sized_frame("::cue {font-size:60px}", [800, 1200]));
    let deadline = Instant::now() + Duration::from_secs(3);
    let scene = Arc::new(scene);
    loop {
        if let Some(frame) = worker.request(scene.clone(), 1500, 6)
            && frame
                .images
                .first()
                .is_some_and(|image| !Arc::ptr_eq(&image.bytes, &first.images[0].bytes))
        {
            assert_eq!(
                white_ink_height(&frame),
                expected,
                "resize kept a vmin/vmax basis chosen before the aspect ratio changed"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "resize never rendered the new viewport"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn webvtt_minmax_zero_and_invalid_sizes_keep_visibility_and_cascade() {
    for zero in ["0vmin", "0VMAX", "0e10vmin"] {
        let frame = vtt_sized_frame(
            &format!("::cue {{font-size:28px; font-size:{zero}}}"),
            [800, 600],
        );
        assert_eq!(
            white_ink_height(&frame),
            0,
            "zero viewport size remained visible: {zero}"
        );
    }
    let control = white_ink_height(&vtt_sized_frame("::cue {font-size:28px}", [800, 600]));
    for invalid in ["-2vmin", "5vminpx", "5.vmax", "5 vmin", "NaNvmax"] {
        let frame = vtt_sized_frame(
            &format!("::cue {{font-size:28px; font-size:{invalid}}}"),
            [800, 600],
        );
        assert_eq!(
            white_ink_height(&frame),
            control,
            "invalid size erased an earlier declaration: {invalid}"
        );
    }
    let frame = vtt_sized_text_frame(
        "::cue {font-size:28px} ::cue(.a:future) {font-size:5vmin!important}",
        "<c.a>MMMM</c><00:03.000>",
        [800, 600],
    );
    assert_eq!(
        white_ink_height(&frame),
        control,
        "temporal selector changed font size"
    );
}

fn assert_same_cpu_raster(
    actual: &rpv::rich_subtitle::Frame,
    expected: &rpv::rich_subtitle::Frame,
) {
    assert_eq!(actual.images.len(), expected.images.len(), "image count");
    for (actual, expected) in actual.images.iter().zip(expected.images.iter()) {
        assert_eq!(
            (
                actual.x,
                actual.y,
                actual.width,
                actual.height,
                actual.color
            ),
            (
                expected.x,
                expected.y,
                expected.width,
                expected.height,
                expected.color
            )
        );
        assert_eq!(
            actual.pixels().unwrap(),
            expected.pixels().unwrap(),
            "visible mask pixels"
        );
    }
}

#[test]
fn webvtt_absolute_font_size_keywords_match_the_fixed_medium_table() {
    for (keyword, pixels) in [
        ("xx-small", "9.6"),
        ("x-small", "12"),
        ("small", "14.222222222222221"),
        ("medium", "16"),
        ("large", "19.2"),
        ("X-LaRgE", "24"),
        ("xx-large", "32"),
        ("xxx-large", "48"),
    ] {
        let viewport = [800, 600];
        let actual = vtt_sized_frame(
            &format!("::cue {{font-size:28px; font-size:{keyword}}}"),
            viewport,
        );
        let expected = vtt_sized_frame(&format!("::cue {{font-size:{pixels}px}}"), viewport);
        assert!(
            white_ink_height(&actual) > 0,
            "keyword must render: {keyword}"
        );
        assert_same_cpu_raster(&actual, &expected);
        if let Some(directory) = std::env::var_os("RPV_KEYWORD_CAPTURE") {
            let directory = std::path::Path::new(&directory);
            std::fs::create_dir_all(directory).unwrap();
            write_cpu_capture_size(&actual, &directory.join(format!("{keyword}.ppm")), viewport);
            write_cpu_capture_size(
                &expected,
                &directory.join(format!("{keyword}-control.ppm")),
                viewport,
            );
        }
    }
}

#[test]
fn webvtt_relative_size_keywords_scale_the_computed_parent_and_inherit() {
    let css = "::cue {font-size:32px} ::cue(.up) {font-size:larger} ::cue(.down) {font-size:smaller} ::cue(.inherit) {font-size:inherit} ::cue(.reset) {font-size:initial}";
    for (text, pixels) in [
        ("<c.up>MMMM</c>", "38.4"),
        ("<c.down>MMMM</c>", "26.666666666666668"),
        ("<c.up><c.up><c.inherit>MMMM</c></c></c>", "46.08"),
        ("<c.up><c.down>MMMM</c></c>", "32"),
        ("<c.up><c.reset>MMMM</c></c>", "16"),
    ] {
        let actual = vtt_sized_text_frame(css, text, [800, 600]);
        let expected = vtt_sized_frame(&format!("::cue {{font-size:{pixels}px}}"), [800, 600]);
        assert_same_cpu_raster(&actual, &expected);
    }
}

#[test]
fn webvtt_relative_keywords_keep_the_viewport_basis_after_resize() {
    let mut scene = (*ruby_scene(
        "<c.up>MMMM</c>",
        "::cue {font-size:5vh} ::cue(.up) {font-size:larger}",
    ))
    .clone();
    scene.screen = [800, 600];
    scene.video = [800, 600];
    let mut worker = SubtitleWorker::new();
    let first = ruby_frame(&mut worker, Arc::new(scene.clone()), 1500);
    assert_same_cpu_raster(
        &first,
        &vtt_sized_frame("::cue {font-size:36px}", [800, 600]),
    );
    scene.id += 1;
    scene.screen = [800, 1200];
    scene.video = [800, 1200];
    let expected = vtt_sized_frame("::cue {font-size:72px}", [800, 1200]);
    let deadline = Instant::now() + Duration::from_secs(3);
    let scene = Arc::new(scene);
    loop {
        if let Some(frame) = worker.request(scene.clone(), 1500, 6)
            && frame
                .images
                .first()
                .is_some_and(|image| !Arc::ptr_eq(&image.bytes, &first.images[0].bytes))
        {
            assert_same_cpu_raster(&frame, &expected);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "relative keyword resize never became ready"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn webvtt_keyword_size_cascade_preserves_important_reset_and_zero() {
    for (css, text, pixels) in [
        (
            "::cue {font-size:0} ::cue(.up) {font-size:larger}",
            "<c.up>MMMM</c>",
            "0",
        ),
        (
            "::cue {font-size:28px; font-size:x-large!important; font-size:larger}",
            "MMMM",
            "24",
        ),
        (
            "::cue {font-size:50px} ::cue(.a) {font-size:x-large} ::cue(.b) {font-size:150%}",
            "<c.a><c.b>MMMM</c></c>",
            "36",
        ),
        ("::cue {font-size:28px; font-size:large-size}", "MMMM", "28"),
        (
            "::cue {font-size:28px} ::cue(.a:future) {font-size:larger!important}",
            "<c.a>MMMM</c>",
            "28",
        ),
    ] {
        let actual = vtt_sized_text_frame(css, text, [800, 600]);
        let expected = vtt_sized_frame(&format!("::cue {{font-size:{pixels}px}}"), [800, 600]);
        assert_same_cpu_raster(&actual, &expected);
    }
}

#[test]
fn worker_prepares_mask_bytes_before_presentation() {
    let frame = vtt_sized_text_frame("font-size: 30px", "Worker packing", [800, 600]);
    let packed = frame
        .packed
        .as_ref()
        .expect("worker must pack before publishing");
    assert!(!frame.images.is_empty());
    assert_eq!(packed.offsets.len(), frame.images.len());
    assert_eq!(packed.dropped, 0);
    for (image, &offset) in frame.images.iter().zip(&packed.offsets) {
        let pixels = image.pixels().unwrap();
        assert_eq!(
            &packed.bytes[offset as usize..offset as usize + pixels.len()],
            pixels
        );
    }
}

#[test]
fn webvtt_visibility_removes_all_paint_but_keeps_the_hidden_text_advance() {
    let hidden = vtt_sized_text_frame("::cue { visibility: hidden; }", "NO INK", [800, 600]);
    assert!(
        hidden.images.is_empty(),
        "outline and shadow must also be hidden"
    );
    let text = "AAA<c.show>B</c>CCC";
    let control = vtt_sized_text_frame("::cue(.show) { color: red; }", text, [800, 600]);
    let actual = vtt_sized_text_frame(
        "::cue { visibility: hidden; } ::cue(.show) { color: red; visibility: visible; }",
        text,
        [800, 600],
    );
    let red = |frame: &rpv::rich_subtitle::Frame| {
        frame
            .images
            .iter()
            .filter(|i| i.color == 0xff000000)
            .map(|i| (i.x, i.y, i.width, i.height, i.bytes.to_vec()))
            .collect::<Vec<_>>()
    };
    let expected = red(&control);
    assert!(!expected.is_empty());
    assert_eq!(red(&actual), expected);
    assert!(!actual.images.iter().any(|i| i.color == 0xffffff00));
    if let Some(directory) = std::env::var_os("RPV_VISIBILITY_CAPTURE") {
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        for (name, frame) in [("hidden", hidden), ("control", control), ("actual", actual)] {
            write_cpu_capture_size(&frame, &directory.join(format!("{name}.ppm")), [800, 600]);
        }
    }
}

#[test]
fn webvtt_visibility_keeps_kerning_across_a_hidden_span() {
    for text in [
        "A<c.hide>V</c><c.show>X</c>",
        "f<c.hide>i</c><c.show>X</c>",
        "ل<c.hide>ا</c><c.show>X</c>",
        "ب<c.hide>ب</c>ب<c.show>X</c>",
    ] {
        let control = vtt_sized_text_frame(
            "::cue { font-family: Arial; font-size: 80px; } ::cue(.show) { color: red; }",
            text,
            [800, 600],
        );
        let hidden = vtt_sized_text_frame(
            "::cue { font-family: Arial; font-size: 80px; } ::cue(.show) { color: red; } ::cue(.hide) { visibility: hidden; }",
            text,
            [800, 600],
        );
        let red = |frame: &rpv::rich_subtitle::Frame| {
            frame
                .images
                .iter()
                .filter(|i| i.color == 0xff000000)
                .map(|i| (i.x, i.y, i.width, i.height, i.bytes.to_vec()))
                .collect::<Vec<_>>()
        };
        assert!(!red(&control).is_empty());
        let actual = red(&hidden);
        let expected = red(&control);
        assert_eq!(
            actual
                .iter()
                .map(|i| (i.0, i.1, i.2, i.3))
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|i| (i.0, i.1, i.2, i.3))
                .collect::<Vec<_>>(),
            "geometry: {text}"
        );
        assert!(actual == expected, "raster changed: {text}");
    }
}

#[test]
fn webvtt_split_required_ligatures_follow_their_first_character() {
    // CSS Text §1.4 permits assigning a typographic unit split by inline
    // boundaries to either side. Keep the existing shaped cluster and assign
    // its paint to the first Unicode index, without changing any advances.
    let text = "ل<c.hide>ا</c>";
    let control = vtt_sized_text_frame("::cue { font-size:80px; }", text, [800, 600]);
    let visible = vtt_sized_text_frame(
        "::cue { font-size:80px; } ::cue(.hide) { visibility:hidden; }",
        text,
        [800, 600],
    );
    assert!(!control.images.is_empty());
    assert_same_cpu_raster(&visible, &control);
    let hidden = vtt_sized_text_frame(
        "::cue { font-size:80px; } ::cue(.hide) { visibility:hidden; }",
        "<c.hide>ل</c>ا",
        [800, 600],
    );
    assert!(hidden.images.is_empty());
    let entire_cluster = vtt_sized_text_frame(
        "::cue { font-size:80px; } ::cue(.hide) { visibility:hidden; }",
        "<c.hide>لا</c>",
        [800, 600],
    );
    assert!(entire_cluster.images.is_empty());
}
