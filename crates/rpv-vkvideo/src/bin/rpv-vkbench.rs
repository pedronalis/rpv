//! Decode throughput without readback, rendering or software video decoding.
use rpv_core::{Error, Result, StreamKind};
use rpv_vkvideo::{DeviceContext, VkDecoder};
use std::{path::Path, sync::Arc, time::Instant};
mod common;
fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or_else(|| Error::Invalid("usage: rpv-vkbench <file> [--frames N]".into()))?;
    let mut limit = usize::MAX;
    if let Some(option) = args.next() {
        if option != "--frames" {
            return Err(Error::Invalid("unknown option".into()));
        }
        limit = args
            .next()
            .and_then(|v| v.parse().ok())
            .filter(|&v| v > 0)
            .ok_or_else(|| Error::Invalid("invalid frame limit".into()))?;
    }
    if args.next().is_some() {
        return Err(Error::Invalid("unexpected argument".into()));
    }
    let start = Instant::now();
    let mut demux = common::open(Path::new(&path))?;
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .ok_or_else(|| Error::Unsupported("no video stream".into()))?
        .clone();
    let ctx = Arc::new(DeviceContext::headless()?);
    let mut decoder = VkDecoder::new(&ctx, &info)?;
    let mut frames = 0;
    'packets: while let Some(packet) = demux.read_packet()? {
        if packet.stream != info.index {
            continue;
        }
        decoder.send(&packet)?;
        while decoder.receive()?.is_some() {
            frames += 1;
            if frames >= limit {
                break 'packets;
            }
        }
    }
    if frames < limit {
        decoder.finish()?;
        while decoder.receive()?.is_some() {
            frames += 1;
            if frames >= limit {
                break;
            }
        }
    }
    if frames == 0 {
        return Err(Error::Invalid("no decoded video pictures".into()));
    }
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "{frames} frames; {seconds:.3} seconds; {:.3} frames/second; zero readback bytes",
        frames as f64 / seconds
    );
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(if matches!(e, Error::Unsupported(_)) {
            77
        } else {
            1
        });
    }
}
