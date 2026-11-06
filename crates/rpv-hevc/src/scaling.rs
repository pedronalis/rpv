//! Scaling list prediction and coefficient deltas, H.265 7.3.4 and 7.4.5.
use crate::syntax::{bounded, invalid};
use ash::vk::native::StdVideoH265ScalingLists;
use rpv_core::{Result, bits::BitReader};
const INTRA: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 16, 17, 16, 17, 18, 17, 18, 18, 17, 18, 21, 19, 20,
    21, 20, 19, 21, 24, 22, 22, 24, 24, 22, 22, 24, 25, 25, 27, 30, 27, 25, 25, 29, 31, 35, 35, 31,
    29, 36, 41, 44, 41, 36, 47, 54, 54, 47, 65, 70, 65, 88, 88, 115,
];
const INTER: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 17, 18, 18, 18, 18, 18, 18, 20, 20, 20,
    20, 20, 20, 20, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 28, 28, 28, 28, 28,
    28, 33, 33, 33, 33, 33, 41, 41, 41, 41, 54, 54, 54, 71, 71, 91,
];
pub fn defaults() -> StdVideoH265ScalingLists {
    let list = std::array::from_fn(|i| if i < 3 { INTRA } else { INTER });
    StdVideoH265ScalingLists {
        ScalingList4x4: [[16; 16]; 6],
        ScalingList8x8: list,
        ScalingList16x16: list,
        ScalingList32x32: [INTRA, INTER],
        ScalingListDCCoef16x16: [16; 6],
        ScalingListDCCoef32x32: [16; 2],
    }
}
pub fn parse(r: &mut BitReader<'_>) -> Result<StdVideoH265ScalingLists> {
    let mut out = defaults();
    for size in 0..4 {
        let count = if size == 3 { 2 } else { 6 };
        for i in 0..count {
            if !r.flag()? {
                let delta = bounded(r, i as u32)? as usize;
                if delta != 0 {
                    let source = i - delta;
                    match size {
                        0 => out.ScalingList4x4[i] = out.ScalingList4x4[source],
                        1 => out.ScalingList8x8[i] = out.ScalingList8x8[source],
                        2 => {
                            out.ScalingList16x16[i] = out.ScalingList16x16[source];
                            out.ScalingListDCCoef16x16[i] = out.ScalingListDCCoef16x16[source];
                        }
                        _ => {
                            out.ScalingList32x32[i] = out.ScalingList32x32[source];
                            out.ScalingListDCCoef32x32[i] = out.ScalingListDCCoef32x32[source];
                        }
                    }
                }
            } else {
                let mut next = 8i32;
                if size > 1 {
                    let d = r.se()?;
                    if !(-7..=247).contains(&d) {
                        return Err(invalid("HEVC scaling DC outside range"));
                    }
                    next = d + 8;
                    if size == 2 {
                        out.ScalingListDCCoef16x16[i] = next as u8;
                    } else {
                        out.ScalingListDCCoef32x32[i] = next as u8;
                    }
                }
                let slice: &mut [u8] = match size {
                    0 => &mut out.ScalingList4x4[i],
                    1 => &mut out.ScalingList8x8[i],
                    2 => &mut out.ScalingList16x16[i],
                    _ => &mut out.ScalingList32x32[i],
                };
                for c in slice {
                    let d = r.se()?;
                    if !(-128..=127).contains(&d) {
                        return Err(invalid("HEVC scaling delta outside range"));
                    }
                    next = (next + d).rem_euclid(256);
                    *c = next as u8;
                }
            }
        }
    }
    Ok(out)
}
