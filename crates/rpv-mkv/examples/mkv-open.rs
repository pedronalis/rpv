//! Times opening, the first packet and (with --all) a full read: `mkv-open <file> [--all]`.
use rpv_core::Demuxer;
use std::time::Instant;
fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("uso: mkv-open <arquivo> [--all]");
    let t = Instant::now();
    let mut demux = rpv_mkv::MkvDemuxer::open(path.as_ref()).unwrap();
    let open = t.elapsed();
    demux.read_packet().unwrap();
    let first = t.elapsed();
    let mut count = 1;
    if std::env::args().any(|a| a == "--all") {
        while demux.read_packet().unwrap().is_some() {
            count += 1;
        }
    }
    println!(
        "abertura {:.1} ms · primeiro pacote {:.1} ms · {count} pacotes em {:.2} s",
        open.as_secs_f64() * 1e3,
        first.as_secs_f64() * 1e3,
        t.elapsed().as_secs_f64()
    );
}
