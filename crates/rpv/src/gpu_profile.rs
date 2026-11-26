use super::*;
use std::io::Write;

const POINTS: usize = 7;

fn durations(ticks: [u64; POINTS], bits: u32, period: f32) -> [u64; POINTS - 1] {
    let mask = u64::MAX >> (64 - bits);
    std::array::from_fn(|i| {
        ((ticks[i + 1].wrapping_sub(ticks[i]) & mask) as f64 * period as f64).round() as u64
    })
}

pub(super) struct Profile {
    pool: vk::QueryPool,
    bits: u32,
    period: f32,
    pending: [Option<(u64, bool)>; FRAMES_IN_FLIGHT],
    /// The stage file, only under `RPV_GPU_PROFILE`; the timer runs without it.
    output: Option<std::io::BufWriter<std::fs::File>>,
    /// Smoothed device time of a draw that processed a new picture (the image graph's cost).
    picture_ns: Option<u64>,
}

/// `smoothed` moved an eighth of the way to `sample`: one slow draw (a card waking from its low
/// power state) does not decide alone.
fn smooth(smoothed: Option<u64>, sample: u64) -> u64 {
    smoothed.map_or(sample, |s| (s * 7 + sample) / 8)
}

impl Profile {
    pub(super) fn new(
        instance: &ash::Instance,
        device: &ash::Device,
        pdev: vk::PhysicalDevice,
        family: u32,
    ) -> Res<Option<Self>> {
        let path = std::env::var_os("RPV_GPU_PROFILE");
        let bits = unsafe { instance.get_physical_device_queue_family_properties(pdev) }
            [family as usize]
            .timestamp_valid_bits;
        if bits == 0 {
            if path.is_none() {
                return Ok(None);
            }
            return Err("graphics queue has no timestamp support".into());
        }
        let period = unsafe { instance.get_physical_device_properties(pdev) }
            .limits
            .timestamp_period;
        let output = match path {
            Some(path) => {
                let mut output = std::io::BufWriter::new(std::fs::File::create(path)?);
                writeln!(
                    output,
                    "seq,new_frame,upload_ns,yuv_ns,source_copy_ns,scale_ns,overlay_ns,present_copy_ns,total_ns"
                )?;
                Some(output)
            }
            None => None,
        };
        let pool = unsafe {
            device.create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count((FRAMES_IN_FLIGHT * POINTS) as u32),
                None,
            )?
        };
        Ok(Some(Self {
            pool,
            bits,
            period,
            pending: [None; FRAMES_IN_FLIGHT],
            output,
            picture_ns: None,
        }))
    }

    // The caller has waited for this slot's fence; never wait on a query in the frame loop.
    pub(super) fn collect(&mut self, device: &ash::Device, slot: usize) -> Res<()> {
        if let Some((seq, fresh)) = self.pending[slot].take() {
            let mut ticks = [0u64; POINTS];
            let read = unsafe {
                device.get_query_pool_results(
                    self.pool,
                    (slot * POINTS) as u32,
                    &mut ticks,
                    vk::QueryResultFlags::TYPE_64,
                )
            };
            let Some(output) = self.output.as_mut() else {
                // The timer alone never stops a draw: a reading not ready is skipped.
                if read.is_ok() && fresh {
                    let d = durations(ticks, self.bits, self.period);
                    self.picture_ns = Some(smooth(self.picture_ns, d.iter().sum()));
                }
                return Ok(());
            };
            read?;
            let d = durations(ticks, self.bits, self.period);
            if fresh {
                self.picture_ns = Some(smooth(self.picture_ns, d.iter().sum()));
            }
            writeln!(
                output,
                "{seq},{},{},{},{},{},{},{},{}",
                u8::from(fresh),
                d[0],
                d[1],
                d[2],
                d[3],
                d[4],
                d[5],
                d.iter().sum::<u64>()
            )?;
            output.flush()?;
        }
        Ok(())
    }

    /// The smoothed device time of a draw that processed a new picture, once one was read.
    pub(super) fn picture_ns(&self) -> Option<u64> {
        self.picture_ns
    }

    pub(super) fn begin(
        &mut self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        slot: usize,
        seq: u64,
        fresh: bool,
    ) {
        unsafe {
            device.cmd_reset_query_pool(cb, self.pool, (slot * POINTS) as u32, POINTS as u32);
        }
        self.pending[slot] = Some((seq, fresh));
        self.mark(device, cb, slot, 0);
    }

    pub(super) fn mark(
        &self,
        device: &ash::Device,
        cb: vk::CommandBuffer,
        slot: usize,
        point: usize,
    ) {
        unsafe {
            device.cmd_write_timestamp2(
                cb,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                self.pool,
                (slot * POINTS + point) as u32,
            );
        }
    }

    pub(super) fn destroy(mut self, device: &ash::Device) {
        for slot in 0..FRAMES_IN_FLIGHT {
            if let Err(e) = self.collect(device, slot) {
                eprintln!("rpv: GPU profile: {e}");
            }
        }
        unsafe {
            device.destroy_query_pool(self.pool, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_durations_respect_counter_wrap_and_timestamp_period() {
        assert_eq!(durations([250, 254, 2, 6, 10, 14, 18], 8, 2.5), [10; 6]);
    }

    #[test]
    fn full_width_counter_does_not_overflow_mask() {
        assert_eq!(durations([u64::MAX, 1, 3, 5, 7, 9, 11], 64, 1.0), [2; 6]);
    }
}
