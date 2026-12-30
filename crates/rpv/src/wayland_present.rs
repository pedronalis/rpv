//! Non-blocking per-surface `wp_presentation` scanout timestamp fallback for Wayland.
//!
//! Used ONLY when `VK_EXT_present_timing` is absent or does not expose a monotonic clock domain.
//! Shares winit's `wl_display` and `wl_surface` via `Backend::from_foreign_display` on a private
//! `EventQueue` polled on the main thread (zero extra threads).

use std::collections::VecDeque;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    protocol::{
        wl_registry::{self, WlRegistry},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};

const MAX_PENDING_FEEDBACKS: usize = 32;

/// True when `wp_presentation.clock_id` matches `CLOCK_MONOTONIC`.
pub fn wp_clock_is_monotonic(clk_id: u32) -> bool {
    clk_id == libc::CLOCK_MONOTONIC as u32
}

/// Converts a `wp_presentation_feedback.presented` `(tv_sec_hi, tv_sec_lo, tv_nsec)` triple into
/// monotonic nanoseconds, rejecting out-of-range `tv_nsec` or overflowing seconds.
pub fn wp_presented_to_monotonic_ns(tv_sec_hi: u32, tv_sec_lo: u32, tv_nsec: u32) -> Option<u64> {
    if tv_nsec >= 1_000_000_000 {
        return None;
    }
    let sec = ((tv_sec_hi as u64) << 32) | (tv_sec_lo as u64);
    sec.checked_mul(1_000_000_000)?
        .checked_add(u64::from(tv_nsec))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentFeedbackRow {
    pub seq: u64,
    pub actual_ns: u64,
    pub refresh_ns: u64,
}

#[derive(Default)]
struct State {
    presentation: Option<WpPresentation>,
    clock_id: Option<u32>,
    pending: usize,
    completed: VecDeque<PresentFeedbackRow>,
}

pub struct WaylandPresent {
    connection: Connection,
    queue: EventQueue<State>,
    surface: WlSurface,
    state: State,
}

impl WaylandPresent {
    /// Attaches `wp_presentation` to winit's `wl_display` and `wl_surface` on the main thread.
    ///
    /// Returns `None` if the compositor lacks `wp_presentation` or uses a non-monotonic clock.
    ///
    /// # Safety
    /// `display` and `surface` must be winit's live `wl_display` and `wl_surface`, and the
    /// returned [`WaylandPresent`] must be dropped before the window.
    pub unsafe fn attach(
        display: *mut std::ffi::c_void,
        surface: *mut std::ffi::c_void,
    ) -> Option<Self> {
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let connection = Connection::from_backend(backend);
        let mut queue = connection.new_event_queue();
        let mut state = State::default();
        connection.display().get_registry(&queue.handle(), ());
        // First roundtrip binds `wp_presentation`; second receives `clock_id`.
        queue.roundtrip(&mut state).ok()?;
        state.presentation.as_ref()?;
        queue.roundtrip(&mut state).ok()?;
        if !state.clock_id.is_some_and(wp_clock_is_monotonic) {
            if let Some(p) = state.presentation.take() {
                p.destroy();
            }
            let _ = connection.flush();
            return None;
        }
        let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
        let surface = WlSurface::from_id(&connection, id).ok()?;
        Some(Self {
            connection,
            queue,
            surface,
            state,
        })
    }

    /// Requests presentation feedback for `seq` immediately before `vkQueuePresentKHR`.
    pub fn request_feedback(&mut self, seq: u64) {
        if self.state.pending >= MAX_PENDING_FEEDBACKS {
            return;
        }
        let Some(presentation) = &self.state.presentation else {
            return;
        };
        let _ = presentation.feedback(&self.surface, &self.queue.handle(), seq);
        self.state.pending = self.state.pending.saturating_add(1);
        let _ = self.connection.flush();
    }

    /// Non-blocking drain of completed presentation feedback events on the main thread.
    pub fn poll(&mut self) -> Vec<PresentFeedbackRow> {
        let _ = self.queue.dispatch_pending(&mut self.state);
        if self.state.completed.is_empty() {
            Vec::new()
        } else {
            self.state.completed.drain(..).collect()
        }
    }
}

impl Drop for WaylandPresent {
    fn drop(&mut self) {
        if let Some(p) = self.state.presentation.take() {
            p.destroy();
        }
        let _ = self.connection.flush();
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == WpPresentation::interface().name
            && state.presentation.is_none()
        {
            state.presentation = Some(registry.bind(name, 1, qh, ()));
        }
    }
}

impl Dispatch<WpPresentation, ()> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, u64> for State {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        seq: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => {
                state.pending = state.pending.saturating_sub(1);
                if let Some(actual_ns) = wp_presented_to_monotonic_ns(tv_sec_hi, tv_sec_lo, tv_nsec)
                {
                    state.completed.push_back(PresentFeedbackRow {
                        seq: *seq,
                        actual_ns,
                        refresh_ns: u64::from(refresh),
                    });
                }
            }
            wp_presentation_feedback::Event::Discarded => {
                state.pending = state.pending.saturating_sub(1);
            }
            wp_presentation_feedback::Event::SyncOutput { .. } => {}
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_check_accepts_only_clock_monotonic() {
        assert!(wp_clock_is_monotonic(libc::CLOCK_MONOTONIC as u32));
        assert!(!wp_clock_is_monotonic(libc::CLOCK_REALTIME as u32));
        assert!(!wp_clock_is_monotonic(libc::CLOCK_MONOTONIC_RAW as u32));
    }

    #[test]
    fn presented_triple_converts_cleanly_and_rejects_invalid_nsec_or_overflow() {
        assert_eq!(
            wp_presented_to_monotonic_ns(0, 12, 345_678_901),
            Some(12_345_678_901)
        );
        let hi = 1u32;
        let lo = 5u32;
        let sec = (1u64 << 32) | 5u64;
        assert_eq!(
            wp_presented_to_monotonic_ns(hi, lo, 999_999_999),
            Some(sec * 1_000_000_000 + 999_999_999)
        );
        assert_eq!(wp_presented_to_monotonic_ns(0, 1, 1_000_000_000), None);
        assert_eq!(wp_presented_to_monotonic_ns(u32::MAX, u32::MAX, 0), None);
    }
}
