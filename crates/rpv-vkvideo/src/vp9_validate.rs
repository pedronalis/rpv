//! Bounds checked before a whole VP9 batch and again at native submission.
use crate::validate::Limits;
use rpv_core::{Error, Result};
use rpv_vp9::{Params, Picture};
fn invalid() -> Error {
    Error::Invalid("VP9 native headers, tile bounds or live reference mapping".into())
}
pub(crate) fn parameters(p: &Params) -> Result<()> {
    if p.spatial_scalable
        || !matches!((p.profile, p.depth), (0, 8) | (2, 10))
        || p.color.subsampling_x != 1
        || p.color.subsampling_y != 1
    {
        return Err(Error::Unsupported(
            "VP9 native output requires profiles 0/2, 8/10-bit 4:2:0 without spatial DPB migration"
                .into(),
        ));
    }
    if p.width == 0
        || p.height == 0
        || p.width > 65536
        || p.height > 65536
        || p.color.BitDepth != p.depth
        || p.color.color_space == 7
    {
        return Err(invalid());
    }
    Ok(())
}
pub(crate) fn picture(p: &Picture, limits: &Limits, live: &[bool], params: &Params) -> Result<()> {
    parameters(params)?;
    let h = &p.header;
    let d = &h.data;
    if p.missing
        || p.slot as u32 >= limits.slots
        || p.slot as usize >= live.len()
        || live[p.slot as usize]
        || p.bitstream.is_empty()
        || p.bitstream.len() > limits.bytes
        || p.references.len() > limits.refs as usize
        || !h.reference_scale_valid
        || h.show_existing.is_some()
        || d.profile != params.profile as u32
        || h.color.BitDepth != params.depth
        || h.width != params.width
        || h.height != params.height
        || d.frame_type > 1
        || d.frame_context_idx > 3
        || d.reset_frame_context > 3
        || d.tile_cols_log2 > 6
        || d.tile_rows_log2 > 2
        || d.ref_frame_sign_bias_mask & !14 != 0
        || d.interpolation_filter > 4
        || h.filter.loop_filter_level > 63
        || h.filter.loop_filter_sharpness > 7
        || h.filter.update_ref_delta > 15
        || h.filter.update_mode_delta > 3
        || [d.delta_q_y_dc, d.delta_q_uv_dc, d.delta_q_uv_ac]
            .iter()
            .any(|v| !(-15..=15).contains(v))
        || p.compressed_header_offset == 0
        || p.compressed_header_offset != h.header_bytes
        || h.compressed_bytes == 0
        || p.compressed_header_offset.checked_add(h.compressed_bytes) != Some(p.tiles_offset)
        || p.tiles_offset as usize >= p.bitstream.len()
        || p.bitstream[0] >> 6 != 2
    {
        return Err(invalid());
    }
    let count = 1usize << (d.tile_cols_log2 + d.tile_rows_log2);
    if p.offsets.len() != count || p.sizes.len() != count {
        return Err(invalid());
    }
    let mut at = p.tiles_offset as usize;
    for (i, (&offset, &size)) in p.offsets.iter().zip(&p.sizes).enumerate() {
        if i + 1 < count {
            let end = at
                .checked_add(4)
                .filter(|&v| v <= p.bitstream.len())
                .ok_or_else(invalid)?;
            if u32::from_be_bytes(p.bitstream[at..end].try_into().unwrap()) != size {
                return Err(invalid());
            }
            at = end;
        }
        if size == 0 || offset as usize != at {
            return Err(invalid());
        }
        at = at
            .checked_add(size as usize)
            .filter(|&v| v <= p.bitstream.len())
            .ok_or_else(invalid)?;
    }
    if at != p.bitstream.len() {
        return Err(invalid());
    }
    for i in 0..8 {
        if h.segmentation.FeatureEnabled[i] > 15 {
            return Err(invalid());
        }
        for j in 0..4 {
            let limit = [255, 63, 3, 0][j];
            let v = h.segmentation.FeatureData[i][j] as i32;
            if v.abs() > limit || j >= 2 && v < 0 {
                return Err(invalid());
            }
        }
    }
    let inter = d.frame_type != 0 && d.flags.intra_only() == 0;
    if inter
        && p.reference_slots
            .iter()
            .any(|&s| s < 0 || !p.references.iter().any(|&i| i as i32 == s))
        || !inter && (!p.references.is_empty() || p.reference_slots != [-1; 3])
    {
        return Err(invalid());
    }
    for (i, &slot) in p.references.iter().enumerate() {
        if slot == p.slot
            || slot as u32 >= limits.slots
            || !live.get(slot as usize).copied().unwrap_or(false)
            || p.references[..i].contains(&slot)
            || !p.reference_slots.contains(&(slot as i32))
        {
            return Err(invalid());
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind};
    #[test]
    fn spatial_scalability_requiring_dpb_migration_is_an_opening_property() {
        let mut color = rpv_vp9::data::color();
        color.BitDepth = 8;
        color.subsampling_x = 1;
        color.subsampling_y = 1;
        let p = std::sync::Arc::new(rpv_vp9::Parameters {
            spatial_scalable: true,
            profile: 0,
            depth: 8,
            width: 320,
            height: 180,
            color,
        });
        assert!(matches!(parameters(&p), Err(Error::Unsupported(_))));
    }
    #[test]
    fn reserved_color_space_six_keeps_the_default_color_mapping() {
        let mut color = rpv_vp9::data::color();
        color.BitDepth = 8;
        color.subsampling_x = 1;
        color.subsampling_y = 1;
        color.color_space = 6;
        let p = std::sync::Arc::new(rpv_vp9::Parameters {
            spatial_scalable: false,
            profile: 0,
            depth: 8,
            width: 320,
            height: 180,
            color,
        });
        assert!(parameters(&p).is_ok());
    }
    #[test]
    fn native_preflight_rejects_bad_tiles_slots_and_reference_names() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let input = std::env::var_os("RPV_VP9_PREFLIGHT_INPUT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join("test-data/mp4-vp9.mp4"));
        let mut d = rpv_bridge::BridgeDemuxer::open(&input).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = rpv_vp9::Parser::new(&info).unwrap();
        let mut params = None;
        let mut live = [false; 16];
        let limits = Limits {
            bytes: crate::session::MAX_BITSTREAM,
            slots: 16,
            refs: 3,
        };
        let mut n = 0;
        while let Some(pkt) = d.read_packet().unwrap() {
            if pkt.stream != info.index {
                continue;
            }
            for e in parser.push(&pkt).unwrap() {
                match e {
                    rpv_vp9::Event::Params(p) => {
                        parameters(&p).unwrap();
                        params = Some(p);
                    }
                    rpv_vp9::Event::Decode(p) => {
                        let seq = params.as_ref().unwrap();
                        picture(&p, &limits, &live, seq).unwrap();
                        let mut bad = p.clone();
                        bad.slot = 16;
                        assert!(picture(&bad, &limits, &live, seq).is_err());
                        let mut bad = p.clone();
                        bad.offsets[0] = 0;
                        assert!(picture(&bad, &limits, &live, seq).is_err());
                        let mut bad = p.clone();
                        bad.compressed_header_offset = 0;
                        assert!(picture(&bad, &limits, &live, seq).is_err());
                        let mut bad = p.clone();
                        bad.sizes[0] = u32::MAX;
                        assert!(picture(&bad, &limits, &live, seq).is_err());
                        if !p.references.is_empty() {
                            let mut bad = p.clone();
                            bad.reference_slots[0] = 15;
                            assert!(picture(&bad, &limits, &live, seq).is_err());
                        }
                        live[p.slot as usize] = true;
                        n += 1;
                    }
                    rpv_vp9::Event::Free { slot } => live[slot as usize] = false,
                    _ => {}
                }
            }
        }
        assert!(n >= 48);
    }
}

#[cfg(test)]
mod corpus {
    use super::*;
    use rpv_core::{Demuxer, Error, StreamKind};
    use rpv_vp9::Event;
    #[test]
    #[ignore = "CPU-only preflight of all VP9 conformance event batches before GPU submission"]
    fn all_representable_vp9_events_pass_native_preflight() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manifest = std::fs::read_to_string(root.join("scripts/conformance.sha256")).unwrap();
        let (mut accepted, mut software, mut frames) = (0, 0, 0);
        let mut failures = Vec::new();
        for name in manifest
            .lines()
            .filter_map(|l| l.split_once("  ").map(|(_, p)| p))
            .filter(|p| p.starts_with("test-data/conformance/vp9/") && !p.ends_with("/md5sum"))
        {
            let file = root.join(name);
            let result = (|| -> Result<usize> {
                let mut d = rpv_bridge::BridgeDemuxer::open(&file)?;
                let info = d
                    .streams()
                    .iter()
                    .find(|s| s.kind == StreamKind::Video)
                    .unwrap()
                    .clone();
                let mut parser = rpv_vp9::Parser::new(&info)?;
                let mut params = None;
                let mut live = [false; 16];
                let mut n = 0;
                while let Some(pkt) = d.read_packet()? {
                    if pkt.stream != info.index {
                        continue;
                    }
                    for e in parser.push(&pkt)? {
                        match e {
                            Event::Params(p) => {
                                parameters(&p).map_err(|e| match e {
                                    Error::Invalid(s) => {
                                        Error::Invalid(format!("parameter set: {s}"))
                                    }
                                    e => e,
                                })?;
                                params = Some(p);
                            }
                            Event::Decode(p) => {
                                picture(
                                    &p,
                                    &Limits {
                                        bytes: 64 * 1024 * 1024,
                                        slots: 16,
                                        refs: 16,
                                    },
                                    &live,
                                    params.as_ref().unwrap(),
                                )
                                .map_err(|e| match e {
                                    Error::Invalid(s) => Error::Invalid(format!(
                                        "picture slot={}, POC={}, refs={:?}, header={:?}: {s}",
                                        p.slot, p.header.data.frame_type, p.references, p.header
                                    )),
                                    e => e,
                                })?;
                                live[p.slot as usize] = true;
                                n += 1;
                            }
                            Event::Output { slot, .. } => assert!(live[slot as usize]),
                            Event::Free { slot } => live[slot as usize] = false,
                        }
                    }
                }
                Ok(n)
            })();
            match result {
                Ok(n) => {
                    accepted += 1;
                    frames += n;
                }
                Err(Error::Unsupported(_)) => software += 1,
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        }
        println!(
            "{accepted} files / {frames} pictures pass CPU native preflight; {software} software; {} errors",
            failures.len()
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        assert!(accepted > 0);
    }
}
