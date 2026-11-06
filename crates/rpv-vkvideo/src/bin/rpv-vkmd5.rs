//! GPU-only decoder readback, with software demuxing limited to legacy containers.
use rpv_core::{Demuxer, Error, Result, StreamKind};
use rpv_vkvideo::{DeviceContext, GpuFrame, VkDecoder};
use std::{
    io::{self, Write},
    path::Path,
    sync::Arc,
};
fn open(path: &Path) -> Result<Box<dyn Demuxer>> {
    Ok(
        match path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "mkv" | "webm" => Box::new(rpv_mkv::MkvDemuxer::open(path)?),
            "mp4" | "mov" => Box::new(rpv_mp4::Mp4Demuxer::open(path)?),
            _ => Box::new(rpv_bridge::BridgeDemuxer::open(path)?),
        },
    )
}
fn frame(out: &mut impl Write, f: GpuFrame) -> Result<()> {
    let cpu = f.download();
    let bytes: Vec<_> = cpu.planes.into_iter().flat_map(|p| p.data).collect();
    writeln!(
        out,
        "0, {}, {}, 0, {}, {}",
        f.pts,
        f.pts,
        bytes.len(),
        rpv_bridge::md5(&bytes)
    )
    .map_err(Error::Io)
}
fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or_else(|| Error::Invalid("usage: rpv-vkmd5 <file> [--frames N]".into()))?;
    let mut limit = usize::MAX;
    while let Some(arg) = args.next() {
        if arg != "--frames" {
            return Err(Error::Invalid("unknown option".into()));
        }
        limit = args
            .next()
            .and_then(|s| s.parse().ok())
            .filter(|&n| n > 0)
            .ok_or_else(|| Error::Invalid("invalid frame limit".into()))?;
    }
    let mut demux = open(Path::new(&path))?;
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
    let mut n = 0;
    while let Some(packet) = demux.read_packet()? {
        if packet.stream != info.index {
            continue;
        }
        decoder.send(&packet)?;
        while let Some(f) = decoder.receive()? {
            frame(&mut out, f)?;
            n += 1;
            if n >= limit {
                return Ok(());
            }
        }
    }
    decoder.finish()?;
    while let Some(f) = decoder.receive()? {
        frame(&mut out, f)?;
        n += 1;
        if n >= limit {
            break;
        }
    }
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
