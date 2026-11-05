//! Read only the reorder depth needed to recover DTS absent from Matroska.
use rpv_core::Codec;
struct Bits {
    data: Vec<u8>,
    at: usize,
}
impl Bits {
    fn new(data: &[u8]) -> Self {
        let mut out = Vec::new();
        let mut zeros = 0;
        for &b in data {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            out.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        Self { data: out, at: 0 }
    }
    fn u(&mut self, n: usize) -> Option<u32> {
        if n > 32 || self.at.checked_add(n)? > self.data.len() * 8 {
            return None;
        }
        let mut value = 0;
        for _ in 0..n {
            value = (value << 1) | ((self.data[self.at / 8] >> (7 - self.at % 8)) & 1) as u32;
            self.at += 1;
        }
        Some(value)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        if self.at.checked_add(n)? > self.data.len() * 8 {
            return None;
        }
        self.at += n;
        Some(())
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 30 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.u(zeros)?)
    }
    fn se(&mut self) -> Option<i32> {
        let n = self.ue()? as i32;
        Some(if n & 1 == 0 { -n / 2 } else { (n + 1) / 2 })
    }
}
pub fn depth(codec: &Codec, extra: &[u8]) -> Option<usize> {
    if *codec == Codec::Hevc {
        let mut at = 23;
        for _ in 0..*extra.get(22)? {
            let kind = extra.get(at)? & 63;
            let count = u16::from_be_bytes(extra.get(at + 1..at + 3)?.try_into().ok()?) as usize;
            at += 3;
            for _ in 0..count {
                let len = u16::from_be_bytes(extra.get(at..at + 2)?.try_into().ok()?) as usize;
                at += 2;
                let nal = extra.get(at..at + len)?;
                at += len;
                if kind == 33 {
                    return hevc(nal);
                }
            }
        }
    } else if *codec == Codec::H264 {
        let mut at = 6;
        for _ in 0..(*extra.get(5)? & 31) {
            let len = u16::from_be_bytes(extra.get(at..at + 2)?.try_into().ok()?) as usize;
            at += 2;
            let nal = extra.get(at..at + len)?;
            at += len;
            if nal.first()? & 31 == 7 {
                return h264(nal);
            }
        }
    }
    Some(0)
}
fn hevc(nal: &[u8]) -> Option<usize> {
    let mut b = Bits::new(nal.get(2..)?);
    b.skip(4)?;
    let layers = b.u(3)? as usize;
    b.skip(1 + 96)?;
    let mut profile = [false; 8];
    let mut level = [false; 8];
    for i in 0..layers {
        profile[i] = b.u(1)? != 0;
        level[i] = b.u(1)? != 0;
    }
    if layers > 0 {
        b.skip((8 - layers) * 2)?;
    }
    for i in 0..layers {
        if profile[i] {
            b.skip(88)?;
        }
        if level[i] {
            b.skip(8)?;
        }
    }
    b.ue()?;
    let chroma = b.ue()?;
    if chroma == 3 {
        b.skip(1)?;
    }
    b.ue()?;
    b.ue()?;
    if b.u(1)? != 0 {
        for _ in 0..4 {
            b.ue()?;
        }
    }
    b.ue()?;
    b.ue()?;
    b.ue()?;
    let all = b.u(1)? != 0;
    let mut reorder = 0;
    for _ in if all { 0 } else { layers }..=layers {
        b.ue()?;
        reorder = reorder.max(b.ue()?);
        b.ue()?;
    }
    Some(reorder as usize)
}
fn h264(nal: &[u8]) -> Option<usize> {
    let mut b = Bits::new(nal.get(1..)?);
    let profile = b.u(8)?;
    let constraints = b.u(8)?;
    let level = b.u(8)?;
    b.ue()?;
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = b.ue()?;
        if chroma == 3 {
            b.skip(1)?;
        }
        b.ue()?;
        b.ue()?;
        b.skip(1)?;
        if b.u(1)? != 0 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if b.u(1)? != 0 {
                    let mut last = 8i32;
                    let mut next = 8i32;
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + b.se()? + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    b.ue()?;
    let poc = b.ue()?;
    if poc == 0 {
        b.ue()?;
    } else if poc == 1 {
        b.skip(1)?;
        b.se()?;
        b.se()?;
        let count = b.ue()?;
        if count > 256 {
            return None;
        }
        for _ in 0..count {
            b.se()?;
        }
    }
    let refs = b.ue()?;
    b.skip(1)?;
    let width = b.ue()? + 1;
    let height = b.ue()? + 1;
    let frame = b.u(1)?;
    if frame == 0 {
        b.skip(1)?;
    }
    b.skip(1)?;
    if b.u(1)? != 0 {
        for _ in 0..4 {
            b.ue()?;
        }
    }
    let default = if profile == 66 || constraints & 0x10 != 0 {
        0
    } else {
        let max_dpb = match level {
            0..=10 => 396,
            11 => 900,
            12..=20 => 2376,
            21 => 4752,
            22..=30 => 8100,
            31 => 18000,
            32 => 20480,
            40..=41 => 32768,
            42 => 34816,
            50 => 110400,
            _ => 184320,
        };
        (max_dpb / (width.checked_mul(height)?.checked_mul(2 - frame)?))
            .min(16)
            .max(refs)
    };
    if b.u(1)? == 0 {
        return Some(default as usize);
    }
    if b.u(1)? != 0 {
        let aspect = b.u(8)?;
        if aspect == 255 {
            b.skip(32)?;
        }
    }
    if b.u(1)? != 0 {
        b.skip(1)?;
    }
    if b.u(1)? != 0 {
        b.skip(4)?;
        if b.u(1)? != 0 {
            b.skip(24)?;
        }
    }
    if b.u(1)? != 0 {
        b.ue()?;
        b.ue()?;
    }
    if b.u(1)? != 0 {
        b.skip(65)?;
    }
    let nal_hrd = b.u(1)? != 0;
    if nal_hrd {
        hrd(&mut b)?;
    }
    let vcl_hrd = b.u(1)? != 0;
    if vcl_hrd {
        hrd(&mut b)?;
    }
    if nal_hrd || vcl_hrd {
        b.skip(1)?;
    }
    b.skip(1)?;
    if b.u(1)? != 0 {
        b.skip(1)?;
        b.ue()?;
        b.ue()?;
        b.ue()?;
        b.ue()?;
        return Some(b.ue()? as usize);
    }
    let _ = chroma;
    Some(default as usize)
}
fn hrd(b: &mut Bits) -> Option<()> {
    let count = b.ue()? + 1;
    if count > 32 {
        return None;
    }
    b.skip(8)?;
    for _ in 0..count {
        b.ue()?;
        b.ue()?;
        b.skip(1)?;
    }
    b.skip(20)
}
