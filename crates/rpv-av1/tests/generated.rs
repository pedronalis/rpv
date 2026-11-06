use rpv_core::{Demuxer, StreamKind};

#[test]
#[ignore = "generated SVT-AV1 4K10 grain fixture"]
fn svt_4k10_grain_headers_and_output_order() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = std::env::var_os("RPV_AV1_GENERATED")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target/av1-4k-grain-sample.mkv"));
    let mut demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = rpv_av1::Parser::new(&info).unwrap();
    let (mut outputs, mut grain) = (Vec::new(), 0);
    let mut packets = 0;
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        packets += 1;
        for e in parser.push(&pkt).unwrap() {
            match e {
                rpv_av1::Event::Decode(p) => {
                    assert_eq!((p.header.upscaled, p.header.height), (3840, 2160));
                    if p.header.data.flags.apply_grain() != 0 {
                        assert!(p.header.grain.num_y_points > 0);
                        grain += 1;
                    }
                }
                rpv_av1::Event::Output { pts, .. } => outputs.push(pts),
                _ => {}
            }
        }
    }
    for e in parser.flush() {
        if let rpv_av1::Event::Output { pts, .. } = e {
            outputs.push(pts);
        }
    }
    assert_eq!(outputs.len(), packets);
    assert!(outputs.windows(2).all(|p| p[0] < p[1]));
    assert!(grain >= packets);
    println!(
        "{packets} packets, {} ordered outputs, {grain} grain headers",
        outputs.len()
    );
}
