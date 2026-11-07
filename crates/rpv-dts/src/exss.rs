//! DTS extension substream (EXSS) header parser.
//!
//! An EXSS frame follows the backward-compatible core frame in a DTS-HD
//! packet. Its header describes the audio asset and the byte ranges of the
//! coding components (core, XBR, XXCH, X96, LBR and XLL). Only the fields the
//! decoder needs are kept, and every size is checked against the substream
//! before it is used.

use crate::bits::Bits;
use rpv_core::{Error, Result};

pub const SUBSTREAM_SYNC: u32 = 0x6458_2025;

pub const EXT_CORE: u32 = 0x010;
pub const EXT_XBR: u32 = 0x020;
pub const EXT_XXCH: u32 = 0x040;
pub const EXT_X96: u32 = 0x080;
pub const EXT_LBR: u32 = 0x100;
pub const EXT_XLL: u32 = 0x200;

/// Audio asset descriptor fields used by the XLL/core extension decoders.
#[derive(Clone, Debug, Default)]
pub struct Asset {
    pub asset_offset: usize,
    pub asset_size: usize,
    pub pcm_bit_res: u8,
    pub max_sample_rate: u32,
    pub nchannels_total: u32,
    pub one_to_one_map: bool,
    pub embedded_stereo: bool,
    pub embedded_6ch: bool,
    pub spkr_mask_enabled: bool,
    pub spkr_mask: u32,
    pub coding_mode: u8,
    pub extension_mask: u32,
    pub core_offset: usize,
    pub core_size: usize,
    pub xbr_offset: usize,
    pub xbr_size: usize,
    pub xxch_offset: usize,
    pub xxch_size: usize,
    pub x96_offset: usize,
    pub x96_size: usize,
    pub lbr_offset: usize,
    pub lbr_size: usize,
    pub xll_offset: usize,
    pub xll_size: usize,
    pub xll_sync_present: bool,
    pub xll_delay_nframes: u32,
    pub xll_sync_offset: usize,
    pub hd_stream_id: u8,
}

#[derive(Clone, Debug, Default)]
pub struct Exss {
    pub index: u8,
    pub size: usize,
    pub header_size: usize,
    pub asset: Asset,
}

const SAMPLE_RATES: [u32; 16] = [
    8000, 16000, 32000, 64000, 128000, 22050, 44100, 88200, 176400, 352800, 12000, 24000, 48000,
    96000, 192000, 384000,
];

fn check(cond: bool, message: &str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(Error::Invalid(format!("dts exss: {message}")))
    }
}

/// Parse an EXSS frame whose first byte is the substream sync word.
pub fn parse(data: &[u8]) -> Result<Exss> {
    check(data.len() >= 12, "short substream")?;
    let mut bits = Bits::new(data);
    check(bits.read(32)? == SUBSTREAM_SYNC, "bad sync")?;
    bits.skip(8)?;
    let index = bits.read(2)? as u8;
    let wide = bits.read(1)? != 0;
    let header_size = bits.read(8 + 4 * u32::from(wide))? as usize + 1;
    let size_nbits = 16 + 4 * u32::from(wide);
    let size = bits.read(size_nbits)? as usize + 1;
    check(size <= data.len(), "frame larger than packet")?;
    check(header_size <= size, "header larger than frame")?;

    let static_fields = bits.read(1)? != 0;
    if static_fields {
        bits.skip(2 + 3)?;
        if bits.read(1)? != 0 {
            bits.skip(36)?;
        }
        let npresents = bits.read(3)? as usize + 1;
        let nassets = bits.read(3)? as usize + 1;
        check(npresents == 1, "multiple presentations")?;
        check(nassets == 1, "multiple audio assets")?;
        let active_exss_mask = bits.read(index as u32 + 1)?;
        bits.skip(8 * active_exss_mask.count_ones() as usize)?;
        let mix_metadata = bits.read(1)? != 0;
        if mix_metadata {
            bits.skip(2)?;
            let spkr_mask_nbits = (bits.read(2)? as usize + 1) << 2;
            let nmixoutconfigs = bits.read(2)? as usize + 1;
            for _ in 0..nmixoutconfigs {
                bits.read(spkr_mask_nbits as u32)?;
            }
        }
    }

    let asset_offset = header_size;
    let asset_size = bits.read(size_nbits)? as usize + 1;
    check(asset_offset + asset_size <= size, "asset out of bounds")?;

    let descr_pos = bits.pos();
    let descr_size = bits.read(9)? as usize + 1;
    bits.skip(3)?;
    let mut asset = Asset {
        asset_offset,
        asset_size,
        ..Asset::default()
    };

    if static_fields {
        if bits.read(1)? != 0 {
            bits.skip(4)?;
        }
        if bits.read(1)? != 0 {
            bits.skip(24)?;
        }
        if bits.read(1)? != 0 {
            let text_size = bits.read(10)? as usize + 1;
            bits.skip(text_size * 8)?;
        }
        asset.pcm_bit_res = bits.read(5)? as u8 + 1;
        let rate_code = bits.read(4)? as usize;
        asset.max_sample_rate = SAMPLE_RATES.get(rate_code).copied().unwrap_or(0);
        asset.nchannels_total = bits.read(8)? + 1;
        asset.one_to_one_map = bits.read(1)? != 0;
        if asset.one_to_one_map {
            asset.embedded_stereo = asset.nchannels_total > 2 && bits.read(1)? != 0;
            asset.embedded_6ch = asset.nchannels_total > 6 && bits.read(1)? != 0;
            asset.spkr_mask_enabled = bits.read(1)? != 0;
            let mut spkr_mask_nbits = 0usize;
            if asset.spkr_mask_enabled {
                spkr_mask_nbits = (bits.read(2)? as usize + 1) << 2;
                asset.spkr_mask = bits.read(spkr_mask_nbits as u32)?;
            }
            let remap_sets = bits.read(3)? as usize;
            check(
                remap_sets == 0 || spkr_mask_nbits != 0,
                "remap sets without speaker mask",
            )?;
            let mut nspeakers = [0usize; 8];
            for slot in nspeakers.iter_mut().take(remap_sets) {
                *slot = count_channels(bits.read(spkr_mask_nbits as u32)?);
            }
            for speakers in nspeakers.iter().take(remap_sets) {
                let remap_nbits = bits.read(5)? + 1;
                for _ in 0..*speakers {
                    let mask = bits.read(remap_nbits)?;
                    bits.skip(mask.count_ones() as usize * 5)?;
                }
            }
        } else {
            bits.skip(3)?;
        }
    }

    let drc_present = bits.read(1)? != 0;
    if drc_present {
        bits.skip(8)?;
    }
    if bits.read(1)? != 0 {
        bits.skip(5)?;
    }
    if drc_present && asset.embedded_stereo {
        bits.skip(8)?;
    }

    asset.coding_mode = bits.read(2)? as u8;
    asset.extension_mask = 0;
    match asset.coding_mode {
        0 => {
            asset.extension_mask = bits.read(12)?;
            if asset.extension_mask & EXT_CORE != 0 {
                asset.core_size = bits.read(14)? as usize + 1;
                if bits.read(1)? != 0 {
                    bits.skip(2)?;
                }
            }
            if asset.extension_mask & EXT_XBR != 0 {
                asset.xbr_size = bits.read(14)? as usize + 1;
            }
            if asset.extension_mask & EXT_XXCH != 0 {
                asset.xxch_size = bits.read(14)? as usize + 1;
            }
            if asset.extension_mask & EXT_X96 != 0 {
                asset.x96_size = bits.read(12)? as usize + 1;
            }
            if asset.extension_mask & EXT_LBR != 0 {
                asset.lbr_size = bits.read(14)? as usize + 1;
                if bits.read(1)? != 0 {
                    bits.skip(2)?;
                }
            }
            if asset.extension_mask & EXT_XLL != 0 {
                asset.xll_size = bits.read(size_nbits)? as usize + 1;
                asset.xll_sync_present = bits.read(1)? != 0;
                if asset.xll_sync_present {
                    bits.skip(4)?;
                    let delay_nbits = bits.read(5)? + 1;
                    asset.xll_delay_nframes = bits.read(delay_nbits)?;
                    asset.xll_sync_offset = bits.read(size_nbits)? as usize;
                }
            }
            if asset.extension_mask & 0x400 != 0 {
                bits.skip(16)?;
            }
            if asset.extension_mask & 0x800 != 0 {
                bits.skip(16)?;
            }
        }
        1 => {
            asset.extension_mask = EXT_XLL;
            asset.xll_size = bits.read(16)? as usize + 1;
        }
        2 => {
            asset.extension_mask = EXT_LBR;
            asset.lbr_size = bits.read(14)? as usize + 1;
            if bits.read(1)? != 0 {
                bits.skip(2)?;
            }
        }
        3 => {
            bits.skip(14 + 8)?;
            if bits.read(1)? != 0 {
                bits.skip(3)?;
            }
        }
        _ => unreachable!(),
    }
    if asset.extension_mask & EXT_XLL != 0 {
        asset.hd_stream_id = bits.read(3)? as u8;
    }

    // Walk the asset layout and resolve component offsets.
    let mut offset = asset.asset_offset;
    let mut remaining = asset.asset_size;
    for (mask, name) in [
        (EXT_CORE, "core"),
        (EXT_XBR, "xbr"),
        (EXT_XXCH, "xxch"),
        (EXT_X96, "x96"),
        (EXT_LBR, "lbr"),
        (EXT_XLL, "xll"),
    ] {
        if asset.extension_mask & mask == 0 {
            continue;
        }
        let size = match name {
            "core" => asset.core_size,
            "xbr" => asset.xbr_size,
            "xxch" => asset.xxch_size,
            "x96" => asset.x96_size,
            "lbr" => asset.lbr_size,
            _ => asset.xll_size,
        };
        check(size <= remaining, "extension larger than asset")?;
        match name {
            "core" => asset.core_offset = offset,
            "xbr" => asset.xbr_offset = offset,
            "xxch" => asset.xxch_offset = offset,
            "x96" => asset.x96_offset = offset,
            "lbr" => asset.lbr_offset = offset,
            _ => asset.xll_offset = offset,
        }
        offset += size;
        remaining -= size;
    }

    let _ = descr_pos;
    let _ = descr_size;
    Ok(Exss {
        index,
        size,
        header_size,
        asset,
    })
}

/// Number of individual channels addressed by a DCA speaker pair mask.
pub fn count_channels(mask: u32) -> usize {
    ((mask & 0xffff) | ((mask & 0xae66) << 16)).count_ones() as usize
}

#[cfg(test)]
mod tests {
    use super::count_channels;

    #[test]
    fn pair_mask_counts_individual_channels() {
        assert_eq!(count_channels(0x40f), 8);
        assert_eq!(count_channels(0x6), 4);
        assert_eq!(count_channels(0x1), 1);
        assert_eq!(count_channels(0x0), 0);
    }
}
