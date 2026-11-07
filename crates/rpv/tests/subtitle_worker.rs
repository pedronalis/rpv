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
        attachments: Arc::new(vec![]),
        cues: vec![
            rpv::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap(),
        ],
        screen: [768, 576],
        video: [384, 288],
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
        worker.request(first.clone(), 2100, 6).is_none(),
        "the same scene must expire its old image at the end boundary"
    );
    let mut empty = (*scene(2)).clone();
    empty.cues.clear();
    assert!(
        worker.request(Arc::new(empty), 1100, 6).is_none(),
        "a seek must invalidate old queued images immediately"
    );
    assert!(
        worker.request(first, 2100, 6).is_none(),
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
fn padded_masks_pack_only_visible_pixels_and_reject_short_input() {
    use rpv::rich_subtitle::{Format, Image};
    let mut image = Image {
        x: -1,
        y: 0,
        width: 2,
        height: 2,
        stride: 4,
        display: [2, 2],
        bytes: Arc::from([1, 2, 99, 99, 3, 4]),
        color: 0xff000080,
        format: Format::R8,
    };
    assert_eq!(image.pixels().unwrap(), vec![1, 2, 3, 4]);
    image.bytes = Arc::from([1, 2, 99, 99, 3]);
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
        bytes: Arc::from([255; 4]),
        color: 0,
        format: Format::Rgba,
    };
    let current = Cue {
        start: 1.0,
        end: f64::INFINITY,
        text: String::new(),
        ass: None,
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
