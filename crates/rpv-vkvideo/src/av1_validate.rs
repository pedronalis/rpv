//! AV1 CPU preflight at event and native submission boundaries.
use crate::validate::Limits;
use rpv_av1::{Params, Picture};
use rpv_core::{Error, Result};
pub(crate) fn parameters(p: &Params) -> Result<()> {
    if p.profile != 0
        || !matches!(p.depth, 8 | 10)
        || p.color.flags.mono_chrome() != 0
        || p.color.subsampling_x != 1
        || p.color.subsampling_y != 1
    {
        return Err(Error::Unsupported(
            "AV1 native output requires Main 8/10-bit 4:2:0".into(),
        ));
    }
    if p.width == 0
        || p.height == 0
        || p.width != u32::from(p.data.max_frame_width_minus_1) + 1
        || p.height != u32::from(p.data.max_frame_height_minus_1) + 1
        || p.data.seq_profile != p.profile as u32
        || p.ops.is_empty()
        || p.ops[0].level > 23 && p.ops[0].level != 31
        || p.order_bits > 8
    {
        return Err(invalid());
    }
    Ok(())
}
pub(crate) fn sequence_change(old: &Params, new: &Params, live: bool) -> Result<()> {
    if live && !std::sync::Arc::ptr_eq(old, new) {
        return Err(invalid());
    }
    Ok(())
}
fn invalid() -> Error {
    Error::Invalid("AV1 native parameters, tile bounds or live reference mapping".into())
}
pub(crate) fn picture(p: &Picture, limits: &Limits, live: &[bool], params: &Params) -> Result<()> {
    parameters(params)?;
    let h = &p.header;
    let t = &h.tiles;
    if p.missing
        || p.slot as u32 >= limits.slots
        || p.slot as usize >= live.len()
        || live[p.slot as usize]
        || p.bitstream.is_empty()
        || p.bitstream.len() > limits.bytes
        || h.width == 0
        || h.upscaled < h.width
        || h.upscaled > params.width
        || h.height == 0
        || h.height > params.height
        || h.data.frame_type > 3
        || h.show_existing.is_some()
        || h.data.primary_ref_frame > 7
        || h.data.interpolation_filter > 4
        || h.data.TxMode > 2
        || h.data.coded_denom > 7
        || t.data.TileCols == 0
        || t.data.TileCols > 64
        || t.data.TileRows == 0
        || t.data.TileRows > 64
        || p.references.len() > limits.refs as usize
    {
        return Err(invalid());
    }
    let count = t.data.TileCols as usize * t.data.TileRows as usize;
    if p.offsets.len() != count
        || p.sizes.len() != count
        || t.data.context_update_tile_id as usize >= count
        || t.cols.len() != t.data.TileCols as usize + 1
        || t.rows.len() != t.data.TileRows as usize + 1
        || t.widths.len() != t.data.TileCols as usize
        || t.heights.len() != t.data.TileRows as usize
        || t.cols.first() != Some(&0)
        || t.rows.first() != Some(&0)
        || t.cols.windows(2).any(|w| w[0] >= w[1])
        || t.rows.windows(2).any(|w| w[0] >= w[1])
    {
        return Err(invalid());
    }
    let obus = rpv_av1::obu::parse(&p.bitstream)?;
    if !obus
        .iter()
        .any(|o| o.offset == p.frame_header_offset as usize && matches!(o.kind, 3 | 6))
    {
        return Err(invalid());
    }
    let mut end = 0usize;
    for (&offset, &size) in p.offsets.iter().zip(&p.sizes) {
        let start = offset as usize;
        let next = start.checked_add(size as usize).ok_or_else(invalid)?;
        if size == 0
            || start < end
            || next > p.bitstream.len()
            || !obus.iter().any(|o| {
                matches!(o.kind, 4 | 6)
                    && start >= o.offset + o.header_size
                    && next <= o.offset + o.bytes.len()
            })
        {
            return Err(invalid());
        }
        end = next;
    }
    let inter = matches!(h.data.frame_type, 1 | 3);
    if inter
        && p.reference_slots
            .iter()
            .any(|&s| s < 0 || !p.references.iter().any(|(slot, _)| *slot as i32 == s))
        || !inter && (!p.references.is_empty() || p.reference_slots != [-1; 7])
    {
        return Err(invalid());
    }
    for (i, (slot, info)) in p.references.iter().enumerate() {
        if *slot as u32 >= limits.slots
            || *slot == p.slot
            || !live.get(*slot as usize).copied().unwrap_or(false)
            || p.references[..i].iter().any(|(s, _)| s == slot)
            || info.frame_type > 3
            || !p.reference_slots.contains(&(*slot as i32))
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
    fn live_dpb_rejects_any_new_sequence_including_order_hint_and_superblock_changes() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
        let d = rpv_mkv::MkvDemuxer::open(&root).unwrap();
        let base = rpv_av1::Parser::new(
            d.streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .unwrap(),
        )
        .unwrap()
        .initial_params()
        .unwrap();
        assert!(sequence_change(&base, &base, true).is_ok());
        let mut changed = base.clone();
        std::sync::Arc::make_mut(&mut changed).order_bits ^= 1;
        assert!(sequence_change(&base, &changed, true).is_err());
        assert!(sequence_change(&base, &changed, false).is_ok());
        let mut changed = base.clone();
        let s = std::sync::Arc::make_mut(&mut changed);
        s.data
            .flags
            .set_use_128x128_superblock(1 - s.data.flags.use_128x128_superblock());
        assert!(sequence_change(&base, &changed, true).is_err());
    }
    #[test]
    fn unrestricted_level_31_is_not_a_malformed_sequence() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let d = rpv_mkv::MkvDemuxer::open(&root.join("test-data/av1.mkv")).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap();
        let mut p = rpv_av1::Parser::new(info)
            .unwrap()
            .initial_params()
            .unwrap();
        std::sync::Arc::make_mut(&mut p).ops[0].level = 31;
        assert!(
            parameters(&p).is_ok(),
            "level 31 means unconstrained, not invalid"
        );
        for reserved in 24..31 {
            std::sync::Arc::make_mut(&mut p).ops[0].level = reserved;
            assert!(parameters(&p).is_err());
        }
    }
    #[test]
    fn native_preflight_accepts_fixture_and_rejects_tiles_slots_and_reference_corruption() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let generated = std::env::var_os("RPV_AV1_PREFLIGHT_INPUT");
        let path = generated
            .as_ref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join("test-data/av1.mkv"));
        let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = rpv_av1::Parser::new(&info).unwrap();
        let mut params = parser.initial_params();
        let mut live = [false; 16];
        let mut pictures = 0;
        let limits = Limits {
            bytes: crate::session::MAX_BITSTREAM,
            slots: 16,
            refs: 7,
        };
        while let Some(pkt) = d.read_packet().unwrap() {
            if pkt.stream != info.index {
                continue;
            }
            for e in parser.push(&pkt).unwrap() {
                match e {
                    rpv_av1::Event::Params(p) => {
                        parameters(&p).unwrap();
                        params = Some(p);
                    }
                    rpv_av1::Event::Decode(p) => {
                        let seq = params.as_ref().unwrap();
                        picture(&p, &limits, &live, seq).unwrap();
                        let mut bad = p.clone();
                        bad.sizes[0] = u32::MAX;
                        assert!(picture(&bad, &limits, &live, seq).is_err());
                        let mut bad = p.clone();
                        bad.slot = 16;
                        assert!(picture(&bad, &limits, &live, seq).is_err());
                        let mut bad = p.clone();
                        bad.offsets[0] = 0;
                        assert!(picture(&bad, &limits, &live, seq).is_err());
                        if !p.references.is_empty() {
                            let mut bad = p.clone();
                            bad.reference_slots[0] = 15;
                            assert!(picture(&bad, &limits, &live, seq).is_err());
                        }
                        live[p.slot as usize] = true;
                        pictures += 1;
                    }
                    rpv_av1::Event::Free { slot } => live[slot as usize] = false,
                    _ => {}
                }
            }
        }
        assert!(pictures >= if generated.is_some() { 1 } else { 48 });
    }
}

#[cfg(test)]
mod corpus {
    use super::*;
    use rpv_av1::Event;
    use rpv_core::{Demuxer, Error, StreamKind};
    #[test]
    #[ignore = "CPU-only preflight of all AV1 conformance event batches before GPU submission"]
    fn all_representable_av1_events_pass_native_preflight() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manifest = std::fs::read_to_string(root.join("scripts/conformance.sha256")).unwrap();
        let (mut accepted, mut software, mut frames) = (0, 0, 0);
        let mut failures = Vec::new();
        for name in manifest
            .lines()
            .filter_map(|l| l.split_once("  ").map(|(_, p)| p))
            .filter(|p| p.starts_with("test-data/conformance/av1/") && !p.ends_with("/md5sum"))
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
                let mut parser = rpv_av1::Parser::new(&info)?;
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
                                        p.slot, p.header.data.OrderHint, p.references, p.header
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
