//! Per-file verdict of `cadence-dedup`, on the background scan's path (native demux, software
//! decoder, the same gate, measure and rule).
//!
//! `rpv-cadence-probe [--tsv] <file>...` decodes all stretches of each file and prints the
//! gate, each stretch's numbers and the verdict the player's rule reaches over them in order;
//! `--tsv` prints one tab-separated line per file instead. `--gate <file>...` opens each file
//! as the player does, then times the gate twice. `--decode <file.mkv>` times the player's software H.264 decoder alone (1
//! and 4 frame threads) over the whole file.
use rpv::cadence::{self, Outcome};
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() -> ExitCode {
    let mut tsv = false;
    let mut files = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tsv" => tsv = true,
            // The open thread's cost: the gate's wall time on each file, twice.
            "--gate" => {
                for path in args.by_ref() {
                    // As at the player's open: its own demuxer has read the header already.
                    let start = Instant::now();
                    let player = rpv::playback::Playback::open(std::path::Path::new(&path));
                    println!(
                        "player open {:.1} ms {}",
                        start.elapsed().as_secs_f64() * 1e3,
                        if player.is_ok() { "ok" } else { "failed" }
                    );
                    for read in ["first", "second"] {
                        let start = Instant::now();
                        let gate = cadence::gate(std::path::Path::new(&path));
                        println!(
                            "gate {read} read {:.1} ms {} {path}",
                            start.elapsed().as_secs_f64() * 1e3,
                            gate.map_or_else(
                                |e| format!("outside: {e}"),
                                |g| format!("step {:.3} ms", g.step * 1e3)
                            )
                        );
                    }
                }
                return ExitCode::SUCCESS;
            }
            "--decode" => {
                let path = std::path::PathBuf::from(args.next().unwrap_or_default());
                for threads in [1, 4] {
                    match decode_rate(&path, threads) {
                        Ok((pictures, seconds, reducing)) => println!(
                            "decode {threads} threads: {pictures} pictures in {seconds:.2} s, {:.1} per second, \
                             of which reducing {reducing:.2} s",
                            pictures as f64 / seconds
                        ),
                        Err(e) => {
                            eprintln!("decode: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
                return ExitCode::SUCCESS;
            }
            _ => files.push(std::path::PathBuf::from(arg)),
        }
    }
    if files.is_empty() {
        eprintln!("usage: rpv-cadence-probe [--tsv] <file>...");
        return ExitCode::from(2);
    }
    let cancel = AtomicBool::new(false);
    let mut failed = false;
    for path in &files {
        let name = path.file_name().map_or(path.display().to_string(), |n| {
            n.to_string_lossy().into_owned()
        });
        let start = Instant::now();
        let gate = match cadence::gate(path) {
            Ok(gate) => gate,
            Err(reason) => {
                if tsv {
                    println!("{name}\toutside: {reason}\t-\t-\t-\t-\t-\t-");
                } else {
                    println!("{name}\n  outside the gate: {reason}");
                }
                continue;
            }
        };
        let mut times = Vec::new();
        let measured = cadence::measure(path, &gate, true, &cancel, |_| {
            times.push(start.elapsed().as_secs_f64())
        });
        let stretches = match measured {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{name}: {e}");
                failed = true;
                continue;
            }
        };
        let seconds = start.elapsed().as_secs_f64();
        let rule = cadence::verdict(&stretches) == Some(true);
        // The scan's provisional yes: after how many stretches and seconds.
        let provisional = (1..=stretches.len()).find(|&n| cadence::provisional(&stretches[..n]));
        let used = provisional.map_or("-".to_owned(), |n| n.to_string());
        let early = provisional.map_or("-".to_owned(), |n| format!("{:.1}", times[n - 1]));
        let decided: Vec<_> = stretches
            .iter()
            .filter(|s| s.outcome() != Outcome::Undecided)
            .collect();
        let shares: Vec<_> = stretches
            .iter()
            .map(|s| format!("{:.1}%/{}", s.share() * 100.0, s.moving))
            .collect();
        let lowest = decided.iter().map(|s| s.share()).fold(f64::NAN, f64::min);
        let highest = decided.iter().map(|s| s.share()).fold(f64::NAN, f64::max);
        let rate = 1.0 / gate.step;
        if tsv {
            println!(
                "{name}\t{rate:.3}\t{}\t{used}\t{:.1}\t{:.1}\t{}\t{seconds:.1}\t{early}",
                if rule { "yes" } else { "no" },
                lowest * 100.0,
                highest * 100.0,
                shares.join(" ")
            );
            continue;
        }
        println!(
            "{name}\n  gate: {:?} {}x{} rate {rate:.3} step {:.3} ms",
            gate.stream.codec,
            gate.stream.width,
            gate.stream.height,
            gate.step * 1e3
        );
        for (n, s) in stretches.iter().enumerate() {
            println!(
                "  stretch {} at {:.1} s: pictures {} moving {} repeats 0/1/2+ {}/{}/{} share {:.1}% {:?}",
                n + 1,
                s.at,
                s.pictures,
                s.moving,
                s.repeats[0],
                s.repeats[1],
                s.repeats[2],
                s.share() * 100.0,
                s.outcome()
            );
        }
        println!(
            "  verdict {} (provisional yes after {used} stretches, {early} s) seconds {seconds:.1}",
            if rule { "yes" } else { "no" }
        );
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Pictures out of the software H.264 decoder and the seconds it took, demux excluded.
fn decode_rate(path: &std::path::Path, threads: usize) -> rpv_core::Result<(usize, f64, f64)> {
    let mut demux = rpv_mkv::MkvDemuxer::open(path)?;
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .cloned()
        .ok_or_else(|| rpv_core::Error::Unsupported("no video".into()))?;
    let mut packets = Vec::new();
    while let Some(p) = demux.read_packet()? {
        if p.stream == info.index {
            packets.push(p);
        }
    }
    let mut decoder = rpv_h264sw::Decoder::new(&info)?;
    decoder.set_threads(threads)?;
    let start = Instant::now();
    let (mut pictures, mut reducing) = (0, 0.0);
    let mut take = |frame: rpv_core::VideoFrame| {
        let at = Instant::now();
        std::hint::black_box(cadence::reduce(&frame));
        reducing += at.elapsed().as_secs_f64();
        pictures += 1;
    };
    for p in &packets {
        decoder.send(p)?;
        while let Some(frame) = decoder.receive()? {
            take(frame);
        }
    }
    decoder.finish()?;
    while let Some(frame) = decoder.receive()? {
        take(frame);
    }
    Ok((pictures, start.elapsed().as_secs_f64(), reducing))
}
