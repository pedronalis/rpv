//! A private seccomp filter denies setpriority only in this test and its child worker.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
use rpv::rich_subtitle::{Scene, SubtitleWorker};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[test]
fn denied_priority_keeps_subtitles_rendering_with_warning() {
    #[repr(C)]
    struct Filter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }
    #[repr(C)]
    struct Program {
        len: u16,
        filter: *const Filter,
    }
    unsafe extern "C" {
        fn prctl(option: i32, ...) -> i32;
    }
    let filters = [
        Filter {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: 0,
        }, // seccomp_data.nr
        Filter {
            code: 0x15,
            jt: 0,
            jf: 1,
            k: 141,
        }, // x86_64 setpriority
        Filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x0005_0001,
        }, // ERRNO EPERM
        Filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x7fff_0000,
        }, // ALLOW
    ];
    let program = Program {
        len: filters.len() as u16,
        filter: filters.as_ptr(),
    };
    // SAFETY: the kernel copies the valid BPF program during prctl. No TSYNC:
    // other test processes and threads are unaffected; no privilege is required.
    unsafe {
        assert_eq!(prctl(38, 1usize, 0usize, 0usize, 0usize), 0);
        assert_eq!(prctl(22, 2usize, &program, 0usize, 0usize), 0);
    }
    let packet = rpv_core::Packet {
        stream: 2,
        pts: Some(1000),
        dts: None,
        duration: Some(1000),
        keyframe: true,
        data: b"0,0,Default,,0,0,0,,{\\p1\\an7\\pos(10,10)}m 0 0 l 60 0 60 40 0 40".to_vec(),
    };
    let scene = Arc::new(Scene {
        id: 1, generation: 1,
        header: "[Script Info]\nPlayResX: 384\nPlayResY: 288\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, Outline, Shadow, Alignment\nStyle: Default,Arial,20,&H00FFFFFF,0,0,7\n[Events]\n".into(),
        forced: None,
        adjust: rpv::sub_style::SubAdjust::default(),
        use_margins: false,
        attachments: Arc::default(), cues: vec![rpv::subtitle::ass_packet(&packet, rpv_core::Rational {num:1, den:1000}).unwrap()],
        screen: [768,576], video: [384,288], shape: None, video_matrix: None, reposition: None, secondary: None,
    });
    let mut worker = SubtitleWorker::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(frame) = worker.request(scene.clone(), 1100, 6) {
            assert!(
                !frame.images.is_empty(),
                "denied setpriority must keep subtitles rendering instead of disabling them"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "raster worker stalled when setpriority was denied"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut later = (*scene).clone();
    later.id = 2;
    later.generation = 2;
    let deadline2 = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(frame) = worker.request(Arc::new(later.clone()), 1100, 6) {
            assert!(!frame.images.is_empty());
            break;
        }
        assert!(Instant::now() < deadline2);
        std::thread::sleep(Duration::from_millis(2));
    }
}
