//! Native Matroska delivery through track switches, buffering and seeks.
use rpv::{controls::Position, playback::Playback};
use rpv_core::Codec;
use std::path::PathBuf;
fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subtitles.mkv")
}
#[test]
fn every_subtitle_track_survives_seeking_past_its_original_packet() {
    let path = fixture();
    let mut media = Playback::open(&path).unwrap();
    media.audio.pause(true);
    let tracks: Vec<_> = media
        .demux
        .streams()
        .iter()
        .filter(|s| {
            matches!(
                s.codec,
                Codec::Ass | Codec::Pgs | Codec::VobSub | Codec::DvbSub | Codec::WebVtt
            )
        })
        .map(|s| (s.index, s.codec.clone()))
        .collect();
    assert_eq!(tracks.len(), 5);
    for (index, codec) in tracks {
        media
            .restore(&Position {
                path: path.clone(),
                seconds: 13.0,
                audio_idx: -1,
                sub_idx: index as i32,
            })
            .unwrap();

        assert!(
            media
                .subtitle_cues()
                .iter()
                .any(|c| c.start <= 13.0 && 13.0 < c.end),
            "{codec:?}: active subtitle was lost because its packet precedes the video keyframe"
        );
        if matches!(codec, Codec::Pgs | Codec::VobSub | Codec::DvbSub) {
            assert!(
                media
                    .subtitle_cues()
                    .iter()
                    .filter(|c| c.start <= 13.0 && 13.0 < c.end)
                    .any(
                        |c| c.bitmap.as_ref().is_some_and(|b| b.images.iter().any(|i| i
                            .bytes
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|p| p[3] > 0)))
                    ),
                "{codec:?}: active bitmap is empty or transparent"
            );
        }
        assert!(
            media.subtitle_cues().len() <= 3,
            "{codec:?}: seeking duplicated cues"
        );
    }
}
#[test]
fn matroska_font_attachment_is_selected_without_a_system_font() {
    let mut media = Playback::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    let fonts = rpv_assrender::FontSelector::new(media.demux.attachments(), &[]);
    let face = fonts.select("Liberation Sans", 400, false, 'A').unwrap();
    assert_eq!(
        face.attachment.as_deref(),
        Some("LiberationSans-Regular.ttf")
    );
}
#[test]
fn seeking_past_a_clear_does_not_resurrect_a_pgs_image() {
    let path = fixture();
    let mut media = Playback::open(&path).unwrap();
    media.audio.pause(true);
    let index = media
        .demux
        .streams()
        .iter()
        .find(|s| s.codec == Codec::Pgs)
        .unwrap()
        .index;
    media
        .restore(&Position {
            path: path.clone(),
            seconds: 1.0,
            audio_idx: -1,
            sub_idx: index as i32,
        })
        .unwrap();
    assert!(
        media
            .subtitle_cues()
            .iter()
            .any(|c| c.bitmap.as_ref().is_some_and(|b| !b.images.is_empty()))
    );
    media.seek(11.0).unwrap();
    assert!(
        media
            .subtitle_cues()
            .iter()
            .filter(|c| c.start <= 11.0 && 11.0 < c.end)
            .all(|c| c.bitmap.as_ref().is_none_or(|b| b.images.is_empty())),
        "the clear at 9s must be reconstructed before seeking to 11s"
    );
}
#[test]
fn pgs_palette_only_update_after_seek_keeps_its_prior_objects() {
    let path = fixture();
    let mut media = Playback::open(&path).unwrap();
    media.audio.pause(true);
    let index = media
        .demux
        .streams()
        .iter()
        .find(|s| s.codec == Codec::Pgs)
        .unwrap()
        .index;
    media
        .restore(&Position {
            path,
            seconds: 13.0,
            audio_idx: -1,
            sub_idx: index as i32,
        })
        .unwrap();
    media.advance(21.0).unwrap();
    let cue = media
        .subtitle_cues()
        .iter()
        .filter(|c| c.start <= 21.0 && 21.0 < c.end)
        .max_by(|a, b| a.start.total_cmp(&b.start))
        .unwrap();
    let image = &cue.bitmap.as_ref().unwrap().images[0];
    assert_eq!(
        &image.bytes[..4],
        &[1, 0, 255, 255],
        "the palette-only update lost the object from 12s"
    );
}

#[test]
fn switching_every_track_while_buffered_rebuilds_active_cues_and_changes_generation() {
    let path = fixture();
    let mut media = Playback::open(&path).unwrap();
    media.audio.pause(true);
    media
        .restore(&Position {
            path,
            seconds: 13.0,
            audio_idx: -1,
            sub_idx: 1,
        })
        .unwrap();
    media.start_buffering().unwrap();
    for expected in [Some(2), Some(3), Some(4), Some(5), None, Some(1)] {
        let old = media.subtitle_revision().0;
        media.cycle_subtitle().unwrap();
        assert_ne!(media.subtitle_revision().0, old);
        assert_eq!(media.subtitle_index, expected);
        // The change returns at once: the old track's lines are gone, the new ones come
        // when it lands.
        assert!(media.subtitle_cues().is_empty());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while media.seeking().is_some() || media.subtitle_switching() {
            assert!(
                std::time::Instant::now() < deadline,
                "the change never landed"
            );
            media.advance(13.0).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if expected.is_some() {
            assert!(
                media
                    .subtitle_cues()
                    .iter()
                    .any(|c| c.start <= 13.0 && 13.0 < c.end)
            );
        } else {
            assert!(media.subtitle_cues().is_empty());
        }
    }
}

#[test]
fn seek_preserves_a_future_cue_stored_before_the_video_seek_cluster() {
    let mut bytes = std::fs::read(fixture()).unwrap();
    let signature = [0x82, 0, 0, 0, b'0', b',', b'0', b','];
    let at = bytes
        .windows(signature.len())
        .position(|w| w == signature)
        .unwrap();
    bytes[at + 1..at + 3].copy_from_slice(&14_000i16.to_be_bytes());
    let path = std::env::temp_dir().join(format!("rpv-future-subtitle-{}.mkv", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let mut media = Playback::open(&path).unwrap();
    media.audio.pause(true);
    media
        .restore(&Position {
            path: path.clone(),
            seconds: 13.0,
            audio_idx: -1,
            sub_idx: 1,
        })
        .unwrap();
    media.advance(14.5).unwrap();
    assert!(
        media
            .subtitle_cues()
            .iter()
            .any(|c| c.start == 14.0 && c.plain_text().contains("Legenda")),
        "the future cue was before the physical video seek point"
    );
    std::fs::remove_file(path).unwrap();
}
