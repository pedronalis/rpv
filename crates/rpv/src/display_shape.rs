//! Where the picture goes on screen: the stored pixels drawn at the shape the container
//! declares (non-square pixels), or square when it declares none.

/// The width:height the picture is drawn at: the declared shape, or the visible pixel size
/// when none is declared or the declared one has the pixels' own ratio (so square-pixel
/// files keep today's arithmetic exactly).
pub fn shape(visible: [u32; 2], declared: Option<[u32; 2]>) -> [u32; 2] {
    match declared {
        Some([w, h])
            if w > 0
                && h > 0
                && u64::from(w) * u64::from(visible[1]) != u64::from(h) * u64::from(visible[0]) =>
        {
            [w, h]
        }
        _ => visible,
    }
}

/// The picture's screen rectangle `[x, y, width, height]`: the shape fitted whole into
/// `screen` and centred. Every site that draws the picture or something aligned to it
/// (blit, image-quality output, subtitles, interface text) uses this one rectangle.
pub fn rect(screen: [u32; 2], visible: [u32; 2], declared: Option<[u32; 2]>) -> [i32; 4] {
    let [dw, dh] = shape(visible, declared);
    let scale = (screen[0] as f64 / dw.max(1) as f64).min(screen[1] as f64 / dh.max(1) as f64);
    let w = (dw as f64 * scale).round() as i32;
    let h = (dh as f64 * scale).round() as i32;
    [(screen[0] as i32 - w) / 2, (screen[1] as i32 - h) / 2, w, h]
}

/// The visible pixel size stretched on one axis to the declared shape, keeping the height:
/// the picture as it is seen, for samplers that cut a part of it.
pub fn seen_size(visible: [u32; 2], declared: Option<[u32; 2]>) -> [u32; 2] {
    let [dw, dh] = shape(visible, declared);
    if [dw, dh] == visible {
        return visible;
    }
    let width = (f64::from(visible[1]) * f64::from(dw) / f64::from(dh)).round();
    [(width as u32).max(1), visible[1]]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fit every site used before the declared shape existed.
    fn old(screen: [u32; 2], video: [u32; 2]) -> [i32; 4] {
        let scale = (screen[0] as f64 / video[0].max(1) as f64)
            .min(screen[1] as f64 / video[1].max(1) as f64);
        let w = (video[0] as f64 * scale).round() as i32;
        let h = (video[1] as f64 * scale).round() as i32;
        [(screen[0] as i32 - w) / 2, (screen[1] as i32 - h) / 2, w, h]
    }

    #[test]
    fn the_declared_shape_sets_the_rectangle() {
        for (screen, visible, declared, expected) in [
            // Texhnolyze 01: 704x480 stored, 853:480 declared.
            ([2560, 1440], [704, 480], [853, 480], [0, 0, 2559, 1440]),
            ([1920, 1080], [704, 480], [853, 480], [0, 0, 1919, 1080]),
            // DVD 4:3 stored 720x480.
            ([2560, 1440], [720, 480], [4, 3], [320, 0, 1920, 1440]),
            // Anamorphic 16:9 DVD on a 4:3 screen: bars above and below.
            ([1600, 1200], [720, 480], [16, 9], [0, 150, 1600, 900]),
        ] {
            assert_eq!(rect(screen, visible, Some(declared)), expected);
        }
    }

    #[test]
    fn square_pixels_keep_the_old_rectangle() {
        let screens = [
            [2560, 1440],
            [1920, 1080],
            [1366, 768],
            [1600, 1200],
            [3840, 2160],
        ];
        let videos = [
            [1920, 1080],
            [1280, 720],
            [704, 480],
            [1918, 1036],
            [640, 360],
            [3840, 1608],
            [1, 1],
        ];
        for screen in screens {
            for video in videos {
                let before = old(screen, video);
                assert_eq!(rect(screen, video, None), before);
                // A declared shape equal to the pixels' ratio, in pixels or reduced.
                assert_eq!(rect(screen, video, Some(video)), before);
                let g = gcd(video[0], video[1]);
                assert_eq!(rect(screen, video, Some(video.map(|n| n / g))), before);
                assert_eq!(seen_size(video, Some(video.map(|n| n / g))), video);
            }
        }
        assert_eq!(
            rect([2560, 1440], [704, 480], Some([0, 480])),
            old([2560, 1440], [704, 480])
        );
    }

    #[test]
    fn the_seen_size_stretches_the_width() {
        assert_eq!(seen_size([704, 480], Some([853, 480])), [853, 480]);
        assert_eq!(seen_size([720, 480], Some([4, 3])), [640, 480]);
        assert_eq!(seen_size([720, 480], None), [720, 480]);
    }

    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
}
