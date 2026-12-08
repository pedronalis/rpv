//! H.264/HEVC access-unit splitting.
//!
//! One PES payload may carry several access units (Blu-ray discs do this often). FFmpeg's full
//! parsers split at AUD and at the first slice of a new picture, and hold the last access unit
//! until the next PES, so this follows the same boundaries.

pub struct Splitter {
    hevc: bool,
    buf: Vec<u8>,
    /// Timestamps of the access unit starting at `buf[0]`.
    ts: (Option<i64>, Option<i64>),
    /// Timestamps of a PES whose first byte lies at this offset in `buf`.
    incoming: Option<(usize, Option<i64>, Option<i64>)>,
}

#[derive(Clone, Copy)]
struct Nal {
    start: usize,
    kind: u8,
    vcl: bool,
    first_slice: bool,
}

/// Upper bound for an access unit accumulated without a picture delimiter.
const MAX_AU_BUF: usize = 32 << 20;

impl Splitter {
    pub fn new(hevc: bool) -> Self {
        Self {
            hevc,
            buf: Vec::new(),
            ts: (None, None),
            incoming: None,
        }
    }

    pub fn feed(
        &mut self,
        data: &[u8],
        pts: Option<i64>,
        dts: Option<i64>,
        out: &mut Vec<(Vec<u8>, Option<i64>, Option<i64>)>,
    ) {
        if self.buf.len().saturating_add(data.len()) > MAX_AU_BUF {
            self.buf.clear();
            self.ts = (pts, dts);
            self.incoming = None;
            if data.len() > MAX_AU_BUF {
                return;
            }
        }
        let at = self.buf.len();
        if at == 0 {
            self.ts = (pts, dts);
        } else {
            self.incoming = Some((at, pts, dts));
        }
        self.buf.extend_from_slice(data);
        self.drain(false, out);
    }

    pub fn finish(&mut self, out: &mut Vec<(Vec<u8>, Option<i64>, Option<i64>)>) {
        self.drain(true, out);
        self.ts = (None, None);
        self.incoming = None;
    }

    fn drain(&mut self, final_au: bool, out: &mut Vec<(Vec<u8>, Option<i64>, Option<i64>)>) {
        let nals = self.nals();
        let mut cuts = Vec::new();
        let mut has_vcl = false;
        let mut candidate: Option<usize> = None;
        for nal in &nals {
            if nal.kind == if self.hevc { 35 } else { 9 } {
                // AUD starts a new access unit; preceding parameter sets belong to it as well.
                let start = candidate.take().unwrap_or(nal.start);
                if start > 0 && cuts.last().copied() != Some(start) {
                    cuts.push(start);
                }
                has_vcl = false;
                continue;
            }
            if nal.vcl {
                if nal.first_slice {
                    if has_vcl {
                        let start = candidate.take().unwrap_or(nal.start);
                        if start > 0 && cuts.last().copied() != Some(start) {
                            cuts.push(start);
                        }
                    }
                    has_vcl = true;
                } else if !has_vcl {
                    has_vcl = true;
                }
            } else if has_vcl
                && candidate.is_none()
                && (if self.hevc {
                    matches!(nal.kind, 32..=34 | 39)
                } else {
                    matches!(nal.kind, 6..=8)
                })
            {
                candidate = Some(nal.start);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        cuts.retain(|&cut| cut > 0 && cut < self.buf.len());

        let mut starts = Vec::with_capacity(cuts.len() + 1);
        starts.push(0);
        starts.extend(cuts);
        let keep_from = *starts.last().unwrap_or(&0);

        let ts_for = |from: usize,
                      ts: (Option<i64>, Option<i64>),
                      incoming: Option<(usize, Option<i64>, Option<i64>)>| {
            if from == 0 {
                ts
            } else if let Some((off, pts, dts)) = incoming
                && off == from
            {
                (pts, dts)
            } else {
                (None, None)
            }
        };

        let emit_until = if final_au {
            Some(starts.len() - 1)
        } else {
            starts.len().checked_sub(2)
        };
        if let Some(emit_until) = emit_until {
            for i in 0..=emit_until {
                let from = starts[i];
                let to = starts.get(i + 1).copied().unwrap_or(self.buf.len());
                if to > from {
                    let (pts, dts) = ts_for(from, self.ts, self.incoming);
                    out.push((self.buf[from..to].to_vec(), pts, dts));
                }
            }
        }

        if final_au {
            self.buf.clear();
            self.ts = (None, None);
            self.incoming = None;
            return;
        }
        let keep_ts = ts_for(keep_from, self.ts, self.incoming);
        if keep_from > 0 {
            self.buf.drain(..keep_from);
            self.incoming = match self.incoming {
                Some((off, pts, dts)) if off >= keep_from => Some((off - keep_from, pts, dts)),
                _ => None,
            };
        }
        self.ts = keep_ts;
    }

    fn nals(&self) -> Vec<Nal> {
        let mut positions = Vec::new();
        let mut at = 0;
        while at + 3 <= self.buf.len() {
            if self.buf[at] == 0 && self.buf[at + 1] == 0 && self.buf[at + 2] == 1 {
                positions.push((at, 3));
                at += 3;
            } else if at + 4 <= self.buf.len()
                && self.buf[at] == 0
                && self.buf[at + 1] == 0
                && self.buf[at + 2] == 0
                && self.buf[at + 3] == 1
            {
                positions.push((at, 4));
                at += 4;
            } else {
                at += 1;
            }
        }
        let mut nals = Vec::new();
        for (i, &(start, code)) in positions.iter().enumerate() {
            let header = start + code;
            if header >= self.buf.len() {
                break;
            }
            let end = positions
                .get(i + 1)
                .map(|&(at, _)| at)
                .unwrap_or(self.buf.len());
            let kind = if self.hevc {
                (self.buf[header] >> 1) & 0x3f
            } else {
                self.buf[header] & 0x1f
            };
            let vcl = if self.hevc {
                kind < 32
            } else {
                (1..=5).contains(&kind)
            };
            let first_slice = if vcl {
                if self.hevc {
                    header + 2 < end && (self.buf[header + 2] >> 7) & 1 == 1
                } else {
                    header + 1 < end && (self.buf[header + 1] >> 7) & 1 == 1
                }
            } else {
                false
            };
            nals.push(Nal {
                start,
                kind,
                vcl,
                first_slice,
            });
        }
        nals
    }
}
