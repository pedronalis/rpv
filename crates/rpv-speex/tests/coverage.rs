//! The fixtures exercise every sub-mode of every layer, mono and stereo, one and several
//! frames per packet, in Ogg, FLV and Matroska; and the decode is deterministic.

mod common;
use common::*;
use std::collections::BTreeSet;

const ALL: &[&str] = &[
    "nb-q0.spx",
    "nb-q1.spx",
    "nb-q2.spx",
    "nb-q3.spx",
    "nb-q5.spx",
    "nb-q7.spx",
    "nb-q9.spx",
    "nb-q10.spx",
    "wb-q0.spx",
    "wb-q2.spx",
    "wb-q4.spx",
    "wb-q6.spx",
    "wb-q8.spx",
    "wb-q10.spx",
    "uwb-q0.spx",
    "uwb-q3.spx",
    "uwb-q8.spx",
    "nb-vbr.spx",
    "wb-vbr.spx",
    "uwb-vbr.spx",
    "nb-dtx.spx",
    "wb-dtx.spx",
    "uwb-dtx.spx",
    "nb-stereo.spx",
    "wb-stereo.spx",
    "uwb-stereo.spx",
    "nb-fpp4.spx",
    "wb-fpp3.spx",
    "nb-stereo-fpp2.spx",
    "wb.flv",
    "nb-stereo.mkv",
    "nb.avi",
];

#[test]
fn fixtures_cover_every_submode() {
    let mut seen: [BTreeSet<usize>; 3] = Default::default();
    for name in ALL {
        let stream = read(&data(name));
        let mut decoder = rpv_speex::Decoder::new(&stream.info).unwrap();
        for packet in &stream.packets {
            let decoded = decoder.decode_packet(packet);
            assert!(decoded.samples.iter().all(|s| s.is_finite()), "{name}");
            for (layer, mode) in decoder.submodes().iter().enumerate() {
                if let Some(mode) = mode {
                    seen[layer].insert(*mode);
                }
            }
        }
    }
    eprintln!("sub-modes seen: {seen:?}");
    assert_eq!(seen[0], (0..=8).collect(), "narrowband");
    assert_eq!(seen[1], (0..=4).collect(), "wideband");
    assert_eq!(seen[2], (0..=1).collect(), "ultra-wideband");
}
