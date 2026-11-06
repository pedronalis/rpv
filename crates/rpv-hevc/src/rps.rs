//! Short-term RPS decoding preserves both syntax flags and the derived POC deltas.
use super::syntax::{bounded, invalid};
use ash::vk::native as n;
use rpv_core::{Result, bits::BitReader};
#[derive(Clone, Debug)]
pub struct Rps {
    pub native: n::StdVideoH265ShortTermRefPicSet,
    pub deltas: Vec<(i32, bool)>,
    pub source_count: u8,
    pub native_complete: bool,
}
pub fn parse(r: &mut BitReader<'_>, sets: &[Rps], in_slice: bool) -> Result<Rps> {
    let mut raw = n::StdVideoH265ShortTermRefPicSet {
        flags: n::StdVideoH265ShortTermRefPicSetFlags {
            _bitfield_align_1: [],
            _bitfield_1: n::__BindgenBitfieldUnit::new([0; 1]),
            __bindgen_padding_0: [0; 3],
        },
        delta_idx_minus1: 0,
        use_delta_flag: 0,
        abs_delta_rps_minus1: 0,
        used_by_curr_pic_flag: 0,
        used_by_curr_pic_s0_flag: 0,
        used_by_curr_pic_s1_flag: 0,
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        num_negative_pics: 0,
        num_positive_pics: 0,
        delta_poc_s0_minus1: [0; 16],
        delta_poc_s1_minus1: [0; 16],
    };
    let mut deltas = Vec::new();
    let mut source_count = 0;
    let mut native_complete = true;
    let predicted = !sets.is_empty() && r.flag()?;
    raw.flags
        .set_inter_ref_pic_set_prediction_flag(u32::from(predicted));
    if predicted {
        let idx = if in_slice {
            bounded(r, (sets.len() - 1) as u32)?
        } else {
            0
        };
        raw.delta_idx_minus1 = idx;
        let old = &sets[sets.len() - 1 - idx as usize];
        source_count = old.deltas.len() as u8;
        let sign = r.flag()?;
        raw.flags.set_delta_rps_sign(u32::from(sign));
        let amount = bounded(r, 32767)?;
        raw.abs_delta_rps_minus1 = amount as u16;
        let shift = (amount as i32 + 1) * if sign { -1 } else { 1 };
        for j in 0..=old.deltas.len() {
            let used = r.flag()?;
            let keep = used || r.flag()?;
            if j < 16 {
                raw.used_by_curr_pic_flag |= (used as u16) << j;
                raw.use_delta_flag |= (keep as u16) << j;
            }
            if j >= 16 && (used || keep) {
                native_complete = false;
            }
            let poc = old
                .deltas
                .get(j)
                .map_or(0, |p| p.0)
                .checked_add(shift)
                .ok_or_else(|| invalid("HEVC RPS delta overflow"))?;
            if keep && poc != 0 {
                deltas.push((poc, used));
            }
        }
        if deltas.len() > 16 {
            return Err(invalid("HEVC RPS exceeds DPB"));
        }
        deltas.sort_by(|a, b| match (a.0 < 0, b.0 < 0) {
            (true, true) => b.0.cmp(&a.0),
            (false, false) => a.0.cmp(&b.0),
            (true, false) => std::cmp::Ordering::Less,
            _ => std::cmp::Ordering::Greater,
        });
    } else {
        let neg = bounded(r, 16)?;
        let pos = bounded(r, 16 - neg)?;
        for (count, sign) in [(neg, -1), (pos, 1)] {
            let mut poc = 0i32;
            for i in 0..count as usize {
                let d = bounded(r, 65535)?;
                let used = r.flag()?;
                poc = poc
                    .checked_add((d as i32 + 1) * sign)
                    .ok_or_else(|| invalid("HEVC RPS delta overflow"))?;
                deltas.push((poc, used));
                if sign < 0 {
                    raw.delta_poc_s0_minus1[i] = d as u16;
                    raw.used_by_curr_pic_s0_flag |= (used as u16) << i;
                } else {
                    raw.delta_poc_s1_minus1[i] = d as u16;
                    raw.used_by_curr_pic_s1_flag |= (used as u16) << i;
                }
            }
        }
    }
    raw.num_negative_pics = deltas.iter().filter(|p| p.0 < 0).count() as u8;
    raw.num_positive_pics = deltas.len() as u8 - raw.num_negative_pics;
    Ok(Rps {
        native: raw,
        deltas,
        source_count,
        native_complete,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn bytes(bits: &str) -> Vec<u8> {
        bits.as_bytes()
            .chunks(8)
            .map(|c| {
                let mut v = 0;
                for i in 0..8 {
                    v = (v << 1) | u8::from(c.get(i) == Some(&b'1'));
                }
                v
            })
            .collect()
    }
    #[test]
    fn explicit_and_predicted_rps_keep_poc_sign_order_and_usage() {
        let b = bytes("0110101101000111");
        let first = parse(&mut BitReader::new(&b), &[], false).unwrap();
        assert_eq!(first.deltas, vec![(-1, true), (-3, false), (3, true)]);
        let b = bytes("10110111");
        let second = parse(&mut BitReader::new(&b), &[first], false).unwrap();
        assert_eq!(second.deltas, vec![(-2, false), (1, true), (4, true)]);
        assert_eq!(
            (
                second.native.num_negative_pics,
                second.native.num_positive_pics,
                second.source_count
            ),
            (1, 2, 3)
        );
    }
    #[test]
    fn seventeenth_prediction_flag_is_marked_unrepresentable_in_stdvideo() {
        let mut old = parse(&mut BitReader::new(&[0xc0]), &[], false).unwrap();
        old.deltas = (1..=16).map(|i| (-i, false)).collect();
        let bits = format!("101{}1", "00".repeat(16));
        let b = bytes(&bits);
        let got = parse(&mut BitReader::new(&b), &[old], false).unwrap();
        assert_eq!(got.deltas, vec![(1, true)]);
        assert!(!got.native_complete);
    }
    #[test]
    fn rps_rejects_impossible_dpb_and_truncated_input() {
        let b = bytes("000010010");
        assert!(parse(&mut BitReader::new(&b), &[], false).is_err());
        assert!(parse(&mut BitReader::new(&[]), &[], false).is_err());
    }
}
