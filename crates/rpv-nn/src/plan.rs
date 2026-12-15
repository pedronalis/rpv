//! Tensor shapes for a given input size and the activation buffer plan.
//! Layout the plan sizes for: row-major pixels, channels padded to a multiple of 4, one `vec4<f32>` per group
//! of 4 channels, index `(y * width + x) * ceil(C / 4) + c / 4`.
use crate::{Error, Model, Op, Operand, Result, int8::Forms, inv};

pub(crate) struct Layout {
    /// `[channels, height, width]` of every value (`0` is the input, `i + 1` the output of op `i`), before the
    /// final crop.
    pub shapes: Vec<[u32; 3]>,
    /// The model output after the final crop.
    pub output_shape: [u32; 3],
    /// Buffer index of the float form of every value (`usize::MAX`: none).
    pub buffer_of: Vec<usize>,
    /// Buffer index of the packed int8 form of every value (`usize::MAX`: none).
    pub packed_of: Vec<usize>,
    pub buffer_bytes: Vec<u64>,
    pub total_bytes: u64,
    pub luma_only: bool,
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
    #[cfg(test)]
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
    #[cfg(test)]
    pub(crate) fn plan(&self, size: [u32; 2], budget: u64) -> Result<Layout> {
        self.plan_with(size, budget, &Forms::floats(self))
    }

    /// [`Model::plan`] with the forms each value exists in.
    #[cfg(test)]
    pub(crate) fn plan_with(
        &self,
        [width, height]: [u32; 2],
        budget: u64,
        forms: &Forms,
    ) -> Result<Layout> {
        self.plan_with_input_pinned([width, height], budget, forms, false, false)
    }

    /// [`Model::plan_with`], optionally pinning buffer `0` (`keep_input`: input `0` is never recycled)
    /// and padding packed `v == 0` stride to `8 u32` (`32` bytes) for `LDG.E.128`.
    pub(crate) fn plan_with_input_pinned(
        &self,
        [width, height]: [u32; 2],
        budget: u64,
        forms: &Forms,
        keep_input: bool,
        pad_input_32: bool,
    ) -> Result<Layout> {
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
        if forms.luma_only {
            output_shape[0] = 1;
        }
        if self.crop_to_scale {
            output_shape[1] = output_shape[1].min(mul(height, self.scale)?);
            output_shape[2] = output_shape[2].min(mul(width, self.scale)?);
        }

        // Buffers: an object is one form of one value. An object never shares a buffer with an input of the
        // step that writes it, and the model output never shares one at all; a buffer is reused once the last
        // reader of its object has run. A packed object has one 32-bit word per quad.
        let n = self.nodes.len();
        struct Object {
            value: usize,
            packed: bool,
            bytes: u64,
            birth: usize,
            death: usize,
        }
        let mut readers_float: Vec<usize> = forms.producer.clone();
        let mut readers_packed = vec![0usize; n + 1];
        let mut packed_read = vec![false; n + 1];
        for (i, node) in self.nodes.iter().enumerate() {
            if forms.skipped[i] {
                continue;
            }
            for o in &node.inputs {
                if let Operand::Value(v) = o {
                    if forms.variant[i] && !forms.fin[i] {
                        readers_packed[*v] = i;
                        packed_read[*v] = true;
                    } else {
                        readers_float[*v] = i;
                    }
                }
            }
            // A folded tail reads its extra sources at the step of the convolution.
            if matches!(
                forms.tail[i].epi,
                crate::variant::Epi::Attn
                    | crate::variant::Epi::ResF
                    | crate::variant::Epi::Add
                    | crate::variant::Epi::AddY
            ) {
                for x in forms.tail[i].sources {
                    readers_float[x] = readers_float[x].max(i);
                }
            } else if forms.tail[i].epi == crate::variant::Epi::Shuffle2xAdd {
                let src_in = forms.tail[i].sources[0];
                readers_float[src_in] = readers_float[src_in].max(i);
            }
            if let Some((sources, _)) = forms.shuffle_add[i] {
                for x in sources {
                    readers_float[x] = readers_float[x].max(i);
                }
            }
        }
        let mut objects = Vec::new();
        for v in 0..=n {
            let birth = forms.producer[v];
            if forms.float[v] {
                // A float form the packing pass reads is read at the producing step.
                let d = if v == self.output || (v == 0 && keep_input) {
                    usize::MAX
                } else {
                    readers_float[v].max(birth)
                };
                let bytes = if forms.luma_only && v == self.output {
                    u64::from(shapes[v][1])
                        .checked_mul(u64::from(shapes[v][2]))
                        .and_then(|p| p.div_ceil(4).checked_mul(16))
                        .ok_or_else(|| inv("tensor too large"))?
                } else {
                    tensor_bytes(shapes[v])?
                };
                objects.push(Object {
                    value: v,
                    packed: false,
                    bytes,
                    birth,
                    death: d,
                });
            }
            if forms.packed[v].is_some() {
                let [c, h, w] = shapes[v];
                let cq = if v == 0 && pad_input_32 {
                    8
                } else {
                    c.div_ceil(4)
                };
                objects.push(Object {
                    value: v,
                    packed: true,
                    bytes: u64::from(h) * u64::from(w) * u64::from(cq) * 4,
                    birth,
                    death: if packed_read[v] {
                        readers_packed[v].max(birth)
                    } else {
                        birth
                    },
                });
            }
        }
        // The input stays first: nothing is born before step 0 with a smaller value index.
        objects.sort_by_key(|o| (o.birth, o.value, o.packed));
        let mut buffer_bytes: Vec<u64> = Vec::new();
        let mut buffer_of = vec![usize::MAX; n + 1];
        let mut packed_of = vec![usize::MAX; n + 1];
        let mut owner: Vec<usize> = vec![usize::MAX; objects.len()];
        let mut free: Vec<usize> = Vec::new();
        // The input is the first object and lives in buffer 0 before the first step (its packed form when an
        // int8-codes input is only read packed).
        buffer_bytes.push(objects[0].bytes);
        if objects[0].packed {
            packed_of[0] = 0;
        } else {
            buffer_of[0] = 0;
        }
        owner[0] = 0;
        let mut next = 1;
        for step in 0..n {
            while next < objects.len() && objects[next].birth == step {
                let o = &objects[next];
                // The model output always gets a buffer of its own (never recycled, never recycled into), so a
                // caller can read a frame's output while the next input is uploaded.
                let pick = if o.value == self.output && !o.packed {
                    None
                } else {
                    free.iter()
                        .copied()
                        .filter(|&b| buffer_bytes[b] >= o.bytes)
                        .min_by_key(|&b| buffer_bytes[b])
                        .or_else(|| free.iter().copied().max_by_key(|&b| buffer_bytes[b]))
                };
                let b = match pick {
                    Some(b) => {
                        free.retain(|&f| f != b);
                        buffer_bytes[b] = buffer_bytes[b].max(o.bytes);
                        b
                    }
                    None => {
                        buffer_bytes.push(o.bytes);
                        buffer_bytes.len() - 1
                    }
                };
                owner[next] = b;
                if o.packed {
                    packed_of[o.value] = b;
                } else {
                    buffer_of[o.value] = b;
                }
                next += 1;
            }
            free.extend(
                objects
                    .iter()
                    .zip(&owner)
                    .filter(|(o, b)| **b != usize::MAX && o.death == step)
                    .map(|(_, &b)| b),
            );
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
            packed_of,
            buffer_bytes,
            total_bytes,
            luma_only: forms.luma_only,
        })
    }
}
