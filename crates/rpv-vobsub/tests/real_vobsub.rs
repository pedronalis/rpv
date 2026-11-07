//! Real `.idx`/`.sub` pairs from `/media/SSD`, compared with FFmpeg.
//!
//! The files are only read. Each pair is decoded stream by stream and every
//! visible subtitle is compared by PTS, display times, rectangle geometry and
//! the FNV-1a hash of its RGBA bytes.

mod common;

use rpv_vobsub::Idx;
use std::{fs, path::Path};

const PAIRS: [(&str, &str); 3] = [
    (
        "/media/SSD/Filmes/Prince.of.Darkness.1987.REMASTERED.1080p.BluRay.X264-AMIABLE[rarbg]/Subs/Prince.of.Darkness.1987.REMASTERED.1080p.BluRay.X264-AMIABLE.idx",
        "/media/SSD/Filmes/Prince.of.Darkness.1987.REMASTERED.1080p.BluRay.X264-AMIABLE[rarbg]/Subs/Prince.of.Darkness.1987.REMASTERED.1080p.BluRay.X264-AMIABLE.sub",
    ),
    (
        "/media/SSD/Filmes/Hellboy.2004.Versao.do.Diretor.1080p.BluRay.x264-HighCode.DUAL-FG4LL4RD0/Hellboy.2004.Versao.do.Diretor.1080p.BluRay.x264-HighCode.DUAL-FG4LL4RD0.idx",
        "/media/SSD/Filmes/Hellboy.2004.Versao.do.Diretor.1080p.BluRay.x264-HighCode.DUAL-FG4LL4RD0/Hellboy.2004.Versao.do.Diretor.1080p.BluRay.x264-HighCode.DUAL-FG4LL4RD0.sub",
    ),
    (
        "/media/SSD/Filmes/Lee_Chang-dong/Secret Sunshine (2007)/Secret.Sunshine.2007.1080p.BluRay.x264-SADPANDA[rarbg]/Subs/Secret.Sunshine.2007.1080p.BluRay.x264-SADPANDA.idx",
        "/media/SSD/Filmes/Lee_Chang-dong/Secret Sunshine (2007)/Secret.Sunshine.2007.1080p.BluRay.x264-SADPANDA[rarbg]/Subs/Secret.Sunshine.2007.1080p.BluRay.x264-SADPANDA.sub",
    ),
];

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn real_idx_sub_pairs_match_ffmpeg() {
    let mut checked = 0usize;
    let mut subtitles = 0usize;
    for (idx_path, sub_path) in PAIRS {
        let idx_path = Path::new(idx_path);
        let sub_path = Path::new(sub_path);
        if !idx_path.is_file() || !sub_path.is_file() {
            eprintln!("skipping missing pair {}", idx_path.display());
            continue;
        }
        let idx = Idx::parse(&fs::read(idx_path).expect("read idx")).expect("parse idx");
        let sub = fs::read(sub_path).expect("read sub");
        // FFmpeg creates one AVStream per track that has timestamps, in the
        // order of the first timestamp, and those are the indexes the oracle
        // receives. The .idx `index:` value is the MPEG-PS substream instead.
        let indices: Vec<u32> = (0..idx.created_streams().count() as u32).collect();
        assert!(!indices.is_empty(), "no tracks in {}", idx_path.display());
        let expected = common::oracle_lines(idx_path, &indices);
        for (av_index, stream) in idx.created_streams().enumerate() {
            let sets = idx.decode(&sub, stream.index);
            let ours: Vec<String> = sets
                .iter()
                .map(|set| common::fingerprint(set, common::pts_us(set.pts, 1, 1000)))
                .collect();
            let expected = expected
                .get(&(av_index as u32))
                .map(Vec::as_slice)
                .unwrap_or_default();
            common::compare(
                &format!(
                    "{} stream {} (.idx index {})",
                    idx_path.display(),
                    av_index,
                    stream.index
                ),
                &ours,
                expected,
            );
            eprintln!(
                "{} stream {} (.idx index {}, {}): {} visible subtitles match",
                idx_path.display(),
                av_index,
                stream.index,
                stream.language,
                ours.len()
            );
            subtitles += ours.len();
        }
        checked += 1;
    }
    if checked == 0 {
        eprintln!("skipping: no real VobSub pair on /media/SSD");
        return;
    }
    assert!(subtitles > 0);
    eprintln!("{checked} real pairs, {subtitles} visible subtitles match");
}
