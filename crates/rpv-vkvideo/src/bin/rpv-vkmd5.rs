//! GPU-only decoder readback, with software demuxing limited to legacy containers.
use rpv_core::{Error, Result, StreamKind};
use rpv_vkvideo::{DeviceContext, VkDecoder};
use std::{
    io::{self, Write},
    path::Path,
    sync::Arc,
};
#[path = "common/checksums.rs"]
mod checksums;
mod common;
fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or_else(|| {
        Error::Invalid("usage: rpv-vkmd5 <file> [--frames N] [--threads 1..4]".into())
    })?;
    let mut limit = usize::MAX;
    let mut threads = 1;
    while let Some(arg) = args.next() {
        if arg == "--threads" {
            threads = args
                .next()
                .and_then(|s| s.parse().ok())
                .filter(|n| (1..=4).contains(n))
                .ok_or_else(|| Error::Invalid("readback threads must be 1..4".into()))?;
            continue;
        }
        if arg != "--frames" {
            return Err(Error::Invalid("unknown option".into()));
        }
        limit = args
            .next()
            .and_then(|s| s.parse().ok())
            .filter(|&n| n > 0)
            .ok_or_else(|| Error::Invalid("invalid frame limit".into()))?;
    }
    let mut demux = common::open(Path::new(&path))?;
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .ok_or_else(|| Error::Unsupported("no video stream".into()))?
        .clone();
    let ctx = Arc::new(DeviceContext::headless()?);
    let mut decoder = VkDecoder::new(&ctx, &info)?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    writeln!(out,"#format: frame checksums\n#version: 2\n#hash: MD5\n#tb 0: {}/{}\n#media_type 0: video\n#codec_id 0: rawvideo\n#dimensions 0: {}x{}\n#stream#, dts, pts, duration, size, hash",info.time_base.num,info.time_base.den,info.width,info.height).map_err(Error::Io)?;
    out.flush().map_err(Error::Io)?;
    drop(out);
    let mut readback = checksums::Readback::new(threads);
    let decoded = (|| -> Result<usize> {
        let mut n = 0;
        while let Some(packet) = demux.read_packet()? {
            if packet.stream != info.index {
                continue;
            }
            decoder.send(&packet)?;
            while let Some(f) = decoder.receive()? {
                readback.send(f)?;
                n += 1;
                if n >= limit {
                    return Ok(n);
                }
            }
        }
        decoder.finish()?;
        while let Some(f) = decoder.receive()? {
            readback.send(f)?;
            n += 1;
            if n >= limit {
                break;
            }
        }
        Ok(n)
    })();
    let finished = readback.finish();
    let n = decoded?;
    finished?;
    if n == 0 {
        return Err(Error::Invalid("no decoded video pictures".into()));
    }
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
