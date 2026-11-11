//! Interface icons as ASS drawing paths in a 48 x 48 box, stroked by
//! [`rpv_assrender::icon::rasterize`].
//!
//! Converted once from the SVG icons of `docs/design/interface/mockups/build.py`: quadratic
//! curves became cubics, circles four cubics, the rounded rectangle lines plus quarter-circle
//! cubics, and every `z` an explicit line back to the start. The filled dot of `info` is a
//! zero-length contour, a dot as wide as the stroke.

pub const PREV: &str = "m 13 12 l 13 36 m 35 12 l 18 24 l 35 36 l 35 12";
pub const PLAY: &str = "m 16 10.5 l 37 24 l 16 37.5 l 16 10.5";
pub const PAUSE: &str = "m 18 11 l 18 37 m 30 11 l 30 37";
pub const NEXT: &str = "m 35 12 l 35 36 m 13 12 l 30 24 l 13 36 l 13 12";
pub const VOL: &str = "m 7 19 l 14 19 l 24 11 l 24 37 l 14 29 l 7 29 l 7 19 \
     m 30.5 18.5 b 33.5 22.167 33.5 25.833 30.5 29.5 \
     m 35 13.5 b 41.333 20.5 41.333 27.5 35 34.5";
pub const TRACKS: &str = "m 8 11 l 40 11 b 41.105 11 42 11.895 42 13 l 42 35 \
     b 42 36.105 41.105 37 40 37 l 8 37 b 6.895 37 6 36.105 6 35 l 6 13 \
     b 6 11.895 6.895 11 8 11 \
     m 12 25 l 21 25 m 25 25 l 36 25 m 12 31 l 28 31 m 32 31 l 36 31";
pub const INFO: &str = "m 41 24 b 41 33.389 33.389 41 24 41 b 14.611 41 7 33.389 7 24 \
     b 7 14.611 14.611 7 24 7 b 33.389 7 41 14.611 41 24 \
     m 24 22 l 24 33 m 24 16 l 24 16";
pub const GEAR: &str = "m 20.51 10.96 l 21.34 6.2 l 26.66 6.2 l 27.49 10.96 l 30.75 12.31 \
     l 34.71 9.53 l 38.47 13.29 l 35.69 17.25 l 37.04 20.51 l 41.8 21.34 l 41.8 26.66 \
     l 37.04 27.49 l 35.69 30.75 l 38.47 34.71 l 34.71 38.47 l 30.75 35.69 l 27.49 37.04 \
     l 26.66 41.8 l 21.34 41.8 l 20.51 37.04 l 17.25 35.69 l 13.29 38.47 l 9.53 34.71 \
     l 12.31 30.75 l 10.96 27.49 l 6.2 26.66 l 6.2 21.34 l 10.96 20.51 l 12.31 17.25 \
     l 9.53 13.29 l 13.29 9.53 l 17.25 12.31 l 20.51 10.96 \
     m 29.5 24 b 29.5 27.038 27.038 29.5 24 29.5 b 20.962 29.5 18.5 27.038 18.5 24 \
     b 18.5 20.962 20.962 18.5 24 18.5 b 27.038 18.5 29.5 20.962 29.5 24";
pub const EXITFS: &str = "m 18 8 l 18 18 l 8 18 m 30 8 l 30 18 l 40 18 \
     m 18 40 l 18 30 l 8 30 m 30 40 l 30 30 l 40 30";

/// The speaker of [`VOL`] with a cross instead of the waves.
pub const VOL_MUTED: &str = "m 7 19 l 14 19 l 24 11 l 24 37 l 14 29 l 7 29 l 7 19 \
     m 31 19 l 41 29 m 41 19 l 31 29";
/// [`EXITFS`] turned outward: the corners point away from the center.
pub const ENTERFS: &str = "m 8 18 l 8 8 l 18 8 m 30 8 l 40 8 l 40 18 \
     m 8 30 l 8 40 l 18 40 m 40 30 l 40 40 l 30 40";

/// Every icon, in the order of the control row.
pub const ALL: [(&str, &str); 9] = [
    ("prev", PREV),
    ("play", PLAY),
    ("pause", PAUSE),
    ("next", NEXT),
    ("vol", VOL),
    ("tracks", TRACKS),
    ("info", INFO),
    ("gear", GEAR),
    ("exitfs", EXITFS),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_rasterizes_inside_its_square() {
        for (name, path) in ALL
            .into_iter()
            .chain([("vol-muted", VOL_MUTED), ("enterfs", ENTERFS)])
        {
            let mask = rpv_assrender::icon::rasterize(path, 3.2, 44);
            assert_eq!((mask.w, mask.h), (44, 44), "{name}");
            let ink = mask.data.iter().filter(|&&a| a > 0).count();
            assert!(ink > 100, "{name}: {ink} pixels");
            // Nothing touches the border: the stroke stays inside the box.
            for i in 0..44 {
                for (x, y) in [(i, 0), (i, 43), (0, i), (43, i)] {
                    assert_eq!(mask.data[y * 44 + x], 0, "{name} at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn symmetric_icons_rasterize_symmetrically() {
        let mirror = |path: &str, horizontal: bool| {
            let mask = rpv_assrender::icon::rasterize(path, 3.2, 48);
            for y in 0..48 {
                for x in 0..48 {
                    let (mx, my) = if horizontal { (47 - x, y) } else { (x, 47 - y) };
                    let (a, b) = (mask.data[y * 48 + x], mask.data[my * 48 + mx]);
                    assert!(a.abs_diff(b) <= 1, "({x}, {y}): {a} vs {b}");
                }
            }
        };
        mirror(PAUSE, true);
        mirror(EXITFS, true);
        mirror(EXITFS, false);
        mirror(GEAR, true);
        mirror(GEAR, false);
        mirror(PLAY, false);
    }
}
