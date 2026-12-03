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
/// Close cross, for the top-right window button.
pub const CLOSE: &str = "m 13 13 l 35 35 m 35 13 l 13 35";
/// Minimize dash, for the top-right window controls.
pub const MINIMIZE: &str = "m 11 28 l 37 28";
/// Maximize square, for the top-right window controls.
pub const MAXIMIZE: &str = "m 13 13 l 35 13 l 35 35 l 13 35 l 13 13";
/// Restore overlapping squares, shown while maximized or fullscreen.
pub const RESTORE: &str =
    "m 11 17 l 31 17 l 31 37 l 11 37 l 11 17 m 17 17 l 17 11 l 37 11 l 37 31 l 31 31";

/// Download arrow over tray, for update notifications.
pub const UPDATE: &str =
    "m 24 10 l 24 30 m 15 21 l 24 30 l 33 21 m 12 36 l 36 36";

/// A folder, from the start screen's "Abrir".
pub const FOLDER: &str = "m 6 35.5 l 6 12.5 b 6 11.167 6.667 10.5 8 10.5 l 18 10.5 \
     l 22.5 15.5 l 40 15.5 b 41.333 15.5 42 16.167 42 17.5 l 42 35.5 \
     b 42 36.833 41.333 37.5 40 37.5 l 8 37.5 b 6.667 37.5 6 36.833 6 35.5 m 6 21 l 42 21";

/// The logo's player frame in four strokes, from the 512-unit `rpv.svg` (scaled by 48/512):
/// the frame with its lower left edge, stroked 2.25; the rest of the progress line, at 34 %
/// opacity; the playhead, a dot 5.25 wide; and the play triangle, stroked 2.0625. The SVG runs
/// the lower edge on to the dot's center; it stops at the dot here, because the pieces are drawn
/// one over another with the logo's opacity, and an overlap would show brighter.
pub const LOGO_FRAME: &str = "m 9 30.1875 l 9 16.3125 b 9 14.9375 9.6875 14.25 11.0625 14.25 \
     l 36.9375 14.25 b 38.3125 14.25 39 14.9375 39 16.3125 l 39 32.25 \
     m 9 30.1875 b 9 31.5625 9.6875 32.25 11.0625 32.25 l 16 32.25";
pub const LOGO_REST: &str = "m 24 32.25 l 39 32.25";
pub const LOGO_HEAD: &str = "m 19.3125 32.25 l 19.3125 32.25";
pub const LOGO_PLAY: &str = "m 21.375 18.1875 l 28.6594 22.8656 l 21.375 27.5531 l 21.375 18.1875";

/// The stats overlay's rings, drawn in a box of 38 design pixels around a stage's node (48/38
/// units a pixel): a stage that is off (a 20 px ring stroked 2.5 px, 3.16 units) and one stepped
/// down (a 34 px ring around the lit node, stroked 2 px, 2.53 units).
pub const RING_OFF: &str = "m 35.05 24 b 35.05 30.103 30.103 35.05 24 35.05 \
     b 17.897 35.05 12.95 30.103 12.95 24 b 12.95 17.897 17.897 12.95 24 12.95 \
     b 30.103 12.95 35.05 17.897 35.05 24";
pub const RING_STEPPED: &str = "m 44.21 24 b 44.21 35.162 35.162 44.21 24 44.21 \
     b 12.838 44.21 3.79 35.162 3.79 24 b 3.79 12.838 12.838 3.79 24 3.79 \
     b 35.162 3.79 44.21 12.838 44.21 24";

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
        for (name, path) in ALL.into_iter().chain([
            ("vol-muted", VOL_MUTED),
            ("enterfs", ENTERFS),
            ("close", CLOSE),
            ("minimize", MINIMIZE),
            ("maximize", MAXIMIZE),
            ("restore", RESTORE),
            ("update", UPDATE),
            ("folder", FOLDER),
            ("logo", LOGO_FRAME),
            ("ring-off", RING_OFF),
            ("ring-stepped", RING_STEPPED),
        ]) {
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
        mirror(RING_OFF, true);
        mirror(RING_STEPPED, false);
        mirror(CLOSE, true);
        mirror(CLOSE, false);
        mirror(MINIMIZE, true);
        mirror(MAXIMIZE, true);
        mirror(MAXIMIZE, false);
    }
}
