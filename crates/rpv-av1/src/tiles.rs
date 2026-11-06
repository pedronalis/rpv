//! AV1 section 5.9.15, with bounded tile grids and monotonic starts.
use crate::{
    header::Header,
    sequence::{Sequence, invalid},
};
use rpv_core::{Result, bits::BitReader};
fn log(mut block: u32, target: u32) -> u8 {
    let mut n = 0;
    while block < target {
        block <<= 1;
        n += 1;
    }
    n
}
pub(crate) fn parse(r: &mut BitReader<'_>, s: &Sequence, h: &mut Header) -> Result<()> {
    let large = s.data.flags.use_128x128_superblock() != 0;
    let shift = if large { 5 } else { 4 };
    let size = shift + 2;
    let mi_cols = 2 * h.width.div_ceil(8);
    let mi_rows = 2 * h.height.div_ceil(8);
    let cols = mi_cols.div_ceil(1 << shift);
    let rows = mi_rows.div_ceil(1 << shift);
    let max_width = 4096 >> size;
    let mut max_area = (4096 * 2304) >> (2 * size);
    let min_col = log(max_width, cols);
    let max_col = log(1, cols.min(64));
    let max_row = log(1, rows.min(64));
    let min_tiles = min_col.max(log(max_area, rows * cols));
    let uniform = r.flag()?;
    h.tiles
        .data
        .flags
        .set_uniform_tile_spacing_flag(uniform as u32);
    let mut widths = Vec::new();
    let mut heights = Vec::new();
    if uniform {
        let mut c = min_col;
        while c < max_col && r.flag()? {
            c += 1;
        }
        h.tiles.col_log = c;
        let width = cols.div_ceil(1 << c);
        let mut at = 0;
        while at < cols {
            widths.push(width.min(cols - at));
            at += width;
        }
        let mut n = min_tiles.saturating_sub(c);
        while n < max_row && r.flag()? {
            n += 1;
        }
        h.tiles.row_log = n;
        let height = rows.div_ceil(1 << n);
        let mut at = 0;
        while at < rows {
            heights.push(height.min(rows - at));
            at += height;
        }
    } else {
        let mut at = 0;
        while at < cols {
            if widths.len() >= 64 {
                return Err(invalid("AV1 tile column overflow"));
            }
            let width = r.ns((cols - at).min(max_width))? + 1;
            widths.push(width);
            at += width;
        }
        h.tiles.col_log = log(1, widths.len() as u32);
        let widest = *widths
            .iter()
            .max()
            .ok_or_else(|| invalid("empty AV1 tile grid"))?;
        max_area = if min_tiles > 0 {
            (cols * rows) >> (min_tiles + 1)
        } else {
            cols * rows
        };
        let max_height = (max_area / widest).max(1);
        let mut at = 0;
        while at < rows {
            if heights.len() >= 64 {
                return Err(invalid("AV1 tile row overflow"));
            }
            let height = r.ns((rows - at).min(max_height))? + 1;
            heights.push(height);
            at += height;
        }
        h.tiles.row_log = log(1, heights.len() as u32);
    }
    if widths.len() > 64 || heights.len() > 64 {
        return Err(invalid("AV1 tile grid exceeds limits"));
    }
    h.tiles.data.TileCols = widths.len() as u8;
    h.tiles.data.TileRows = heights.len() as u8;
    let starts = |sizes: &[u32], max: u32| {
        let mut at = 0;
        let mut out = Vec::new();
        for size in sizes {
            out.push((at << shift) as u16);
            at += size;
        }
        out.push(max as u16);
        out
    };
    h.tiles.cols = starts(&widths, mi_cols);
    h.tiles.rows = starts(&heights, mi_rows);
    h.tiles.widths = widths.iter().map(|&v| (v - 1) as u16).collect();
    h.tiles.heights = heights.iter().map(|&v| (v - 1) as u16).collect();
    if h.tiles.col_log + h.tiles.row_log > 0 {
        h.tiles.data.context_update_tile_id =
            r.u((h.tiles.col_log + h.tiles.row_log) as u32)? as u16;
        if h.tiles.data.context_update_tile_id as usize >= widths.len() * heights.len() {
            return Err(invalid("AV1 context tile exceeds grid"));
        }
        h.tiles.data.tile_size_bytes_minus_1 = r.u(2)? as u8;
    }
    Ok(())
}
