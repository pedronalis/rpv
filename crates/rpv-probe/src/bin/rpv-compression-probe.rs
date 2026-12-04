//! Read-only, bounded sampling of decoded-picture quantizers using native parsers.
use rpv_core::{Codec, Demuxer, Packet, Quantizer, Result, SeekMode, StreamInfo, StreamKind};
use std::{collections::BTreeMap, path::Path, time::Duration};

enum Parser {
    H264(rpv_h264::Parser, Option<rpv_h264::Params>),
    Hevc(rpv_hevc::Parser, Option<rpv_hevc::Params>),
    Av1(rpv_av1::Parser, Option<rpv_av1::Params>),
    Vp9(rpv_vp9::Parser),
    Unknown,
}
enum Event {
    Decode(u8, Option<Quantizer>),
    Output(u8, i64),
    Free(u8),
}
impl Parser {
    fn new(info: &StreamInfo) -> Result<Self> {
        Ok(match info.codec {
            Codec::H264 => {
                let p = rpv_h264::Parser::new(info)?;
                let a = p.initial_params();
                Self::H264(p, a)
            }
            Codec::Hevc => {
                let p = rpv_hevc::Parser::new(info)?;
                let a = p.initial_params();
                Self::Hevc(p, a)
            }
            Codec::Av1 => {
                let p = rpv_av1::Parser::new(info)?;
                let a = p.initial_params();
                Self::Av1(p, a)
            }
            Codec::Vp9 => Self::Vp9(rpv_vp9::Parser::new(info)?),
            _ => Self::Unknown,
        })
    }
    fn events(&mut self, packet: Option<&Packet>) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        macro_rules! parse {
            ($parser:ident) => {
                if let Some(p) = packet {
                    $parser.push(p)?
                } else {
                    $parser.flush()
                }
            };
        }
        match self {
            // Unsupported codecs carry no invented quantizer. These samples
            // denote demuxed video packets, not a claim of decoded frame count.
            Self::Unknown => {
                if let Some(p) = packet {
                    out.push(Event::Decode(0, None));
                    out.push(Event::Output(0, p.pts.or(p.dts).unwrap_or(0)));
                }
            }
            Self::H264(parser, params) => {
                for e in parse!(parser) {
                    match e {
                        rpv_h264::Event::Params(p) => *params = Some(p),
                        rpv_h264::Event::Decode(p) => out.push(Event::Decode(
                            p.slot,
                            params.as_ref().and_then(|a| p.quantizer(&a.pps)),
                        )),
                        rpv_h264::Event::Output { slot, pts } => out.push(Event::Output(slot, pts)),
                        rpv_h264::Event::Free { slot } => out.push(Event::Free(slot)),
                    }
                }
            }
            Self::Hevc(parser, params) => {
                for e in parse!(parser) {
                    match e {
                        rpv_hevc::Event::Params(p) => *params = Some(p),
                        rpv_hevc::Event::Decode(p) => out.push(Event::Decode(
                            p.slot,
                            params.as_ref().and_then(|a| p.quantizer(&a.sps, &a.pps)),
                        )),
                        rpv_hevc::Event::Output { slot, pts } => out.push(Event::Output(slot, pts)),
                        rpv_hevc::Event::Free { slot } => out.push(Event::Free(slot)),
                    }
                }
            }
            Self::Av1(parser, params) => {
                for e in parse!(parser) {
                    match e {
                        rpv_av1::Event::Params(p) => *params = Some(p),
                        rpv_av1::Event::Decode(p) => out.push(Event::Decode(
                            p.slot,
                            params.as_ref().and_then(|a| p.header.quantizer(a.depth)),
                        )),
                        rpv_av1::Event::Output { slot, pts, .. } => {
                            out.push(Event::Output(slot, pts))
                        }
                        rpv_av1::Event::Free { slot } => out.push(Event::Free(slot)),
                    }
                }
            }
            Self::Vp9(parser) => {
                for e in parse!(parser) {
                    match e {
                        rpv_vp9::Event::Params(_) => {}
                        rpv_vp9::Event::Decode(p) => {
                            out.push(Event::Decode(p.slot, p.header.quantizer()))
                        }
                        rpv_vp9::Event::Output { slot, pts } => out.push(Event::Output(slot, pts)),
                        rpv_vp9::Event::Free { slot } => out.push(Event::Free(slot)),
                    }
                }
            }
        }
        Ok(out)
    }
}

fn probe(path: &Path, windows: usize, frames: usize, at: Option<f64>) -> Result<()> {
    let mut file = std::fs::File::open(path)?;
    let mut magic = [0; 4];
    std::io::Read::read_exact(&mut file, &mut magic)?;
    let mut demux: Box<dyn Demuxer> = if magic == [0x1a, 0x45, 0xdf, 0xa3] {
        Box::new(rpv_mkv::MkvDemuxer::open(path)?)
    } else {
        Box::new(rpv_mp4::Mp4Demuxer::open(path)?)
    };
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .cloned()
        .ok_or_else(|| rpv_core::Error::Invalid("no video stream".into()))?;
    let duration = demux.duration().unwrap_or_default().as_secs_f64();
    let start = demux.start_time().unwrap_or_default().as_secs_f64();
    println!("window,target_s,pts,codec,step,expected_error,force,smoothed_force");
    for window in 0..windows {
        let target = match at {
            Some(at) => (at - 4.0).max(0.0),
            None => start + duration * window as f64 / windows as f64,
        };
        if window > 0 || at.is_some() {
            demux.seek(Duration::from_secs_f64(target), SeekMode::Keyframe)?;
        }
        let mut parser = Parser::new(&info)?;
        let mut slots = BTreeMap::new();
        let mut level = rpv_image::restore::level::State::default();
        let mut last_pts = None;
        let mut count = 0;
        let mut packets = 0;
        loop {
            let packet = demux.read_packet()?;
            if let Some(p) = &packet
                && p.stream != info.index
            {
                continue;
            }
            for e in parser.events(packet.as_ref())? {
                match e {
                    Event::Decode(slot, q) => {
                        slots.insert(slot, q);
                    }
                    Event::Free(slot) => {
                        slots.remove(&slot);
                    }
                    Event::Output(slot, pts) => {
                        if count == frames {
                            break;
                        }
                        let quantizer = slots.get(&slot).copied().flatten();
                        let dt = last_pts.map_or(0.0, |last: i64| {
                            (i128::from(pts) - i128::from(last)) as f64 * info.time_base.num as f64
                                / info.time_base.den as f64
                        });
                        let smoothed = level.update(count as u64, quantizer, dt);
                        last_pts = Some(pts);
                        match quantizer {
                            Some(q) => println!(
                                "{window},{target:.6},{pts},{:?},{:.9},{:.9},{:.9},{smoothed:.9}",
                                q.codec,
                                q.step,
                                rpv_image::restore::level::expected_error(q),
                                rpv_image::restore::level::force(Some(q))
                            ),
                            None => println!(
                                "{window},{target:.6},{pts},{:?},unknown,0,0,{smoothed:.9}",
                                info.codec
                            ),
                        }
                        count += 1;
                        if at.is_some_and(|at| {
                            pts as f64 * info.time_base.num as f64 / info.time_base.den as f64
                                >= at
                        }) {
                            return Ok(());
                        }
                    }
                }
            }
            packets += 1;
            if count == frames || packet.is_none() {
                break;
            }
            if packets > frames * 16 + 256 {
                return Err(rpv_core::Error::Invalid("sampling packet bound".into()));
            }
        }
        if count == 0 {
            return Err(rpv_core::Error::Invalid(
                "sampling window produced no pictures".into(),
            ));
        }
    }
    Ok(())
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let result = (|| {
        let path = args.get(1).ok_or_else(|| {
            rpv_core::Error::Invalid(
                "usage: rpv-compression-probe FILE [WINDOWS=9] [FRAMES=24]".into(),
            )
        })?;
        let number = |i, default| {
            args.get(i).map_or(Ok(default), |s: &String| {
                s.parse::<usize>()
                    .map_err(|e| rpv_core::Error::Invalid(e.to_string()))
            })
        };
        if args.get(2).map(String::as_str) == Some("--at") {
            let at: f64 = args
                .get(3)
                .and_then(|s| s.parse().ok())
                .filter(|a: &f64| a.is_finite() && *a >= 0.0)
                .ok_or_else(|| rpv_core::Error::Invalid("--at <seconds>".into()))?;
            // Four seconds of lead-in bound the loop to a few hundred pictures.
            return probe(Path::new(path), 1, 4096, Some(at));
        }
        let windows = number(2, 9)?;
        let frames = number(3, 24)?;
        if !(1..=64).contains(&windows) || !(1..=10000).contains(&frames) {
            return Err(rpv_core::Error::Invalid("sample bounds".into()));
        }
        probe(Path::new(path), windows, frames, None)
    })();
    if let Err(error) = result {
        eprintln!("{error:?}");
        std::process::exit(1);
    }
}
