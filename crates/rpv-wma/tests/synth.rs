//! The synthetic streams of `common/synth.rs`: LSP and VLC exponents, variable block lengths,
//! noise coding and bit reservoir packing, checked against FFmpeg and against themselves.
//!
//! Regenerate the committed `tests/data/synth-*.wav` with
//! `RPV_WMA_REGENERATE=1 cargo test -p rpv-wma --test synth regenerate -- --ignored`.

mod common;
#[path = "common/synth.rs"]
mod synth;
use common::*;
use rpv_wma::Decoder;
use synth::*;

/// Peak difference allowed against FFmpeg (see `oracle.rs`).
const TOLERANCE: f32 = 2e-6;

fn path(config: &Config) -> std::path::PathBuf {
    data(&format!("synth-{}.wav", config.name))
}

fn generate(config: &Config) -> Vec<u8> {
    let packed = superframes(config, None).unwrap();
    wav(config, packed.block_align, &packed.superframes)
}

fn decode_packets(
    info: &rpv_core::StreamInfo,
    coding: rpv_core::AudioCoding,
    packets: &[Vec<u8>],
) -> Vec<f32> {
    let mut decoder = Decoder::new(info, coding).unwrap();
    let mut out = Vec::new();
    for (index, packet) in packets.iter().enumerate() {
        out.extend(
            decoder
                .decode_packet(packet)
                .unwrap_or_else(|error| panic!("superframe {index}: {error}")),
        );
    }
    out.extend(decoder.drain());
    out
}

#[test]
#[ignore = "rewrites tests/data/synth-*.wav; set RPV_WMA_REGENERATE=1"]
fn regenerate() {
    assert!(std::env::var_os("RPV_WMA_REGENERATE").is_some());
    for config in CONFIGS {
        std::fs::write(path(config), generate(config)).unwrap();
    }
}

#[test]
fn committed_streams_are_what_the_writer_produces() {
    for config in CONFIGS {
        let committed = std::fs::read(path(config)).unwrap();
        assert!(committed == generate(config), "{}: regenerate", config.name);
    }
}

#[test]
fn synthetic_streams_match_live_ffmpeg_in_every_frame() {
    for config in CONFIGS {
        let file = path(config);
        let (info, coding, packets) = read_wav(&std::fs::read(&file).unwrap());
        let layout = rpv_wma::layout(&info, coding).unwrap();
        let native = decode_packets(&info, coding, &packets);
        let reference = ffmpeg(&file);
        let frame = (1 << layout.frame_len_bits) * layout.channels;
        let c = compare(&native, &reference, frame, config.name);
        eprintln!(
            "{}: {} superframes of {} bytes, {} samples, peak {:.3e}, rms {:.3e}, max |x| {:.3}",
            config.name,
            packets.len(),
            coding.block_align,
            c.samples,
            c.peak,
            c.rms,
            reference.iter().fold(0f32, |m, x| m.max(x.abs()))
        );
        assert!(native.len() > 10 * frame, "{}", config.name);
        assert!(
            native.iter().any(|x| x.abs() > 0.01),
            "{}: silent",
            config.name
        );
        for (index, peak) in c.frame_peaks.iter().enumerate() {
            assert!(*peak <= TOLERANCE, "{} frame {index}: {peak}", config.name);
        }
    }
}

#[test]
fn synthetic_streams_cover_every_syntax_element() {
    let stats: Vec<(Config, Stats)> = CONFIGS
        .iter()
        .map(|config| (*config, superframes(config, None).unwrap().stats))
        .collect();
    for (config, stats) in &stats {
        eprintln!("{}: {stats:?}", config.name);
    }
    let any = |test: &dyn Fn(&Config, &Stats) -> bool| stats.iter().any(|(c, s)| test(c, s));
    let layout = |c: &Config| c.layout();
    // LSP and VLC exponents, both with variable blocks of every size and reused exponents.
    for lsp in [true, false] {
        assert!(any(&|c, s| layout(c).use_exp_vlc != lsp
            && s.block_sizes
                .iter()
                .take(layout(c).nb_block_sizes)
                .all(|&n| n > 0)
            && layout(c).nb_block_sizes == 5
            && s.reused_exponents > 0));
    }
    assert!(any(&|c, s| layout(c).use_noise_coding
        && s.noise_bands > 100
        && c.channels == 2));
    assert!(any(&|c, _| !layout(c).use_noise_coding));
    assert!(any(&|_, s| s.ms_blocks > 0
        && s.uncoded_channels > 0
        && s.escapes > 0));
    assert!(any(&|_, s| s.gain_escapes > 3));
    // The reservoir: several frames per superframe, frames crossing boundaries, and frames
    // both with and without explicit block length codes.
    assert!(any(&|c, s| layout(c).use_bit_reservoir
        && layout(c).use_variable_block_len
        && s.crossing_frames > 5
        && s.max_frames_per_superframe >= 3
        && s.explicit_frames > 1
        && s.explicit_frames < c.frames));
    assert!(any(&|c, _| layout(c).use_bit_reservoir && c.version == 1));
    // Version 1 stereo byte alignment, and the ignored variable block flag of flags 0xd.
    assert!(any(&|c, s| c.version == 1
        && c.channels == 2
        && s.block_sizes[1] > 0));
    assert!(any(
        &|c, _| c.flags == 0x0d && !layout(c).use_variable_block_len
    ));
}

/// A frame may span whole superframes. FFmpeg mis-sizes that case (it adds the payload to
/// its saved length in bits instead of bytes, then decodes garbage or fails), so the check is
/// against the same frames packed without spanning: the samples must be identical.
#[test]
fn frames_spanning_superframes_decode_like_the_regular_packing() {
    let (mut checked, mut flat_checked) = (0, 0);
    for config in CONFIGS.iter().filter(|c| c.layout().use_bit_reservoir) {
        let regular = superframes(config, None).unwrap();
        let info = config.info();
        let coding = |block_align: usize| rpv_core::AudioCoding {
            block_align: block_align as u32,
            bit_rate: config.bit_rate,
            ..rpv_core::AudioCoding::default()
        };
        let expected = decode_packets(&info, coding(regular.block_align), &regular.superframes);
        let spanning = (24..regular.block_align / 2)
            .filter_map(|block_align| superframes(config, Some(block_align)))
            .find(|packed| packed.stats.continuation_superframes > 2)
            .unwrap_or_else(|| panic!("{}: no spanning packing", config.name));
        let actual = decode_packets(&info, coding(spanning.block_align), &spanning.superframes);
        assert!(actual == expected, "{}", config.name);
        // Without the reservoir every frame is its own superframe: same samples again
        // (flags 0xd would also switch variable blocks off).
        let mut flat = *config;
        flat.flags &= !2;
        if flat.flags != 0x0d {
            let packed = superframes(&flat, None).unwrap();
            let actual = decode_packets(
                &flat.info(),
                coding(packed.block_align),
                &packed.superframes,
            );
            assert!(actual == expected, "{} without reservoir", config.name);
            flat_checked += 1;
        }
        checked += 1;
    }
    assert!(checked >= 4 && flat_checked >= 2);
}
