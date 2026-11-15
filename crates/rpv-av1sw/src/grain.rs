//! Film grain uses the shared AV1 7.18.3 generator, never reference planes.
use crate::frame::{Plane, RefFrame};
pub fn apply(f: &RefFrame, mc_identity: bool) -> [Plane; 3] {
    let mut data = rpv_image::av1_grain::apply(
        &f.header.grain,
        u32::from(f.bit_depth),
        [f.upscaled_width, f.frame_height],
        [f.sub_x as usize, f.sub_y as usize],
        f.num_planes,
        mc_identity,
        |p, x, y| f.planes[p].at(x, y),
    );
    std::array::from_fn(|p| {
        if p >= f.num_planes {
            return Plane::default();
        }
        let width = if p == 0 {
            f.upscaled_width
        } else {
            (f.upscaled_width + f.sub_x as usize) >> f.sub_x
        };
        let height = if p == 0 {
            f.frame_height
        } else {
            (f.frame_height + f.sub_y as usize) >> f.sub_y
        };
        Plane {
            data: std::mem::take(&mut data[p]),
            stride: width,
            rows: height,
        }
    })
}
