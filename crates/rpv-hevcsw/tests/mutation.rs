use rpv_core::{Codec, Packet, Rational, StreamInfo, StreamKind, VideoDecoder};
use std::time::{Duration, Instant};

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

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
#[ignore = "external HEVC FATE seed; RPV_FUZZ_SECS=600 for a full run"]
fn mutated_streams_never_panic() {
    let Some(mut seed) = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/conformance/hevc/fate/ipcm_A_NEC_2.bit"),
    )
    .ok() else {
        panic!("required HEVC fuzz seed unavailable");
    };
    let secs = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2u64);
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut runs = 0u64;
    while Instant::now() < deadline {
        runs += 1;
        let mut data = seed.clone();
        let flips = 1 + (xorshift(&mut rng) % 8) as usize;
        for _ in 0..flips {
            let i = (xorshift(&mut rng) as usize) % data.len();
            data[i] ^= 1 << (xorshift(&mut rng) % 8);
        }
        let trunc = (xorshift(&mut rng) as usize) % (data.len() + 1);
        data.truncate(trunc);
        let mut dec = rpv_hevcsw::Decoder::new(&info()).unwrap();
        let _ = dec.send(&Packet {
            stream: 0,
            pts: Some(0),
            dts: Some(0),
            duration: None,
            keyframe: false,
            data,
        });
        while let Ok(Some(_)) = dec.receive() {}
        seed = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../test-data/conformance/hevc/fate/ipcm_A_NEC_2.bit"),
        )
        .unwrap();
    }
    eprintln!("fuzz runs: {runs}");
}
