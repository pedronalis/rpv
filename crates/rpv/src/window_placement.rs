//! Restore a frameless Windows window in physical desktop pixels.
use rpv::controls::WindowGeometry;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event_loop::ActiveEventLoop;
use winit::monitor::MonitorHandle;
use winit::platform::windows::MonitorHandleExtWindows;
use winit::window::Window;

const MIN_SIZE: LogicalSize<u32> = LogicalSize::new(640, 360);

#[derive(Clone, Copy, Debug)]
struct Area {
    origin: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placement {
    pub position: PhysicalPosition<i32>,
    pub size: PhysicalSize<u32>,
}

impl Area {
    fn of(monitor: &MonitorHandle) -> Self {
        // winit exposes the entire monitor. Use rcWork to leave the taskbar free.
        #[repr(C)]
        #[derive(Default)]
        struct MonitorInfo {
            bytes: u32,
            monitor: [i32; 4],
            work: [i32; 4],
            flags: u32,
        }
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
        }
        let mut info = MonitorInfo {
            bytes: size_of::<MonitorInfo>() as u32,
            ..Default::default()
        };
        let mut area = Self {
            origin: monitor.position(),
            size: monitor.size(),
            scale: monitor.scale_factor(),
        };
        // SAFETY: the handle comes from winit and info is a writable MONITORINFO.
        if unsafe { GetMonitorInfoW(monitor.hmonitor(), &mut info) } != 0 {
            let [left, top, right, bottom] = info.work;
            if right > left && bottom > top {
                area.origin = PhysicalPosition::new(left, top);
                area.size = PhysicalSize::new(right.abs_diff(left), bottom.abs_diff(top));
            }
        }
        area
    }

    fn overlap(self, g: WindowGeometry) -> u64 {
        let (Some(x), Some(y)) = (g.x, g.y) else {
            return 0;
        };
        let length = |a: i32, n: u32, b: i32, m: u32| {
            let end = (i64::from(a) + i64::from(n)).min(i64::from(b) + i64::from(m));
            (end - i64::from(a.max(b))).max(0) as u64
        };
        length(x, g.width, self.origin.x, self.size.width)
            * length(y, g.height, self.origin.y, self.size.height)
    }

    fn fit(self, saved: Option<WindowGeometry>) -> Placement {
        let PhysicalSize { width, height } = self.size;
        let min = MIN_SIZE.to_physical::<u32>(self.scale);
        let mut size = LogicalSize::new(1280, 720).to_physical::<u32>(self.scale);
        let mut pos = None;
        if let Some(g) = saved
            && g.width <= width
            && g.height <= height
        {
            // inner_size() already included the monitor scale when the file was written.
            size = PhysicalSize::new(g.width, g.height);
            pos = g.x.zip(g.y);
        } else {
            // Leave room to grab the edges, even on a small or high-DPI screen.
            let factor = (0.85 * f64::from(width) / f64::from(size.width))
                .min(0.85 * f64::from(height) / f64::from(size.height))
                .min(1.0);
            size.width = (f64::from(size.width) * factor).round() as u32;
            size.height = (f64::from(size.height) * factor).round() as u32;
        }
        size.width = size.width.max(min.width).min(width);
        size.height = size.height.max(min.height).min(height);
        let place = |origin: i32, space: u32, offset: Option<i32>| {
            let start = i64::from(origin);
            let room = i64::from(space);
            offset
                .map_or(start + room / 2, i64::from)
                .clamp(start, start + room) as i32
        };
        Placement {
            size,
            position: PhysicalPosition::new(
                place(self.origin.x, width - size.width, pos.map(|p| p.0)),
                place(self.origin.y, height - size.height, pos.map(|p| p.1)),
            ),
        }
    }
}

fn controls_visible(
    areas: impl Iterator<Item = Area>,
    pos: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale: f64,
) -> bool {
    let (width, height) = rpv::ui::layout::window_controls_size((size.width, size.height), scale);
    let controls = WindowGeometry {
        x: Some(
            pos.x
                .saturating_add_unsigned(size.width.saturating_sub(width)),
        ),
        y: Some(pos.y),
        width,
        height,
    };
    // Work areas on an extended desktop are disjoint. The controls can span a seam.
    areas.map(|area| area.overlap(controls)).sum::<u64>() == u64::from(width) * u64::from(height)
}

fn choose(
    primary: Area,
    areas: impl Iterator<Item = Area>,
    saved: Option<WindowGeometry>,
) -> Placement {
    if let Some(g) = saved {
        let mut covered = 0;
        let best = areas
            .map(|area| {
                let overlap = area.overlap(g);
                covered += overlap;
                (area, overlap)
            })
            .max_by_key(|&(_, overlap)| overlap);
        if let Some((area, overlap)) = best
            && overlap > 0
        {
            let mut placement = area.fit(Some(g));
            // Keep a deliberate split across adjacent work areas. A gap,
            // a missing display or a size correction still needs the fit.
            if covered == u64::from(g.width) * u64::from(g.height)
                && placement.size == PhysicalSize::new(g.width, g.height)
                && let (Some(x), Some(y)) = (g.x, g.y)
            {
                placement.position = PhysicalPosition::new(x, y);
            }
            return placement;
        }
        // A disconnected monitor or a missing position should not discard a valid size.
        return primary.fit(Some(WindowGeometry {
            x: None,
            y: None,
            ..g
        }));
    }
    primary.fit(None)
}

/// A logical minimum is enforced again on each DPI change. It must fit even
/// the smallest work area, or Windows can refuse the requested dimensions.
pub(super) fn minimum_size(el: &ActiveEventLoop) -> LogicalSize<u32> {
    el.available_monitors().fold(MIN_SIZE, |min, monitor| {
        let area = Area::of(&monitor);
        let room = area.size.to_logical::<f64>(area.scale);
        LogicalSize::new(
            min.width.min(room.width.floor() as u32),
            min.height.min(room.height.floor() as u32),
        )
    })
}

pub(super) fn initial(el: &ActiveEventLoop, saved: Option<WindowGeometry>) -> Option<Placement> {
    let primary = el
        .primary_monitor()
        .or_else(|| el.available_monitors().next())?;
    Some(choose(
        Area::of(&primary),
        el.available_monitors().map(|m| Area::of(&m)),
        saved,
    ))
}

impl Placement {
    /// winit sets the size on the default monitor before moving to the saved
    /// monitor. WM_DPICHANGED may have rescaled it during that move. Correct it
    /// once while hidden, never inside a live DPI or resize event.
    pub fn apply(self, window: &Window) {
        if window.inner_size() != self.size {
            let _ = window.request_inner_size(self.size);
        }
        if window.outer_position().ok() != Some(self.position) {
            window.set_outer_position(self.position);
        }
    }
}

pub(super) fn dragging() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCapture() -> isize;
    }
    // SAFETY: read-only query for mouse capture on this event loop thread.
    unsafe { GetCapture() != 0 }
}

/// After a move to a smaller screen, only intervene if the window is too big
/// or no monitor shows its controls. Leave ordinary drags across displays alone.
pub(super) fn recover(window: &Window) {
    let (Some(monitor), Ok(pos)) = (window.current_monitor(), window.outer_position()) else {
        return;
    };
    let area = Area::of(&monitor);
    let size = window.inner_size();
    let factor = (f64::from(area.size.width) / f64::from(size.width))
        .min(f64::from(area.size.height) / f64::from(size.height))
        .min(1.0);
    if factor == 1.0
        && controls_visible(
            window.available_monitors().map(|m| Area::of(&m)),
            pos,
            size,
            window.scale_factor(),
        )
    {
        return;
    }
    area.fit(Some(WindowGeometry {
        x: Some(pos.x),
        y: Some(pos.y),
        width: (f64::from(size.width) * factor).round() as u32,
        height: (f64::from(size.height) * factor).round() as u32,
    }))
    .apply(window);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(x: i32, y: i32, width: u32, height: u32, scale: f64) -> Area {
        Area {
            origin: PhysicalPosition::new(x, y),
            size: PhysicalSize::new(width, height),
            scale,
        }
    }

    fn restore(width: u32, height: u32, x: i32, y: i32) -> Placement {
        let primary = screen(0, 0, 3840, 2088, 1.5);
        let left = screen(-1920, -15, 1920, 1032, 1.0);
        let below = screen(1016, 2160, 1920, 1032, 1.0);
        choose(
            primary,
            [primary, left, below].into_iter(),
            Some(WindowGeometry {
                width,
                height,
                x: Some(x),
                y: Some(y),
            }),
        )
    }

    #[test]
    fn first_open_and_minimum_are_scaled_once_and_fit_the_work_area() {
        let large = screen(0, 0, 3840, 2088, 1.5);
        let first = choose(large, [large].into_iter(), None);
        assert_eq!(first.size, PhysicalSize::new(1920, 1080));
        assert_eq!(first.position, PhysicalPosition::new(960, 504));
        assert_eq!(restore(640, 360, 0, 0).size, PhysicalSize::new(960, 540));
        let small = screen(0, 0, 1280, 720, 1.5);
        assert_eq!(small.fit(None).size, PhysicalSize::new(1088, 612));
        let tiny = screen(0, 0, 800, 450, 1.5);
        assert_eq!(tiny.fit(None).size, tiny.size);
    }

    #[test]
    fn a_fully_visible_window_reopens_across_the_seam_but_not_in_a_gap() {
        let split = restore(1280, 720, -1220, 120);
        assert_eq!(split.position, PhysicalPosition::new(-1220, 120));
        assert_eq!(split.size, PhysicalSize::new(1280, 720));
        // The left screen extends 15 px above the right. At -10 the
        // top-right corner is off-screen, so move back onto the left.
        assert_eq!(
            restore(1280, 720, -1220, -10).position,
            PhysicalPosition::new(-1280, -10)
        );
        // A gap through the middle also matters when the buttons are visible.
        assert_eq!(
            restore(1280, 720, 1200, 1900).position,
            PhysicalPosition::new(1200, 2160)
        );
    }

    #[test]
    fn repeated_restores_use_physical_pixels_even_at_150_percent() {
        for (x, y) in [(400, 220), (-1800, 0), (1120, 2300)] {
            let p = restore(1280, 720, x, y);
            assert_eq!(p.position, PhysicalPosition::new(x, y));
            assert_eq!(p.size, PhysicalSize::new(1280, 720));
            assert_eq!(
                restore(p.size.width, p.size.height, p.position.x, p.position.y),
                p
            );
        }
    }

    #[test]
    fn oversized_or_disconnected_windows_are_reachable() {
        let p = restore(7680, 4320, -6469, 274);
        assert_eq!(p.size, PhysicalSize::new(1920, 1080));
        assert_eq!(p.position, PhysicalPosition::new(960, 504));
        let p = restore(5786, 3281, -6184, 551);
        assert_eq!(p.size, PhysicalSize::new(1280, 720));
        assert_eq!(p.position, PhysicalPosition::new(-1600, 141));
        assert_eq!(
            restore(1280, 720, i32::MAX, i32::MIN).position,
            PhysicalPosition::new(1280, 684)
        );
    }

    #[test]
    fn partial_windows_fit_the_work_area_of_the_largest_overlap() {
        let p = restore(1280, 720, -900, 500);
        assert_eq!(p.position, PhysicalPosition::new(-1280, 297));
        let left = screen(-1920, -15, 1920, 1032, 1.0);
        assert!(controls_visible(
            [left].into_iter(),
            p.position,
            p.size,
            1.0
        ));
        assert!(!controls_visible(
            [left].into_iter(),
            PhysicalPosition::new(-900, 500),
            p.size,
            1.0
        ));
        let small = screen(0, 0, 800, 560, 1.0);
        let p = small.fit(None);
        assert!(p.size.width <= 800 && p.size.height <= 560);
    }

    #[test]
    fn visible_buttons_across_two_screens_do_not_force_a_move() {
        let left = screen(-1920, -15, 1920, 1032, 1.0);
        let right = screen(0, 0, 3840, 2088, 1.5);
        let size = PhysicalSize::new(1280, 720);
        let pos = PhysicalPosition::new(-1220, 120);
        assert!(!controls_visible([left].into_iter(), pos, size, 1.0));
        assert!(!controls_visible([right].into_iter(), pos, size, 1.0));
        assert!(controls_visible([left, right].into_iter(), pos, size, 1.0));
        let gap = PhysicalPosition::new(-1220, -10);
        assert!(!controls_visible([left, right].into_iter(), gap, size, 1.0));
    }
}
