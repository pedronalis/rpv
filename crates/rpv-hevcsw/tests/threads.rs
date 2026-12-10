#![cfg(target_os = "linux")]
use rpv_core::{Codec, Packet, Rational, StreamInfo, StreamKind, VideoDecoder};
fn info() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::Hevc,
        time_base: Rational { num: 1, den: 25 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    }
}

fn packet(data: Vec<u8>) -> Packet {
    Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn worker_creation_failure_is_recoverable_and_preserves_queued_frames() {
    let packet = packet(include_bytes!("data/tiny.hevc").to_vec());
    let mut control = rpv_hevcsw::Decoder::with_threads(&info(), 1).unwrap();
    control.send(&packet).unwrap();
    let mut expected = Vec::new();
    while let Some(frame) = control.receive().unwrap() {
        expected.push((
            frame.pts,
            frame.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
        ));
    }
    assert_eq!(expected.len(), 2);
    control.drain().unwrap();
    let mut tail = Vec::new();
    while let Some(frame) = control.receive().unwrap() {
        tail.push((
            frame.pts,
            frame.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
        ));
    }
    assert_eq!(tail.len(), 2);
    let mut decoder = rpv_hevcsw::Decoder::with_threads(&info(), 4).unwrap();
    decoder.send(&packet).unwrap();
    // Restrict only this test thread. Other tests and the harness retain their
    // normal policy. Both pthread clone variants must fail with EAGAIN.
    let filter = [
        libc::sock_filter {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: 0,
        },
        libc::sock_filter {
            code: 0x15,
            jt: 2,
            jf: 0,
            k: libc::SYS_clone as u32,
        },
        libc::sock_filter {
            code: 0x15,
            jt: 1,
            jf: 0,
            k: libc::SYS_clone3 as u32,
        },
        libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x7fff0000,
        },
        libc::sock_filter {
            code: 0x06,
            jt: 0,
            jf: 0,
            k: 0x00050000 | libc::EAGAIN as u32,
        },
    ];
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_ptr() as *mut _,
    };
    // SAFETY: the filter is valid classic BPF, and its backing array stays
    // live until prctl has copied it. No pointer is retained by userspace.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        assert_eq!(libc::prctl(libc::PR_SET_SECCOMP, 2, &program), 0);
    }

    // Persistent pool already created by the first send: steady-state decode spawns zero threads,
    // while attempting to grow the pool under seccomp returns recoverable Error::Io without losing
    // any already-queued frames.
    let grow = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decoder.set_threads(6)));
    assert!(
        matches!(grow, Ok(Err(rpv_core::Error::Io(_)))),
        "growing worker pool under EAGAIN must return Io without unwinding: {grow:?}"
    );
    let mut fresh = rpv_hevcsw::Decoder::with_threads(&info(), 4).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fresh.send(&packet)));
    assert!(
        matches!(result, Ok(Err(rpv_core::Error::Io(_)))),
        "worker creation must return Io without unwinding: {result:?}"
    );
    let mut actual = Vec::new();
    while let Some(frame) = decoder.receive().unwrap() {
        actual.push((
            frame.pts,
            frame.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
        ));
    }
    assert_eq!(actual, expected);
    decoder.drain().unwrap();
    let mut actual_tail = Vec::new();
    while let Some(frame) = decoder.receive().unwrap() {
        actual_tail.push((
            frame.pts,
            frame.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
        ));
    }
    assert_eq!(actual_tail, tail);
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
}
