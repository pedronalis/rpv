//! Native decoder against FFmpeg framemd5 on the pinned H.264 corpus.
//! Each file reports exact equality, a separately classified scope exclusion,
//! or a failure. The supported scope is progressive 4:2:0/4:2:2/4:4:4 at 8/10
//! bits with CAVLC/CABAC, 4x4/8x8 transforms and High 4:4:4 Predictive
//! transform bypass. Every in-scope failure rejects the run; the complete
//! sweep must retain at least 111 exact vectors.

mod common;

use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, Error, StreamKind, VideoDecoder};
use rpv_h264sw::Decoder;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The verdicts of the sweep.
#[derive(Debug)]
enum Verdict {
    /// `(frame count)`.
    Igual(usize),
    /// `(Unsupported reason)`.
    Fora(String),
    /// `(first differing frame, PSNR over the differing prefix, note)`.
    Diferente(usize, f64, String),
}

fn md5(data: &[u8]) -> String {
    rpv_bridge::md5(data)
}

/// Packed planar bytes of one frame: Y, Cb, Cr, no padding, the exact
/// byte sequence `framemd5` hashes. Above 8 bit each sample is two
/// little-endian bytes in the source sampling format.
fn packed(frame: &rpv_core::VideoFrame) -> Vec<u8> {
    let mut out = Vec::new();
    for plane in &frame.planes {
        debug_assert_eq!(plane.data.len() % plane.stride, 0);
        for row in 0..plane.data.len() / plane.stride {
            let at = row * plane.stride;
            out.extend_from_slice(&plane.data[at..at + plane.stride]);
        }
    }
    out
}

/// Decodes `path` with the software decoder, one packed frame per entry.
fn decode(path: &Path) -> Result<Vec<Vec<u8>>, Error> {
    let mut demux = BridgeDemuxer::open(path)?;
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .cloned()
        .ok_or_else(|| Error::Invalid("no video stream".into()))?;
    let mut dec = Decoder::new(&info)?;
    // RPV_CONFORMANCE_THREADS repeats the sweep with frame threads.
    if let Some(threads) = std::env::var("RPV_CONFORMANCE_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        dec.set_threads(threads)?;
    }
    let mut frames = Vec::new();
    while let Some(mut pkt) = demux.read_packet()? {
        if pkt.stream != info.index {
            continue;
        }
        // The bitstream decides everything here; timestamps only order events.
        pkt.pts = Some(frames.len() as i64);
        dec.send(&pkt).map_err(|e| match e {
            Error::Unsupported(_) => e,
            other => Error::Invalid(format!("after {} output frames: {other:?}", frames.len())),
        })?;
        while let Some(frame) = dec.receive()? {
            frames.push(packed(&frame));
        }
    }
    dec.finish()?;
    while let Some(frame) = dec.receive()? {
        frames.push(packed(&frame));
    }
    Ok(frames)
}

/// Keep hash and diagnostic oracles on the same explicitly selected executable.
fn ffmpeg_command() -> Command {
    Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "/usr/bin/ffmpeg".into()))
}

/// The FFmpeg oracle: `(size, md5)` of every output frame, decoded to
/// the pixel format that matches the software decoder's output.
fn framemd5(path: &Path, pix_fmt: &str) -> Vec<(u64, String)> {
    let output = ffmpeg_command()
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-f", "framemd5", "-pix_fmt"])
        .arg(pix_fmt)
        .arg("-")
        .output()
        .unwrap_or_else(|e| panic!("{}: ffmpeg: {e}", path.display()));
    assert!(
        output.status.success(),
        "{}: ffmpeg framemd5: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let fields: Vec<&str> = l.split(',').map(str::trim).collect();
            (fields[4].parse().unwrap(), fields[5].to_string())
        })
        .collect()
}

/// The pixel format matching an SPS: native sampling and depth.
fn pix_fmt_of(sps: &rpv_h264::syntax::Sps) -> String {
    let base = match sps.chroma {
        0 => "gray",
        1 => "yuv420p",
        2 => "yuv422p",
        3 => "yuv444p",
        _ => unreachable!(),
    };
    if sps.depth_luma == 8 {
        base.into()
    } else {
        format!("{base}{}le", sps.depth_luma)
    }
}

/// Byte ranges of an Annex B stream that change output format (sampling,
/// depth or size) at an access unit, with the pixel format of each. One
/// FFmpeg invocation converts every frame to one pixel format, so a
/// stream that changes format is hashed per segment, each in its own
/// native format. A new format starts at the first NAL unit after the last
/// slice of the previous picture.
fn format_segments(data: &[u8]) -> Vec<(std::ops::Range<usize>, String)> {
    let Ok(nals) = rpv_core::bits::nal_units(data, 0) else {
        return Vec::new();
    };
    let mut sps = std::collections::BTreeMap::new();
    let mut pps = std::collections::BTreeMap::new();
    // (start byte, (chroma, depth, width, height), pixel format) per segment.
    type Format = (u32, u8, u32, u32);
    let mut segments: Vec<(usize, Format, String)> = Vec::new();
    let mut au_start = Some(0);
    for nal in nals {
        let offset = nal.as_ptr() as usize - data.as_ptr() as usize;
        let mut start = offset.saturating_sub(3);
        while start > 0 && data[start - 1] == 0 {
            start -= 1;
        }
        match nal.first().copied().unwrap_or(0) & 31 {
            1 | 5 => {
                let picture = (|| {
                    let pid = rpv_h264::syntax::slice_pps_id(nal).ok()?;
                    let p: &rpv_h264::syntax::Pps = pps.get(&pid)?;
                    let s: &rpv_h264::syntax::Sps = sps.get(&p.sps_id)?;
                    let slice = rpv_h264::syntax::parse_slice(nal, s, p).ok()?;
                    Some((slice.first_mb, s.clone()))
                })();
                if let Some((0, s)) = picture {
                    let key = (s.chroma, s.depth_luma, s.width, s.height);
                    if segments.last().is_none_or(|last| last.1 != key) {
                        let at = if segments.is_empty() {
                            0
                        } else {
                            au_start.unwrap_or(start)
                        };
                        segments.push((at, key, pix_fmt_of(&s)));
                    }
                }
                au_start = None;
            }
            7 => {
                au_start.get_or_insert(start);
                if let Ok(s) = rpv_h264::syntax::parse_sps(nal) {
                    sps.insert(s.id, s);
                }
            }
            8 => {
                au_start.get_or_insert(start);
                if let Ok((_, sid)) = rpv_h264::syntax::pps_ids(nal)
                    && let Some(s) = sps.get(&sid)
                    && let Ok(p) = rpv_h264::syntax::parse_pps(nal, s)
                {
                    pps.insert(p.id, p);
                }
            }
            _ => {
                au_start.get_or_insert(start);
            }
        }
    }
    let ends: Vec<usize> = segments
        .iter()
        .skip(1)
        .map(|s| s.0)
        .chain([data.len()])
        .collect();
    segments
        .into_iter()
        .zip(ends)
        .map(|((start, _, pix), end)| (start..end, pix))
        .collect()
}

/// The FFmpeg oracle of a whole vector: one framemd5 run, or one per
/// format segment of an Annex B stream that changes format.
fn oracle_frames(path: &Path, pix: &str) -> Vec<(u64, String)> {
    let data = std::fs::read(path).unwrap();
    let segments = format_segments(&data);
    if segments.len() < 2 {
        return framemd5(path, pix);
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("h264-format-segments");
    std::fs::create_dir_all(&dir).unwrap();
    let mut out = Vec::new();
    for (index, (range, pix)) in segments.into_iter().enumerate() {
        let part = dir.join(format!("{}.{index}.h264", name(path)));
        std::fs::write(&part, &data[range]).unwrap();
        out.extend(framemd5(&part, &pix));
    }
    out
}

/// PSNR (dB) of the software decode against the FFmpeg decode over the
/// `first` output frames, comparing sample by sample in packed yuv420p.
fn prefix_psnr(path: &Path, own: &[Vec<u8>], first: usize, pix: &str) -> f64 {
    let output = ffmpeg_command()
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-frames:v", &first.to_string()])
        .args(["-f", "rawvideo", "-pix_fmt"])
        .arg(pix)
        .arg("-")
        .output()
        .unwrap_or_else(|e| panic!("{}: ffmpeg rawvideo: {e}", path.display()));
    if !output.status.success() {
        return 0.0;
    }
    let want = output.stdout;
    let got: Vec<u8> = own.iter().take(first).flatten().copied().collect();
    if want.len() != got.len() || want.is_empty() {
        return 0.0;
    }
    let mse = want
        .iter()
        .zip(&got)
        .map(|(a, b)| {
            let d = i32::from(a.abs_diff(*b));
            (d * d) as f64
        })
        .sum::<f64>()
        / want.len() as f64;
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }
}

/// Preserve native sampling and depth; never resample 4:2:2 to make an oracle.
fn oracle_pix_fmt(path: &Path) -> String {
    let Ok(data) = std::fs::read(path) else {
        return "yuv420p".into();
    };
    let Ok(nals) = rpv_core::bits::nal_units(&data, 0) else {
        return "yuv420p".into();
    };
    for nal in nals {
        if nal.first().copied().unwrap_or(0) & 31 == 7
            && let Ok(sps) = rpv_h264::syntax::parse_sps(nal)
        {
            return pix_fmt_of(&sps);
        }
    }
    "yuv420p".into()
}

/// Classifies one conformance vector against the oracle.
fn verdict(path: &Path) -> Verdict {
    let own = match decode(path) {
        Ok(frames) => frames,
        Err(Error::Unsupported(reason)) => return Verdict::Fora(reason),
        Err(e) => return Verdict::Diferente(0, 0.0, format!("decode error: {e:?}")),
    };
    let pix = oracle_pix_fmt(path);
    let oracle = oracle_frames(path, &pix);
    if own.len() != oracle.len() {
        let first = own.len().min(oracle.len());
        let psnr = prefix_psnr(path, &own, first, &pix);
        return Verdict::Diferente(
            first,
            psnr,
            format!("frame count {} vs {}", own.len(), oracle.len()),
        );
    }
    for (index, (frame, (_, want))) in own.iter().zip(&oracle).enumerate() {
        if md5(frame) != *want {
            let psnr = prefix_psnr(path, &own, index + 1, &pix);
            return Verdict::Diferente(index, psnr, String::new());
        }
    }
    Verdict::Igual(own.len())
}

fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// The profile, chroma format and bit depth of the vector's SPS, as the
/// task 43 proof table lists per file.
fn profile(path: &Path) -> String {
    let Ok(data) = std::fs::read(path) else {
        return "?".into();
    };
    let Ok(nals) = rpv_core::bits::nal_units(&data, 0) else {
        return "?".into();
    };
    for nal in nals {
        if nal.first().copied().unwrap_or(0) & 31 == 7
            && let Ok(sps) = rpv_h264::syntax::parse_sps(nal)
        {
            return format!(
                "profile {} chroma {} depth {}",
                sps.profile, sps.chroma, sps.depth_luma
            );
        }
    }
    "?".into()
}

/// The NAL units of a vector: the Annex B file itself, or for a container
/// (the XAVC MXF sample) the parameter sets and packets of its video
/// stream as the bridge demuxer reads them.
fn vector_nals(path: &Path) -> Option<Vec<Vec<u8>>> {
    let data = std::fs::read(path).ok()?;
    if let Ok(nals) = rpv_core::bits::nal_units(&data, 0) {
        return Some(nals.into_iter().map(<[u8]>::to_vec).collect());
    }
    let mut demux = BridgeDemuxer::open(path).ok()?;
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)?
        .clone();
    let mut nals: Vec<Vec<u8>> = Vec::new();
    let extradata = &info.extradata;
    let length_size = if extradata.first() == Some(&1) {
        // avcC: SPS and PPS arrays with 16-bit lengths.
        let mut at = 6;
        let take = |count: usize, at: &mut usize, nals: &mut Vec<Vec<u8>>| -> Option<()> {
            for _ in 0..count {
                let n = usize::from(u16::from_be_bytes(
                    extradata.get(*at..*at + 2)?.try_into().ok()?,
                ));
                nals.push(extradata.get(*at + 2..*at + 2 + n)?.to_vec());
                *at += 2 + n;
            }
            Some(())
        };
        take(usize::from(*extradata.get(5)? & 31), &mut at, &mut nals)?;
        let count = usize::from(*extradata.get(at)?);
        at += 1;
        take(count, &mut at, &mut nals)?;
        usize::from(extradata.get(4)? & 3) + 1
    } else {
        if !extradata.is_empty() {
            nals.extend(
                rpv_core::bits::nal_units(extradata, 0)
                    .ok()?
                    .into_iter()
                    .map(<[u8]>::to_vec),
            );
        }
        0
    };
    while let Ok(Some(pkt)) = demux.read_packet() {
        if pkt.stream == info.index {
            nals.extend(
                rpv_core::bits::nal_units(&pkt.data, length_size)
                    .ok()?
                    .into_iter()
                    .map(<[u8]>::to_vec),
            );
        }
    }
    Some(nals)
}

/// Whether the task declares one elementary stream inside the supported
/// scope: CAVLC or CABAC, progressive 4:2:0/4:2:2/4:4:4, 8/10 bit, 4x4/8x8
/// transforms or High 4:4:4 Predictive transform bypass without a positive
/// chroma QP offset, no FMO and no
/// SP/SI slices. This is decided from the vector's own parameter
/// sets and slice headers, independently of what the decoder accepts, so a
/// parse failure in an unsupported stream cannot count against the proof.
/// `None` when the scope cannot be determined (the sweep then stays strict
/// and treats any divergence as a failure).
fn declared_supported(path: &Path) -> Option<bool> {
    let nals = vector_nals(path)?;
    let nals = nals.iter().map(Vec::as_slice);
    let mut sps = std::collections::BTreeMap::new();
    let mut pps = std::collections::BTreeMap::new();
    let mut saw_slice = false;
    for nal in nals {
        match nal.first().copied().unwrap_or(0) & 31 {
            7 => {
                let s = rpv_h264::syntax::parse_sps(nal).ok()?;
                if !matches!(s.chroma, 1..=3)
                    || s.separate_plane
                    || s.qp_bypass && s.profile != 244
                    || !matches!(s.depth_luma, 8 | 10)
                    || s.depth_luma != s.depth_chroma
                    || !s.frame_only
                    || s.mbaff
                {
                    return Some(false);
                }
                sps.insert(s.id, s);
            }
            8 => {
                let (_, sid) = rpv_h264::syntax::pps_ids(nal).ok()?;
                let s = sps.get(&sid)?;
                let p = rpv_h264::syntax::parse_pps(nal, s).ok()?;
                if p.groups > 1 || s.qp_bypass && (p.chroma_qp > 0 || p.second_chroma_qp > 0) {
                    return Some(false);
                }
                pps.insert(p.id, p);
            }
            1 | 5 => {
                saw_slice = true;
                let pid = rpv_h264::syntax::slice_pps_id(nal).ok()?;
                let p = pps.get(&pid)?;
                let s = sps.get(&p.sps_id)?;
                let slice = rpv_h264::syntax::parse_slice(nal, s, p).ok()?;
                if matches!(slice.kind % 5, 3 | 4) {
                    return Some(false);
                }
            }
            2..=4 | 14 | 15 | 20 | 21 => return Some(false),
            _ => {}
        }
    }
    saw_slice.then_some(true)
}

#[test]
fn declared_scope_covers_422_and_444_before_native_decode() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    for pix in ["yuv422p", "yuv422p10le", "yuv444p", "yuv444p10le"] {
        for entropy in ["cavlc", "cabac"] {
            let name = format!("{pix}-{entropy}.h264");
            assert_eq!(declared_supported(&data.join(&name)), Some(true), "{name}");
        }
    }
}

#[test]
fn oracle_preserves_422_sampling_and_depth() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    assert_eq!(oracle_pix_fmt(&data.join("yuv422p-cabac.h264")), "yuv422p");
    assert_eq!(
        oracle_pix_fmt(&data.join("yuv422p10le-cavlc.h264")),
        "yuv422p10le"
    );
}

/// Runs the verdict over `paths`, printing one table line per vector; the
/// sweep is the proof table. It reprova: an absent vector or a read error
/// fails the test, and `diferente != 0` is asserted over the vectors the
/// task declares supported only, with the count of `igual` kept at the
/// floor this task proved bit exact.
fn sweep(paths: &[PathBuf], full: bool) {
    assert!(!paths.is_empty(), "empty conformance selection");
    let (mut equal, mut outside, mut different) = (0, 0, 0);
    for path in paths {
        assert!(
            path.exists(),
            "conformance vector missing from the checkout: {}",
            path.display()
        );
        // The declared scope comes from the vector itself, before decoding.
        let in_scope = declared_supported(path);
        match verdict(path) {
            Verdict::Igual(n) => {
                equal += 1;
                println!(
                    "igual      {:>32} {n:>3} frames  [{}]",
                    name(path),
                    profile(path)
                );
            }
            Verdict::Fora(reason) => {
                if in_scope != Some(false) {
                    // The decoder refused a vector inside the declared scope.
                    different += 1;
                    println!(
                        "diferente  {:>32} refused in-scope vector: {reason}",
                        name(path)
                    );
                } else {
                    outside += 1;
                    println!("fora       {:>32} {reason}", name(path));
                }
            }
            Verdict::Diferente(first, psnr, note) => {
                if in_scope == Some(false) {
                    // Out of the declared scope: reported, never fatal.
                    outside += 1;
                    println!(
                        "fora       {:>32} (diverging, out of scope) first={first} psnr={psnr:.2} {note}",
                        name(path)
                    );
                } else {
                    different += 1;
                    println!(
                        "diferente  {:>32} first={first} psnr={psnr:.2} {note}",
                        name(path)
                    );
                }
            }
        }
    }
    println!(
        "total {} vectors: igual={equal} fora={outside} diferente={different}",
        paths.len()
    );
    // Divergence inside the declared scope always reprova.
    assert_eq!(different, 0, "supported vectors diverging from the oracle");
    // Floor: every vector of the declared scope proven bit exact so far
    // stays equal to the oracle: the 9 of task 40, the 3 P of task 41
    // round 3, the 36 more of task 411 round 2, the 3 of task 412
    // (CVBS3, CVSE3, CVSEFDFT3 via the list-wise sub reference indices)
    // and HCMP1_HHI_A closed by the list 1 identical-lists switch of
    // task 413 (the trailing B frames reference the second past picture
    // through list 1) — 52 CAVLC vectors — plus the 24 CABAC vectors of
    // task 42 rounds 3 and 5 (from CABA1_SVA_B through CAWP5_TOSHIBA_E,
    // camp_mot_frm0_full and src19td.IBP included) and the three I_PCM
    // vectors of task 421 (CAPCM1_Sand_E, CAPCMNL1_Sand_E, CAPM3_Sony_D)
    // whose sample bytes started at the wrong aligned byte after the
    // pcm_alignment_zero_bits.
    // Only the full sweep proves the floor; a filtered run checks vectors.
    // Task 4.H4 adds the FATE samples lossless.h264 (High 4:4:4 Predictive
    // 4:2:0 transform bypass, x264 core 68) and
    // reinit-small_420_8-to-large_444_10.h264 (4:2:0 8 bit, then 4:4:4
    // 10 bit CABAC from x264 core 129): 111.
    if full {
        assert!(equal >= 111, "too few vectors equal to the oracle");
    }
}

#[test]
#[ignore = "every conformance H.264 vector classified against the framemd5 oracle"]
fn conformance_sweep() {
    let mut paths = common::h264_paths();
    paths.sort();
    let mut full = true;
    if let Ok(filter) = std::env::var("RPV_CONFORMANCE_FILTER") {
        paths.retain(|p| p.to_string_lossy().contains(&filter));
        full = false;
    }
    sweep(&paths, full);
}
