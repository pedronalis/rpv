//! Tensor shapes for a given input size and the activation buffer plan.
//! Layout the plan sizes for: row-major pixels, channels padded to a multiple of 4, one `vec4<f32>` per group
//! of 4 channels, index `(y * width + x) * ceil(C / 4) + c / 4`.
use crate::{Error, Model, Op, Operand, Result, inv};

pub(crate) struct Layout {
    /// `[channels, height, width]` of every value (`0` is the input, `i + 1` the output of op `i`), before the
    /// final crop.
    pub shapes: Vec<[u32; 3]>,
    /// The model output after the final crop.
    pub output_shape: [u32; 3],
    /// Buffer index of every value.
    pub buffer_of: Vec<usize>,
    pub buffer_bytes: Vec<u64>,
    pub total_bytes: u64,
}

/// Bytes of one activation in the vec4 layout.
pub(crate) fn tensor_bytes([c, h, w]: [u32; 3]) -> Result<u64> {
    u64::from(h)
        .checked_mul(u64::from(w))
        .and_then(|p| p.checked_mul(u64::from(c).div_ceil(4) * 16))
        .ok_or_else(|| inv("tensor too large"))
}

fn mul(a: u32, b: u32) -> Result<u32> {
    a.checked_mul(b).ok_or_else(|| inv("tensor too large"))
}

impl Model {
    /// Step at which each value is last read (the output never dies, an unread value dies where it is made).
    pub(crate) fn death_steps(&self) -> Vec<usize> {
        let mut death: Vec<usize> = (0..=self.nodes.len())
            .map(|v| v.saturating_sub(1))
            .collect();
        for (i, n) in self.nodes.iter().enumerate() {
            for o in &n.inputs {
                if let Operand::Value(v) = o {
                    death[*v] = i;
                }
            }
        }
        death[self.output] = usize::MAX;
        death
    }

    /// Shapes and buffer plan for an input of `[width, height]`; an input the model cannot take or a total above
    /// `budget` is an error.
    pub(crate) fn plan(&self, [width, height]: [u32; 2], budget: u64) -> Result<Layout> {
        if width == 0 || height == 0 {
            return Err(inv("empty input"));
        }
        let mut shapes = vec![[self.input_channels, height, width]];
        for n in &self.nodes {
            let Operand::Value(a) = n.inputs[0] else {
                unreachable!()
            };
            let [c, h, w] = shapes[a];
            let s = match n.op {
                Op::Conv2d {
                    cout,
                    k,
                    stride,
                    pad,
                    dilation,
                    ..
                } => {
                    let eff = |d: u32| {
                        let span = u64::from(d) + 2 * u64::from(pad);
                        let kernel = u64::from(dilation) * (u64::from(k) - 1) + 1;
                        span.checked_sub(kernel)
                            .map(|v| (v / u64::from(stride) + 1) as u32)
                    };
                    match (eff(h), eff(w)) {
                        (Some(h), Some(w)) => [cout, h, w],
                        _ => return Err(inv("Conv2d: input smaller than the kernel")),
                    }
                }
                Op::PixelShuffle { r } => [
                    c / (u32::from(r) * u32::from(r)),
                    mul(h, r.into())?,
                    mul(w, r.into())?,
                ],
                Op::PixelUnshuffle { r } => {
                    let r = u32::from(r);
                    let (ph, pw) = ((r - h % r) % r, (r - w % r) % r);
                    if (ph > 0 && h <= ph) || (pw > 0 && w <= pw) {
                        return Err(inv(
                            "PixelUnshuffle: dimension not larger than its reflection pad",
                        ));
                    }
                    [c * r * r, h.div_ceil(r), w.div_ceil(r)]
                }
                Op::Act(_) | Op::Add | Op::Mul | Op::Concat => [c, h, w],
            };
            let s = if let Op::Concat = n.op {
                let mut total = 0;
                for o in &n.inputs {
                    let Operand::Value(v) = o else { unreachable!() };
                    if shapes[*v][1..] != s[1..] {
                        return Err(inv("Concat: spatial sizes differ"));
                    }
                    total += shapes[*v][0];
                }
                [total, h, w]
            } else {
                s
            };
            if matches!(n.op, Op::Add | Op::Mul)
                && let Some(&Operand::Value(b)) = n.inputs.get(1)
                && shapes[b] != shapes[a]
            {
                return Err(inv("Add/Mul: activations differ in shape"));
            }
            shapes.push(s);
        }
        let mut output_shape = shapes[self.output];
        if self.crop_to_scale {
            output_shape[1] = output_shape[1].min(mul(height, self.scale)?);
            output_shape[2] = output_shape[2].min(mul(width, self.scale)?);
        }

        // Buffers: an op's output never shares a buffer with its inputs, and the model output never shares one at
        // all; a buffer is reused once the last
        // reader of its value has run.
        let death = self.death_steps();
        let bytes: Vec<u64> = shapes
            .iter()
            .map(|&s| tensor_bytes(s))
            .collect::<Result<_>>()?;
        let mut buffer_bytes = vec![bytes[0]];
        let mut buffer_of = vec![0usize];
        let mut free: Vec<usize> = Vec::new();
        for step in 0..self.nodes.len() {
            let v = step + 1;
            let need = bytes[v];
            // The model output always gets a buffer of its own (never recycled, never recycled into), so a
            // caller can read a frame's output while the next input is uploaded.
            let pick = if v == self.output {
                None
            } else {
                free.iter()
                    .copied()
                    .filter(|&b| buffer_bytes[b] >= need)
                    .min_by_key(|&b| buffer_bytes[b])
                    .or_else(|| free.iter().copied().max_by_key(|&b| buffer_bytes[b]))
            };
            let b = match pick {
                Some(b) => {
                    free.retain(|&f| f != b);
                    buffer_bytes[b] = buffer_bytes[b].max(need);
                    b
                }
                None => {
                    buffer_bytes.push(need);
                    buffer_bytes.len() - 1
                }
            };
            buffer_of.push(b);
            free.extend((0..=v).filter(|&u| death[u] == step).map(|u| buffer_of[u]));
        }
        let total_bytes = buffer_bytes
            .iter()
            .try_fold(0u64, |a, &b| a.checked_add(b))
            .unwrap_or(u64::MAX);
        if total_bytes > budget {
            return Err(Error::TooLarge {
                needed: total_bytes,
                budget,
            });
        }
        Ok(Layout {
            shapes,
            output_shape,
            buffer_of,
            buffer_bytes,
            total_bytes,
        })
    }
}
