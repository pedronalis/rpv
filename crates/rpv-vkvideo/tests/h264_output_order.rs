use rpv_core::{Demuxer, SeekMode, StreamKind};
use std::{path::PathBuf, time::Duration};

/// Prints, one per line in seconds, the display times the H.264 parser
/// outputs for a Matroska file from a start time for a span (CPU only):
/// `RPV_ORDER_FILE=<mkv> [RPV_ORDER_FROM=300] [RPV_ORDER_SPAN=60]
/// [RPV_ORDER_OUT=<list>]`.
#[test]
#[ignore = "reads a local file named by RPV_ORDER_FILE"]
fn h264_parser_output_times() {
    let path = PathBuf::from(std::env::var_os("RPV_ORDER_FILE").expect("RPV_ORDER_FILE"));
    let var = |name, default| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(default)
    };
    let (from, span) = (var("RPV_ORDER_FROM", 300.0), var("RPV_ORDER_SPAN", 60.0));
    let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let seconds = |pts: i64| pts as f64 * info.time_base.num as f64 / info.time_base.den as f64;
    demux
        .seek(Duration::from_secs_f64(from), SeekMode::Keyframe)
        .unwrap();
    let mut parser = rpv_h264::Parser::new(&info).unwrap();
    let mut out = Vec::new();
    let mut take = |events: Vec<rpv_h264::Event>| {
        for e in events {
            if let rpv_h264::Event::Output { pts, .. } = e {
                out.push(seconds(pts));
            }
        }
    };
    while let Some(pkt) = demux.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        if pkt.pts.is_some_and(|p| seconds(p) > from + span + 2.0) {
            break;
        }
        take(parser.push(&pkt).unwrap());
        take(parser.end_access_unit().unwrap());
    }
    take(parser.flush());
    let window: Vec<f64> = out
        .into_iter()
        .filter(|t| (from..from + span).contains(t))
        .collect();
    let mut text: String = window.iter().map(|t| format!("{t:.3}\n")).collect();
    let disorder = window.windows(2).filter(|w| w[1] <= w[0]).count();
    text += &format!(
        "outputs {} out-of-order {disorder} reorder-depth {}\n",
        window.len(),
        parser.reorder_depth()
    );
    match std::env::var_os("RPV_ORDER_OUT") {
        Some(out) => std::fs::write(out, text).unwrap(),
        None => print!("{text}"),
    }
}
