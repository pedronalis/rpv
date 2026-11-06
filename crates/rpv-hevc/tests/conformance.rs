use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind};
use rpv_hevc::{Event, Parser};
use std::{path::Path, process::Command};

fn positions(path: &Path, kind: &str) -> Vec<i64> {
    let entries = if kind == "frames" {
        "frame=pkt_pos"
    } else {
        "packet=pos"
    };
    let output = Command::new("/usr/bin/ffprobe")
        .args([
            "-v",
            "error",
            "-threads",
            "4",
            "-select_streams",
            "v:0",
            &format!("-show_{kind}"),
            "-show_entries",
            entries,
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "ffprobe {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split(',').next()?.parse().ok())
        .collect()
}
#[test]
#[ignore = "all FATE HEVC streams against ffprobe output order"]
fn conformance_output_order() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = std::fs::read_to_string(root.join("scripts/conformance.sha256")).unwrap();
    let paths = manifest
        .lines()
        .filter_map(|line| line.split_once("  ").map(|(_, p)| p))
        .filter(|p| p.starts_with("test-data/conformance/hevc/") && !p.ends_with("/md5sum"))
        .map(|p| root.join(p));
    let (mut files, mut pictures) = (0, 0);
    let mut failures = Vec::new();

    for path in paths {
        if std::env::var("RPV_CONFORMANCE_FILTER")
            .is_ok_and(|f| !path.file_name().unwrap().to_string_lossy().contains(&f))
        {
            continue;
        }
        if matches!(
            path.file_name().and_then(|v| v.to_str()),
            Some("EXT_A_ericsson_3.bit" | "TSUNEQBD_A_MAIN10_Technicolor_2.bit")
        ) {
            assert!(
                positions(&path, "frames").is_empty(),
                "previously unsupported oracle now produces pictures"
            );
            println!(
                "software {}: no software oracle (recorded in phase 2 decisions)",
                path.display()
            );
            continue;
        }
        let result = (|| -> Result<usize, String> {
            let want = positions(&path, "frames");
            let packets = positions(&path, "packets");
            let mut demux = BridgeDemuxer::open(&path).map_err(|e| e.to_string())?;
            let info = demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .ok_or("no video")?
                .clone();
            let mut parser = Parser::new(&info).map_err(|e| e.to_string())?;
            let (mut got, mut n) = (Vec::new(), 0);
            while let Some(mut pkt) = demux.read_packet().map_err(|e| e.to_string())? {
                if pkt.stream != info.index {
                    continue;
                }
                pkt.pts = Some(*packets.get(n).ok_or("more packets than ffprobe")?);
                n += 1;
                for event in parser.push(&pkt).map_err(|e| format!("packet {n}: {e}"))? {
                    if let Event::Output { pts, .. } = event {
                        got.push(pts);
                    }
                }
            }
            for event in parser.flush() {
                if let Event::Output { pts, .. } = event {
                    got.push(pts);
                }
            }
            if got != want {
                let at = got.iter().zip(&want).position(|(a, b)| a != b);
                return Err(format!(
                    "order/count: got {} want {}, first mismatch {at:?}; got {:?} want {:?}",
                    got.len(),
                    want.len(),
                    got.iter().take(8).collect::<Vec<_>>(),
                    want.iter().take(8).collect::<Vec<_>>()
                ));
            }
            Ok(got.len())
        })();
        files += 1;
        match result {
            Ok(n) => {
                pictures += n;
                println!("equal {}: {n} outputs", path.display());
            }
            Err(e) => {
                println!("FAIL {}: {e}", path.display());
                failures.push((path, e));
            }
        }
    }
    println!(
        "{files} files in scope; {pictures} matching outputs; {} failures",
        failures.len()
    );
    assert!(failures.is_empty(), "{failures:#?}");
}
