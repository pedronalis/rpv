//! Output timestamps of pictures without pts, like FFmpeg's best effort.
//!
//! FFmpeg outputs one picture per access unit once its reorder depth is
//! held, stamped with the dts of the access unit decoded then; the k-th
//! output therefore carries the dts of the (k + depth)-th decoded picture.
//! Where that access unit does not exist yet (a picture output earlier than
//! FFmpeg would, or drained at the end, where FFmpeg has no timestamp) the
//! decoded dts continue at their last spacing. AVI carries only dts; later
//! access units of a TS PES carry neither (0, as FFmpeg's NOPTS).

use std::collections::VecDeque;

#[derive(Clone, Debug, Default)]
pub struct BestEffort {
    /// dts of the decoded pictures from the next output on.
    dts: VecDeque<Option<i64>>,
    /// The last two dts decoded, newest first, for the spacing.
    recent: [Option<i64>; 2],
    /// Reorder depth: pictures held before the first output.
    pub depth: usize,
}

impl BestEffort {
    /// A picture was decoded from an access unit with this dts.
    pub fn decoded(&mut self, dts: Option<i64>) {
        // Bounded like a DPB: an output missing for many pictures realigns.
        if self.dts.len() > 64 {
            self.dts.pop_front();
        }
        self.dts.push_back(dts);
        if dts.is_some() {
            self.recent = [dts, self.recent[0]];
        }
    }
    /// Timestamp of the `ahead`-th next output (0 for the next one).
    pub fn stamp(&self, ahead: usize) -> i64 {
        let index = self.depth + ahead;
        if let Some(dts) = self.dts.get(index) {
            return dts.unwrap_or(0);
        }
        let beyond = (index + 1 - self.dts.len()) as i64;
        match self.recent {
            [Some(last), Some(before)] => {
                last.saturating_add(last.saturating_sub(before).saturating_mul(beyond))
            }
            [Some(last), None] => last,
            _ => 0,
        }
    }
    /// The next picture was output.
    pub fn output(&mut self) {
        self.dts.pop_front();
    }
    pub fn reset(&mut self) {
        self.dts.clear();
        self.recent = [None; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outputs_take_the_dts_depth_pictures_later_then_continue_its_spacing() {
        let mut clock = BestEffort {
            depth: 2,
            ..Default::default()
        };
        let mut out = Vec::new();
        for dts in 0..5 {
            clock.decoded(Some(dts * 10));
            if dts >= 2 {
                out.push(clock.stamp(0));
                clock.output();
            }
        }
        assert_eq!(clock.stamp(1), 60);
        while !clock.dts.is_empty() {
            out.push(clock.stamp(0));
            clock.output();
        }
        assert_eq!(out, [20, 30, 40, 50, 60]);
        // An access unit without dts gives 0, as FFmpeg's NOPTS.
        clock.depth = 0;
        clock.decoded(None);
        assert_eq!(clock.stamp(0), 0);
    }
}
