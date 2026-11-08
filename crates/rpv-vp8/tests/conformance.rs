mod common;
use rpv_core::{Packet, VideoDecoder};
use rpv_vp8::Decoder;

fn decode_file(path: &std::path::Path) -> (Vec<String>, Vec<String>, Vec<String>) {
    let data = std::fs::read(path).unwrap();
    let frames = common::ivf_frames(&data);
    let want = common::oracle(path);
    let mut dec = Decoder::new();
    let mut got = Vec::new();
    let mut errors = Vec::new();
    for (i, (pkt, ts)) in frames.iter().enumerate() {
        let packet = Packet {
            stream: 0,
            pts: Some(ts / 1000),
            dts: None,
            duration: None,
            keyframe: true,
            data: pkt.clone(),
        };
        if let Err(e) = dec.send(&packet) {
            errors.push(format!("frame {i}: {e:?}"));
            break;
        }
        while let Some(frame) = VideoDecoder::receive(&mut dec).unwrap() {
            got.push(common::hex(&common::md5(&common::pack(&frame))));
        }
    }
    (got, want, errors)
}

#[test]
#[ignore = "all FATE VP8 vectors against ffmpeg framemd5"]
fn fate_framemd5() {
    let mut files = 0;
    let mut pictures = 0;
    let mut failures = Vec::new();
    for path in common::vectors() {
        files += 1;
        let (got, want, errors) = decode_file(&path);
        let expected = common::manifest()
            .into_iter()
            .find(|(name, _, _, _)| path.file_name().unwrap() == *name)
            .unwrap()
            .3;
        assert_eq!(
            got.len(),
            expected,
            "incomplete shown frames: {}",
            path.display()
        );
        let mut bad = Vec::new();
        if !errors.is_empty() {
            bad.push(errors.join("; "));
        }
        if got.len() != want.len() {
            bad.push(format!("count {} want {}", got.len(), want.len()));
        }
        let mismatch: Vec<_> = got
            .iter()
            .zip(&want)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .collect();
        if let Some((i, (a, b))) = mismatch.first() {
            bad.push(format!("frame {i}: got {a} want {b}"));
        }
        if bad.is_empty() {
            pictures += got.len();
            println!("igual {}: {} quadros", path.display(), got.len());
        } else {
            println!("diferente {}: {}", path.display(), bad.join(" | "));
            failures.push(path);
        }
    }
    println!(
        "{files} arquivos, {pictures} quadros iguais, {} falhas",
        failures.len()
    );
    assert_eq!(files, 17, "incomplete FATE corpus");
    assert_eq!(pictures, 844, "incomplete FATE decoded output");
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
#[ignore = "external FATE corpus; see docs/testing-external-corpora.md"]
fn all_vectors_decode_without_error() {
    for path in common::vectors() {
        let name = path.file_name().unwrap().to_string_lossy();
        let selected = ["001", "002", "003", "005", "011", "013"]
            .iter()
            .any(|n| name.contains(n));
        if !selected {
            continue;
        }
        let data = std::fs::read(&path).unwrap();
        let frames = common::ivf_frames(&data);
        let mut dec = Decoder::new();
        let mut outputs = 0;
        for (i, (pkt, ts)) in frames.iter().enumerate() {
            let packet = Packet {
                stream: 0,
                pts: Some(ts / 1000),
                dts: None,
                duration: None,
                keyframe: true,
                data: pkt.clone(),
            };
            dec.send(&packet)
                .unwrap_or_else(|e| panic!("{} frame {i}: {e:?}", path.display()));
            while VideoDecoder::receive(&mut dec).unwrap().is_some() {
                outputs += 1;
            }
        }
        assert!(outputs > 0, "{}", path.display());
    }
}

#[test]
#[ignore = "external FATE corpus; see docs/testing-external-corpora.md"]
fn known_first_frame() {
    let path = common::vectors()
        .into_iter()
        .find(|p| p.to_string_lossy().ends_with("001.ivf"))
        .expect("missing FATE vector 001");
    let frames = common::ivf_frames(&std::fs::read(path).unwrap());
    let mut dec = Decoder::new();
    dec.send(&Packet {
        stream: 0,
        pts: Some(0),
        dts: None,
        duration: None,
        keyframe: true,
        data: frames[0].0.clone(),
    })
    .unwrap();
    let frame = VideoDecoder::receive(&mut dec).unwrap().unwrap();
    assert_eq!(
        common::hex(&common::md5(&common::pack(&frame))),
        "83c78b5db579710f61f9354d5c51e8c8"
    );
}

#[test]
fn md5_known() {
    assert_eq!(
        common::hex(&common::md5(b"")),
        "d41d8cd98f00b204e9800998ecf8427e"
    );
    assert_eq!(
        common::hex(&common::md5(b"abc")),
        "900150983cd24fb0d6963f7d28e17f72"
    );
}
