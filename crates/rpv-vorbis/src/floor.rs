//! Vorbis I floor 0 (LSP) and floor 1 (piecewise linear) decoding.

use crate::bits::{Bits, ilog};
use crate::floor_table::INVERSE_DB;
use crate::setup::{Floor, Floor0, Floor1, Setup};
use rpv_core::{Error, Result};

/// Decodes the spectral envelope of one channel into `curve[..half]`.
///
/// Returns `false` when the packet declared the channel unused in this frame; the curve is
/// zeroed in that case. The caller owns the buffer, so a packet does not allocate it again.
pub fn decode_into(
    setup: &Setup,
    floor_index: usize,
    bits: &mut Bits,
    blockflag: bool,
    half: usize,
    curve: &mut [f32],
) -> Result<bool> {
    match setup.floors.get(floor_index) {
        Some(Floor::Type0(floor)) => floor0(floor, setup, bits, blockflag, half, curve),
        Some(Floor::Type1(floor)) => floor1(floor, setup, bits, half, curve),
        None => Err(Error::Invalid("Vorbis floor index out of range".into())),
    }
}

fn floor0(
    floor: &Floor0,
    setup: &Setup,
    bits: &mut Bits,
    blockflag: bool,
    half: usize,
    curve: &mut [f32],
) -> Result<bool> {
    if floor.amplitude_bits == 0 {
        curve[..half].fill(0.0);
        return Ok(false);
    }
    let amplitude = bits.read_u64(floor.amplitude_bits)?;
    if amplitude == 0 {
        curve[..half].fill(0.0);
        return Ok(false);
    }
    let book_number = bits.read(ilog(floor.books.len() as u32))? as usize;
    let book_index = floor
        .books
        .get(book_number)
        .copied()
        .unwrap_or(floor.books[0]);
    let book = setup
        .codebooks
        .get(book_index)
        .ok_or_else(|| Error::Invalid("Vorbis floor 0 codebook out of range".into()))?;
    if !book.has_vectors() {
        return Err(Error::Invalid(
            "Vorbis floor 0 codebook without vectors".into(),
        ));
    }
    let mut coefficients = Vec::with_capacity(floor.order + book.dimensions());
    let mut last = 0.0f32;
    while coefficients.len() < floor.order {
        let entry = book.decode(bits)?;
        let vector = book.vector(entry)?;
        for component in vector {
            coefficients.push(*component + last);
        }
        last = *coefficients
            .last()
            .expect("vector has at least one component");
    }
    coefficients.truncate(floor.order);

    let mut lsp = vec![0.0f32; floor.order];
    for (index, value) in coefficients.iter().enumerate() {
        lsp[index] = (2.0 * (*value as f64).cos()) as f32;
    }
    let map = floor
        .maps
        .get(usize::from(blockflag))
        .filter(|map| map.len() > half)
        .ok_or_else(|| Error::Invalid("Vorbis floor 0 map not prepared".into()))?;
    let wstep = std::f32::consts::PI / floor.bark_map_size as f32;
    let denominator = ((1u64 << floor.amplitude_bits) - 1) as f64;
    let mut index = 0usize;
    while index < half {
        let iter_condition = map[index];
        let mut p = 0.5f32;
        let mut q = 0.5f32;
        let two_cos_w = (2.0 * ((wstep * iter_condition as f32) as f64).cos()) as f32;
        let mut j = 0usize;
        while j + 1 < floor.order {
            q *= lsp[j] - two_cos_w;
            p *= lsp[j + 1] - two_cos_w;
            j += 2;
        }
        if j == floor.order {
            p = p * p * (2.0 - two_cos_w);
            q = q * q * (2.0 + two_cos_w);
        } else {
            q *= two_cos_w - lsp[j];
            p = p * p * (4.0 - two_cos_w * two_cos_w);
            q = q * q;
        }
        let sum = p + q;
        if sum == 0.0 {
            return Err(Error::Invalid("Vorbis floor 0 envelope is zero".into()));
        }
        if !sum.is_finite() || sum < 0.0 {
            return Err(Error::Invalid(
                "Vorbis floor 0 envelope is not finite".into(),
            ));
        }
        let amplitude = amplitude as f64;
        let numerator = amplitude * floor.amplitude_offset as f64;
        let value = ((numerator / (denominator * (sum as f64).sqrt())
            - floor.amplitude_offset as f64)
            * 0.115_129_25)
            .exp() as f32;
        if !value.is_finite() {
            return Err(Error::Invalid("Vorbis floor 0 curve is not finite".into()));
        }
        let end = map[index + 1..half]
            .iter()
            .position(|value| *value != iter_condition)
            .map(|offset| index + 1 + offset)
            .unwrap_or(half);
        curve[index..end].fill(value);
        index = end;
    }
    Ok(true)
}

fn floor1(
    floor: &Floor1,
    setup: &Setup,
    bits: &mut Bits,
    half: usize,
    curve: &mut [f32],
) -> Result<bool> {
    if !bits.read_bit()? {
        curve[..half].fill(0.0);
        return Ok(false);
    }
    const RANGE: [i32; 4] = [256, 128, 86, 64];
    let range = RANGE[floor.multiplier - 1];
    let value_bits = ilog((range - 1) as u32);
    let values = floor.x.len();
    let mut y_stack = [0i32; 256];
    let mut y_heap = Vec::new();
    let y = if values <= y_stack.len() {
        &mut y_stack[..values]
    } else {
        y_heap.resize(values, 0);
        &mut y_heap[..]
    };
    y[0] = bits.read(value_bits)? as i32;
    y[1] = bits.read(value_bits)? as i32;

    let mut offset = 2usize;
    for partition in &floor.partition_class {
        let class = &floor.classes[*partition];
        let mut cval = 0usize;
        if let Some(masterbook) = class.masterbook {
            let book = &setup.codebooks[masterbook];
            cval = book.decode(bits)?;
        }
        let mask = (1usize << class.subclasses) - 1;
        for _ in 0..class.dimensions {
            let book = class.books[cval & mask];
            cval >>= class.subclasses;
            if let Some(book) = book {
                y[offset] = setup.codebooks[book].decode(bits)? as i32;
            } else {
                y[offset] = 0;
            }
            offset += 1;
        }
    }

    let mut active_stack = [false; 256];
    let mut active_heap = Vec::new();
    let active = if values <= active_stack.len() {
        &mut active_stack[..values]
    } else {
        active_heap.resize(values, false);
        &mut active_heap[..]
    };
    active[0] = true;
    active[1] = true;
    for point in 2..values {
        let (low, high) = floor.neighbors[point];
        let predicted = predict_point(
            floor.x[point] as i32,
            floor.x[low] as i32,
            floor.x[high] as i32,
            y[low],
            y[high],
        );
        let value = y[point];
        let highroom = range - predicted;
        let lowroom = predicted;
        let room = if highroom < lowroom {
            highroom * 2
        } else {
            lowroom * 2
        };
        if value != 0 {
            active[low] = true;
            active[high] = true;
            active[point] = true;
            y[point] = if value >= room {
                if highroom > lowroom {
                    value - lowroom + predicted
                } else {
                    predicted - value + highroom - 1
                }
            } else if value & 1 != 0 {
                predicted - (value + 1) / 2
            } else {
                predicted + value / 2
            };
        } else {
            y[point] = predicted;
        }
    }

    curve[..half].fill(1.0);
    let mut lx = 0usize;
    let mut ly = (y[0] * floor.multiplier as i32) as i64;
    for point in floor.sorted.iter().skip(1) {
        if !active[*point] {
            continue;
        }
        let hx = floor.x[*point] as usize;
        let hy = (y[*point] * floor.multiplier as i32) as i64;
        if lx != hx {
            draw_line(curve, lx, ly, hx, hy, half);
        }
        lx = hx;
        ly = hy;
    }
    if lx < half {
        let value = INVERSE_DB[(ly & 255) as usize];
        for sample in &mut curve[lx..half] {
            *sample *= value;
        }
    }
    Ok(true)
}

fn predict_point(x: i32, x0: i32, x1: i32, y0: i32, y1: i32) -> i32 {
    let dy = y1 - y0;
    let adx = x1 - x0;
    if adx == 0 {
        return y0;
    }
    let error = dy.abs() * (x - x0);
    let offset = error / adx;
    if dy < 0 { y0 - offset } else { y0 + offset }
}

/// Draws the integer-quantised line exactly as specified, multiplying the curve by the
/// inverse dB value of each point.
fn draw_line(curve: &mut [f32], x0: usize, y0: i64, x1: usize, y1: i64, limit: usize) {
    let dy = y1 - y0;
    let adx = x1 as i64 - x0 as i64;
    if adx <= 0 {
        return;
    }
    let ady = dy.abs();
    let base = dy / adx;
    let sy = if dy < 0 { base - 1 } else { base + 1 };
    let ady = ady - base.abs() * adx;
    let end = x1.min(limit);
    if x0 >= end {
        return;
    }
    let mut y = y0;
    let mut error = 0i64;
    curve[x0] *= INVERSE_DB[(y & 255) as usize];
    let mut x = x0 + 1;
    while x < end {
        error += ady;
        if error >= adx {
            error -= adx;
            y += sy;
        } else {
            y += base;
        }
        curve[x] *= INVERSE_DB[(y & 255) as usize];
        x += 1;
    }
}
