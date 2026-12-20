//! Tile parallelism must not change a single decoded sample.
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, PixelFormat, StreamKind, VideoDecoder};
use rpv_vp9sw::Decoder;
use std::path::Path;

fn decode(path: &Path, threads: usize, limit: usize) -> Vec<Vec<u8>> {
    let mut demux = BridgeDemuxer::open(path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut dec = Decoder::new();
    dec.set_threads(threads);
    let mut frames = Vec::new();
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        dec.send(&pkt).unwrap();
        while let Some(f) = dec.receive().unwrap() {
            let (sx, sy, bytes) = match f.format {
                PixelFormat::Yuv420p => (2, 2, 1),
                PixelFormat::Yuv420p10 | PixelFormat::Yuv420p12 => (2, 2, 2),
                other => panic!("unexpected format {other:?}"),
            };
            let (w, h) = (f.width as usize, f.height as usize);
            let mut out = Vec::new();
            for (i, p) in f.planes.iter().enumerate() {
                let (pw, ph) = if i == 0 {
                    (w, h)
                } else {
                    (w.div_ceil(sx), h.div_ceil(sy))
                };
                for row in 0..ph {
                    let start = row * p.stride;
                    out.extend_from_slice(&p.data[start..start + pw * bytes]);
                }
            }
            frames.push(out);
            if frames.len() >= limit {
                return frames;
            }
        }
    }
    dec.drain().unwrap();
    while let Some(f) = dec.receive().unwrap() {
        let (sx, sy, bytes) = match f.format {
            PixelFormat::Yuv420p => (2, 2, 1),
            PixelFormat::Yuv420p10 | PixelFormat::Yuv420p12 => (2, 2, 2),
            other => panic!("unexpected format {other:?}"),
        };
        let (w, h) = (f.width as usize, f.height as usize);
        let mut out = Vec::new();
        for (i, p) in f.planes.iter().enumerate() {
            let (pw, ph) = if i == 0 {
                (w, h)
            } else {
                (w.div_ceil(sx), h.div_ceil(sy))
            };
            for row in 0..ph {
                let start = row * p.stride;
                out.extend_from_slice(&p.data[start..start + pw * bytes]);
            }
        }
        frames.push(out);
        if frames.len() >= limit {
            return frames;
        }
    }
    frames
}

#[test]
#[ignore = "external FATE tiled vector; see docs/testing-external-corpora.md"]
fn tile_workers_match_single_thread() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Frame-parallel decoding off exercises the entropy-count merge; the
    // sweep also runs every tiled vector with workers through RPV_THREADS.
    let name = "vp90-2-08-tile_1x4.webm";
    let path = root.join("test-data/conformance/vp9/libvpx").join(name);
    let one = decode(&path, 1, 2);
    let four = decode(&path, 4, 2);
    assert!(
        !one.is_empty(),
        "{name}: the tiled vector decoded no frames"
    );
    assert_eq!(one.len(), four.len(), "{name}: frame count differs");
    for (i, (a, b)) in one.iter().zip(&four).enumerate() {
        assert_eq!(a, b, "{name}: frame {i} differs between 1 and 4 workers");
    }
}

#[test]
fn generated_tile_workers_match_single_thread() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.webm");
    let one = decode(&path, 1, 4);
    let four = decode(&path, 4, 4);
    assert_eq!(one.len(), 4);
    assert_eq!(one, four);
}

fn packets() -> Vec<rpv_core::Packet> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.webm");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push(packet);
    }
    packets
}

#[test]
fn flush_discards_output_and_reference_state_but_keeps_workers() {
    let packets = packets();
    let mut decoder = Decoder::new();
    decoder.set_threads(4);
    decoder.send(&packets[0]).unwrap();
    decoder.flush();
    assert_eq!(decoder.threads(), 4);
    assert!(decoder.receive().unwrap().is_none());
    let _ = decoder.send(&packets[1]);
    decoder.drain().unwrap();
    assert!(decoder.receive().unwrap().is_none());
    decoder.send(&packets[0]).unwrap();
    decoder.drain().unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[test]
fn output_queue_is_bounded_and_recovers_after_flush() {
    let packet = packets().remove(0);
    let mut decoder = Decoder::new();
    for _ in 0..16 {
        decoder.send(&packet).unwrap();
    }
    assert!(decoder.send(&packet).is_err());
    decoder.flush();
    decoder.send(&packet).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[allow(dead_code)]
mod support;
#[test]
fn generated_frames_match_literal_ffmpeg_hashes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.webm");
    let frames = decode(&path, 1, 4);
    let hashes: Vec<_> = frames.iter().map(|frame| support::md5(frame)).collect();
    assert_eq!(
        hashes,
        [
            "95b3b951acd431c90e13f13dc25e7f0e",
            "d922d219c48a022269646a1cd7334062",
            "7ee6e75b4cf38958ac7edfd6c0151aa5",
            "c586eea51e72019c8126e61437fcc75c"
        ]
    );
}

#[test]
fn oversized_packet_is_rejected_before_parsing() {
    let mut packet = packets().remove(0);
    packet.data.resize(64 * 1024 * 1024 + 1, 0);
    let mut decoder = Decoder::new();
    assert!(decoder.send(&packet).is_err());
    assert!(decoder.receive().unwrap().is_none());
    decoder.send(&packets()[0]).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[test]
fn overflowing_superframe_keeps_only_the_prior_queue() {
    let packet = packets().remove(0);
    let mut decoder = Decoder::new();
    for _ in 0..15 {
        decoder.send(&packet).unwrap();
    }
    let mut superframe = packet.clone();
    superframe.data.extend_from_slice(&packet.data);
    let marker = 0xc0 | (1 << 3) | 1;
    superframe.data.push(marker);
    superframe
        .data
        .extend_from_slice(&(packet.data.len() as u16).to_le_bytes());
    superframe
        .data
        .extend_from_slice(&(packet.data.len() as u16).to_le_bytes());
    superframe.data.push(marker);
    assert!(decoder.send(&superframe).is_err());
    let mut count = 0;
    while decoder.receive().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 15);
    decoder.send(&packet).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn worker_creation_failure_is_recoverable_and_keeps_prior_frames() {
    let mut single = BridgeDemuxer::open(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/single-tile.webm"),
    )
    .unwrap();
    let single = single.read_packet().unwrap().unwrap();
    let header =
        rpv_vp9::header::parse(&single.data, None, &std::array::from_fn(|_| None)).unwrap();
    assert_eq!(header.data.tile_cols_log2, 0);
    assert!(
        header.filter.loop_filter_level > 0,
        "single tile must exercise loop filtering"
    );
    let multi = packets().remove(0);
    let mut decoders: Vec<_> = [&single, &multi]
        .into_iter()
        .map(|packet| {
            let mut decoder = Decoder::new();
            decoder.send(packet).unwrap();
            decoder.set_threads(4);
            decoder
        })
        .collect();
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
    for (decoder, packet) in decoders.iter_mut().zip([&single, &multi]) {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decoder.send(packet)));
        assert!(
            matches!(result, Ok(Err(_))),
            "thread creation must return a recoverable error: {result:?}, tiles={}",
            rpv_vp9::header::parse(&packet.data, None, &std::array::from_fn(|_| None))
                .unwrap()
                .data
                .tile_cols_log2
        );
        assert!(decoder.receive().unwrap().is_some());
        assert!(decoder.receive().unwrap().is_none());
        decoder.set_threads(1);
        decoder.send(packet).unwrap();
        assert!(decoder.receive().unwrap().is_some());
    }
}

#[test]
fn pipeline_pool_can_be_reused_by_serial_decode_without_stale_shadow_rows() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/single-tile.webm");
    let expected = decode(&path, 1, 1);
    assert_eq!(expected.len(), 1);
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let packet = demux.read_packet().unwrap().unwrap();
    let mut decoder = Decoder::new();
    decoder.set_threads(4);
    decoder.send(&packet).unwrap();
    decoder.drain().unwrap();
    while decoder.receive().unwrap().is_some() {}
    decoder.set_threads(1);
    decoder.send(&packet).unwrap();
    let actual = decoder.receive().unwrap().expect("serial keyframe");
    let mut packed = Vec::new();
    for (plane, (width, height)) in actual.planes.iter().zip([
        (actual.width as usize, actual.height as usize),
        (
            (actual.width as usize).div_ceil(2),
            (actual.height as usize).div_ceil(2),
        ),
        (
            (actual.width as usize).div_ceil(2),
            (actual.height as usize).div_ceil(2),
        ),
    ]) {
        for row in 0..height {
            packed.extend_from_slice(&plane.data[row * plane.stride..row * plane.stride + width]);
        }
    }
    assert!(
        packed == expected[0],
        "serial keyframe reads the previous pipeline shadow rows"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn persistent_pools_keep_thread_count_bounded_across_frames_and_flushes() {
    fn thread_count() -> usize {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        status
            .lines()
            .find_map(|l| l.strip_prefix("Threads:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    let packets = packets();
    let mut decoder = Decoder::new();
    decoder.set_threads(4);
    for pkt in &packets {
        decoder.send(pkt).unwrap();
        while decoder.receive().unwrap().is_some() {}
    }
    decoder.drain().unwrap();
    while decoder.receive().unwrap().is_some() {}
    let after_warmup = thread_count();
    for round in 0..8 {
        if round % 2 == 1 {
            decoder.flush();
        }
        for pkt in &packets {
            decoder.send(pkt).unwrap();
            while decoder.receive().unwrap().is_some() {}
        }
        decoder.drain().unwrap();
        while decoder.receive().unwrap().is_some() {}
        let now = thread_count();
        assert!(
            now <= after_warmup + 1,
            "VP9 decoder spawned threads on round {round}: warmup={after_warmup}, now={now}"
        );
    }
}
