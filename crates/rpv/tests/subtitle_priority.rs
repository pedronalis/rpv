//! Keep this test in its own process: the global raster pool must start cold.
#![cfg(target_os = "linux")]
use rpv::rich_subtitle::{Scene, SubtitleWorker};
use std::{
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

fn nice(path: impl AsRef<std::path::Path>) -> i32 {
    let stat = fs::read_to_string(path).unwrap();
    // Fields after comm start at field 3; nice is field 19.
    stat.rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(16)
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn raster_worker_and_lazy_pool_yield_without_lowering_the_caller() {
    let caller = nice("/proc/thread-self/stat");
    let cues = (0..2)
        .map(|i| {
            let packet = rpv_core::Packet {
                stream: 2,
                pts: Some(1000),
                dts: None,
                duration: Some(1000),
                keyframe: true,
                data: format!(
                    "{i},0,Default,,0,0,0,,{{\\p1\\an7\\pos({},10)}}m 0 0 l {} 0 60 40 0 40",
                    10 + i * 80,
                    60 + i
                )
                .into_bytes(),
            };
            rpv::subtitle::ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap()
        })
        .collect();
    let scene = Arc::new(Scene {
        id: 1, generation: 1,
        header: "[Script Info]\nPlayResX: 384\nPlayResY: 288\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, Outline, Shadow, Alignment\nStyle: Default,Arial,20,&H00FFFFFF,0,0,7\n[Events]\n".into(),
        forced: None,
        adjust: rpv::sub_style::SubAdjust::default(),
        use_margins: false,
        reposition: None,
        attachments: Arc::default(), cues, screen: [768,576], video: [384,288], shape: None, video_matrix: None, secondary: None,
    });
    let mut worker = SubtitleWorker::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if worker
            .request(scene.clone(), 1100, 6)
            .is_some_and(|f| f.images.len() >= 2)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "raster worker did not render both events"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut workers = Vec::new();
    for entry in fs::read_dir("/proc/self/task").unwrap() {
        let path = entry.unwrap().path();
        let Ok(name) = fs::read_to_string(path.join("comm")) else {
            continue;
        };
        if matches!(name.trim(), "rpv-subtitles" | "rpv-raster") {
            workers.push((name.trim().to_string(), nice(path.join("stat"))));
        }
    }
    assert!(
        workers.iter().any(|(name, _)| name == "rpv-raster"),
        "scene did not initialize the lazy pool"
    );
    assert!(workers.iter().any(|(name, _)| name == "rpv-subtitles"));
    assert_eq!(
        nice("/proc/thread-self/stat"),
        caller,
        "caller priority changed"
    );
    assert!(
        workers.iter().all(|(_, priority)| *priority == 19),
        "raster work must yield to audio/presentation: {workers:?}"
    );
}
