//! Opt-in streaming PCM proof; never opens a window, audio device or Vulkan.
use super::*;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

struct Oracle(Child);
impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "CPU whole-file oracle: set RPV_AUDIO_FILE and optional RPV_AUDIO_ORDINAL; use release, system FFmpeg"]
fn whole_file_pcm_matches_ffmpeg() {
    let path = PathBuf::from(std::env::var_os("RPV_AUDIO_FILE").expect("RPV_AUDIO_FILE"));
    let ordinal: usize = std::env::var("RPV_AUDIO_ORDINAL")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    let mut source = crate::playback_source::open(&path).unwrap();
    assert_eq!(
        source.backend, "native",
        "container escaped the native proof"
    );
    let stream = source
        .demux
        .streams()
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .nth(ordinal)
        .expect("audio ordinal")
        .clone();
    let mut decoder = Decoder::from_demux(&stream, source.demux.as_ref(), true).unwrap();
    assert_eq!(decoder.backend(), "native");
    let mut cmd = Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| {
        if cfg!(windows) {
            "ffmpeg".into()
        } else {
            "/usr/bin/ffmpeg".into()
        }
    }));
    cmd.args(["-nostdin", "-v", "error", "-threads", "1"]);
    if stream.codec == Codec::Opus {
        cmd.args(["-c:a", "opus"]);
    }
    // FFmpeg's own Speex decoder, not libspeex.
    if rpv_speex::is_speex(&stream.codec) {
        cmd.args(["-c:a", "speex"]);
    }
    cmd.arg("-i").arg(&path).args([
        "-map",
        &format!("0:a:{ordinal}"),
        "-ac",
        "2",
        "-f",
        "f32le",
        "-",
    ]);
    let mut oracle = Oracle(
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut pipe = oracle.0.stdout.take().unwrap();
    let mut count = 0u64;
    let mut peak = 0f32;
    let (mut squared, mut energy) = (0f64, 0f64);
    let mut lsb = 0i32;
    let (mut first_pts, mut last_pts) = (None, None);
    let mut audit = |decoder: &mut Decoder| {
        while let Some(frame) = decoder.receive().unwrap() {
            assert_eq!(frame.channels, 2);
            assert!(frame.sample_rate > 0);
            assert!(last_pts.is_none_or(|previous| frame.pts >= previous));
            first_pts.get_or_insert(frame.pts);
            last_pts = Some(frame.pts);
            let mut bytes = vec![0; frame.samples.len() * 4];
            pipe.read_exact(&mut bytes)
                .expect("native output exceeds FFmpeg length");
            for (actual, raw) in frame.samples.iter().zip(bytes.as_chunks::<4>().0) {
                let reference = f32::from_le_bytes(*raw);
                assert!(actual.is_finite() && reference.is_finite());
                let delta = actual - reference;
                peak = peak.max(delta.abs());
                squared += f64::from(delta).powi(2);
                energy += f64::from(reference).powi(2);
                lsb = lsb.max(
                    ((actual * 32768.).round() as i32 - (reference * 32768.).round() as i32).abs(),
                );
                count += 1;
            }
        }
    };
    let mut rejected = 0usize;
    while let Some(packet) = source.demux.read_packet().unwrap() {
        if packet.stream != stream.index {
            continue;
        }
        // Like the player (recover_decode) and FFmpeg, a corrupt packet is skipped.
        match decoder.send(&packet, source.demux.packet_discard_padding()) {
            Err(Error::Invalid(_)) => rejected += 1,
            result => result.unwrap(),
        }
        assert_eq!(
            decoder.backend(),
            "native",
            "unsupported native variant in proof"
        );
        audit(&mut decoder);
    }
    decoder.finish().unwrap();
    audit(&mut decoder);
    assert_eq!(
        pipe.read(&mut [0u8; 1]).unwrap(),
        0,
        "native output is shorter than FFmpeg after {count} samples ({rejected} rejected packets)"
    );
    assert!(oracle.0.wait().unwrap().success());
    assert!(count > 0);
    let rms = (squared / count as f64).sqrt();
    let relative = (squared / energy.max(1e-30)).sqrt();
    eprintln!(
        "file={} ordinal={ordinal} codec={:?} demux={} backend={} samples={count} first_pts={first_pts:?} last_pts={last_pts:?} peak={peak:.9} rms={rms:.9} relative={relative:.9} lsb16={lsb} rejected={rejected}",
        path.display(),
        stream.codec,
        source.backend,
        decoder.backend()
    );
    let limit = match stream.codec {
        Codec::Aac => 2e-5,
        Codec::Ac3 => 3e-5,
        Codec::Mp3 => 1. / 32768. + 1e-7,
        Codec::Mp2 => 1e-4,
        Codec::Opus => 0.02,
        // WMA v1/v2 measured at most 3.6e-7 against FFmpeg, WMA Pro 2.1e-7 (rpv-wma
        // oracles).
        Codec::Other(ref name) if name == "wmav1" || name == "wmav2" || name == "wmapro" => 2e-6,
        // WMA Lossless is bit exact with FFmpeg (rpv-wma lossless oracle).
        Codec::Other(ref name) if name == "wmalossless" => 1e-7,
        // WMA Voice's postfilter rounds its FFTs differently from FFmpeg: at most 3.7e-3 on
        // the public samples (rpv-wma voice oracle, which allows 5e-3).
        Codec::Other(ref name) if name == "wmavoice" => 5e-3,
        // AMR speech is bit exact with FFmpeg (rpv-amr oracle). Streams with SID frames
        // differ by design: FFmpeg drops them, the native decoder plays comfort noise.
        Codec::Other(ref name) if name == "amr_nb" || name == "amr_wb" => 1e-6,
        // Speex is bit exact with FFmpeg (rpv-speex oracle).
        Codec::Other(ref name) if name == "speex" => 1e-6,
        _ => 2e-6,
    };
    assert!(peak <= limit, "PCM peak {peak} exceeds {limit}");
    if stream.codec == Codec::Mp2 {
        assert!(rms < 2e-5 && lsb <= 1);
    }
    if stream.codec == Codec::Opus {
        assert!(rms < 1e-4 && relative < 1e-3);
    }
}
