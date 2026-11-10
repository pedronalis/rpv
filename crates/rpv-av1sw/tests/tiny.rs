use rpv_av1sw::Decoder;
use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};

#[path = "../../rpv-vp9sw/tests/support/mod.rs"]
mod support;
use support::{md5, pack};

/// `/usr/bin/ffmpeg -c:v libdav1d -i tiny.ivf -f framemd5 -`.
const LIBDAV1D: [&str; 10] = [
    "c92233646f8f37d3759f6f5c46ddcbaf",
    "80657a1dc453c54b8afcd78e3d4625ca",
    "5050c63133ca71ea1ec03b9a6a60f192",
    "e951bc3c6c252f1dc95f545c94f23d33",
    "442638a38a5d468e28951ea3fda042ca",
    "dd3d1ef6d15aed1c6e4264b62257423d",
    "188afb7adfa731f617f1db96ac5054d2",
    "9272cac14fc7f0ca64c87c45684bcc9c",
    "f0fde0063e38397cc89fe015da362bf3",
    "897835afab2314e6e866446d2f81aedf",
];

#[test]
fn tiny_fixture_equals_libdav1d_at_every_thread_count() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.ivf");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        packets.push(p);
    }
    for threads in [1, 2, 4] {
        let mut dec = Decoder::new(&info).unwrap();
        dec.set_threads(threads);
        let mut got = Vec::new();
        for p in &packets {
            dec.send(p).unwrap();
            while let Some(f) = dec.receive().unwrap() {
                got.push(md5(&pack(&f)));
            }
        }
        dec.drain().unwrap();
        while let Some(f) = dec.receive().unwrap() {
            got.push(md5(&pack(&f)));
        }
        assert_eq!(got, LIBDAV1D, "{threads} threads");
    }
}
