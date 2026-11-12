//! Reference picture list construction (spec clauses 8.2.4.1 to 8.2.4.3)
//! for progressive frames: initial ordering by picture number or picture
//! order count and the modification syntax of Table 7-7.

use rpv_core::{Error, Result};
use rpv_h264::syntax::{Slice, Sps};

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 ref lists: {s}"))
}

/// One reference picture of the current picture as the parser reports it.
/// `frame_num` is the raw `frame_num` for short-term references and the
/// long-term frame index for long-term ones.
#[derive(Clone, Copy)]
pub struct RefMeta {
    pub slot: u8,
    pub frame_num: u16,
    pub long: Option<u32>,
    pub poc: i32,
    pub missing: bool,
}

/// An entry of a constructed reference list: an index into the reference
/// metadata array, or `None` for "no reference picture".
pub type Entry = Option<u32>;

/// `FrameNumWrap` of a short-term reference (equation 8-27); for frames the
/// picture number `PicNum` equals `FrameNumWrap` (equation 8-28).
fn pic_num(meta: &RefMeta, curr_frame_num: u16, max_frame_num: u32) -> i32 {
    if meta.frame_num > curr_frame_num {
        meta.frame_num as i32 - max_frame_num as i32
    } else {
        meta.frame_num as i32
    }
}

/// Initial RefPicList0 for P slices in frames (clause 8.2.4.2.1): short-term
/// references by descending PicNum, then long-term by ascending index.
fn initial_p(refs: &[RefMeta], curr_frame_num: u16, max_frame_num: u32) -> Vec<Entry> {
    let mut short: Vec<u32> = refs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.long.is_none())
        .map(|(i, _)| i as u32)
        .collect();
    short.sort_by_key(|&i| {
        std::cmp::Reverse(pic_num(&refs[i as usize], curr_frame_num, max_frame_num))
    });
    let mut long: Vec<u32> = refs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.long.is_some())
        .map(|(i, _)| i as u32)
        .collect();
    long.sort_by_key(|&i| refs[i as usize].long);
    short.extend(long);
    short.into_iter().map(Some).collect()
}

/// Initial RefPicList0 and RefPicList1 for B slices in frames
/// (clause 8.2.4.2.3): list 0 starts with the short-term references before
/// the current picture in descending POC order and appends the rest in
/// ascending order; list 1 starts with the ones after the current picture
/// in ascending order and appends the rest in descending order. Long-term
/// references follow by ascending index. Non-existing frames are excluded
/// when `poc_type == 0`.
fn initial_b(refs: &[RefMeta], curr_poc: i32, poc_type: u32, list: usize) -> Vec<Entry> {
    let usable = |i: usize| !(poc_type == 0 && refs[i].missing);
    let mut past: Vec<u32> = Vec::new();
    let mut future: Vec<u32> = Vec::new();
    for (i, r) in refs.iter().enumerate() {
        if r.long.is_none() && usable(i) {
            if r.poc < curr_poc {
                past.push(i as u32);
            } else {
                future.push(i as u32);
            }
        }
    }
    past.sort_by_key(|&i| std::cmp::Reverse(refs[i as usize].poc));
    future.sort_by_key(|&i| refs[i as usize].poc);
    let mut out = if list == 0 {
        past.into_iter().chain(future).collect::<Vec<u32>>()
    } else {
        future.into_iter().chain(past).collect::<Vec<u32>>()
    };
    let mut long: Vec<u32> = refs
        .iter()
        .enumerate()
        .filter(|(i, r)| r.long.is_some() && usable(*i))
        .map(|(i, _)| i as u32)
        .collect();
    long.sort_by_key(|&i| refs[i as usize].long);
    out.extend(long);
    out.into_iter().map(Some).collect()
}

/// Applies one slice's reference list modification instructions
/// (clauses 8.2.4.3.1 and 8.2.4.3.2) to an initial list of `size` entries.
/// A picture that is not found leaves "no reference picture" at the slot,
/// matching the software oracle's concealment of broken streams.
fn modify(
    list: &mut Vec<Entry>,
    refs: &[RefMeta],
    instructions: &[(u32, u32)],
    size: usize,
    curr_frame_num: u16,
    max_frame_num: u32,
) {
    let max_pic_num = max_frame_num as i32;
    let curr_pic_num = curr_frame_num as i32;
    let mut pic_num_pred = curr_pic_num;
    list.resize(size + 1, None);
    for (ref_idx, &(op, arg)) in instructions.iter().enumerate() {
        if ref_idx > size {
            return;
        }
        // The comparison key of the moved picture for the duplicate removal
        // (PicNumF / LongTermPicNumF in equations 8-37 and 8-38).
        let (target, moved_key) = match op {
            0 | 1 => {
                let diff = arg as i32 + 1;
                let unwrapped = if op == 0 {
                    pic_num_pred - diff
                } else {
                    pic_num_pred + diff
                };
                // Equations 8-34/8-35 wrap around MaxPicNum; equation 8-36
                // subtracts it again above CurrPicNum.
                let no_wrap = if unwrapped < 0 {
                    unwrapped + max_pic_num
                } else if unwrapped >= max_pic_num {
                    unwrapped - max_pic_num
                } else {
                    unwrapped
                };
                pic_num_pred = no_wrap;
                let pic_num_lx = if no_wrap > curr_pic_num {
                    no_wrap - max_pic_num
                } else {
                    no_wrap
                };
                (
                    refs.iter().position(|r| {
                        r.long.is_none() && pic_num(r, curr_frame_num, max_frame_num) == pic_num_lx
                    }),
                    pic_num_lx,
                )
            }
            _ => (refs.iter().position(|r| r.long == Some(arg)), arg as i32),
        };
        // Shift the remaining entries up (equations 8-37 and 8-38) and drop
        // duplicates of the moved picture.
        for c_idx in (ref_idx + 1..list.len()).rev() {
            list[c_idx] = list[c_idx - 1];
        }
        list[ref_idx] = target.map(|t| t as u32);
        let ref_idx = ref_idx + 1;
        let mut n_idx = ref_idx;
        for c_idx in ref_idx..list.len() {
            let duplicate = list[c_idx].is_some_and(|e| {
                let r = &refs[e as usize];
                if op == 2 {
                    r.long.is_some_and(|l| l as i32 == moved_key)
                } else {
                    // PicNumF of a long-term entry is MaxPicNum, which can
                    // never equal the moved short-term picture number.
                    r.long.is_none() && pic_num(r, curr_frame_num, max_frame_num) == moved_key
                }
            });
            if !duplicate {
                list[n_idx] = list[c_idx];
                n_idx += 1;
            }
        }
    }
    list.truncate(size);
}

/// Builds the reference picture lists of one slice (clause 8.2.4). Returns
/// `(list0, list1)`; list 1 is empty for P slices. Entries that end up
/// without a reference picture fall back to the first entry of the
/// initial list, the concealment the software oracle applies.
pub fn build_lists(
    sps: &Sps,
    slice: &Slice,
    refs: &[RefMeta],
    curr_poc: i32,
) -> Result<(Vec<Entry>, Vec<Entry>)> {
    if refs.is_empty() {
        return Err(invalid("no reference picture for an inter slice"));
    }
    let max_frame_num = 1u32 << sps.log2_frame_num;
    let size0 = slice.active_refs[0] as usize;
    let mut list0 = if slice.kind == 1 {
        initial_b(refs, curr_poc, sps.poc_type, 0)
    } else {
        initial_p(refs, slice.frame_num, max_frame_num)
    };
    let mut list1 = Vec::new();
    if slice.kind == 1 {
        list1 = initial_b(refs, curr_poc, sps.poc_type, 1);
        // The software oracle switches the first two entries of list 1
        // when both lists are built identically (every entry the same
        // picture, more than one entry) — which happens exactly when a B
        // slice has no future references, so list 0 (past descending then
        // future) and list 1 (future then past descending) collapse to the
        // same sequence. The switch runs on the full initial lists and
        // before the reference list modification, which can move its own
        // picture to index 0 afterwards (HCMP1_HHI_A: the trailing B
        // POC 496 overrides the switch back, the final POC 498 keeps the
        // switched POC 492 in L1[0] while the spec alone would keep 496).
        if list0.len() == list1.len() && list1.len() > 1 && list0 == list1 {
            list1.swap(0, 1);
        }
    }
    let default0 = list0.first().copied().flatten();
    if !slice.modifications[0].is_empty() || list0.len() != size0 {
        modify(
            &mut list0,
            refs,
            &slice.modifications[0],
            size0,
            slice.frame_num,
            max_frame_num,
        );
    }
    let default = default0.unwrap_or(0);
    for entry in &mut list0 {
        if entry.is_none() {
            *entry = Some(default);
        }
    }
    if slice.kind == 1 {
        let size1 = slice.active_refs[1] as usize;
        let default1 = list1.first().copied().flatten().unwrap_or(default);
        if !slice.modifications[1].is_empty() || list1.len() != size1 {
            modify(
                &mut list1,
                refs,
                &slice.modifications[1],
                size1,
                slice.frame_num,
                max_frame_num,
            );
        }
        for entry in &mut list1 {
            if entry.is_none() {
                *entry = Some(default1);
            }
        }
    }
    Ok((list0, list1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sps() -> Sps {
        let mut s = rpv_h264::syntax::parse_sps(&[
            0x67, 0x42, 0xc0, 0x0c, 0xda, 0x05, 0x06, 0x7e, 0x7c, 0x04, 0x40, 0, 0, 0xfa, 0x40, 0,
            0x2e, 0xe0, 0x03, 0xc5, 0x0a, 0xa8,
        ])
        .unwrap();
        s.poc_type = 2;
        s.log2_frame_num = 4;
        s
    }

    fn slice(kind: u32) -> Slice {
        Slice {
            first_mb: 0,
            kind,
            pps_id: 0,
            frame_num: 0,
            field: false,
            bottom: false,
            idr: false,
            idr_id: 0,
            reference: true,
            poc_lsb: 0,
            delta_bottom: 0,
            delta: [0; 2],
            no_prior_output: false,
            long_term: false,
            adaptive: false,
            mmco: Vec::new(),
            modifications: [Vec::new(), Vec::new()],
            active_refs: [1; 2],
            direct_spatial: false,
            init_idc: 0,
            weights: None,
            qp_delta: 0,
            disable_deblock: 0,
            alpha_offset: 0,
            beta_offset: 0,
            header_bits: 0,
        }
    }

    fn refs(spec: &[(u16, i32, Option<u32>)]) -> Vec<RefMeta> {
        spec.iter()
            .map(|&(frame_num, poc, long)| RefMeta {
                slot: frame_num as u8,
                frame_num,
                long,
                poc,
                missing: false,
            })
            .collect()
    }

    fn frame_nums(list: &[Entry], meta: &[RefMeta]) -> Vec<u16> {
        list.iter()
            .map(|e| meta[e.unwrap() as usize].frame_num)
            .collect()
    }

    #[test]
    fn p_lists_order_short_term_by_descending_pic_num_then_long_term() {
        // The example of clause 8.2.4.2.1: PicNum 303, 302, 300 with
        // long-term indices 0 and 3.
        let meta = refs(&[
            (300, 0, None),
            (303, 0, None),
            (302, 0, None),
            (1, 0, Some(3)),
            (2, 0, Some(0)),
        ]);
        let mut s = slice(0);
        s.frame_num = 303;
        s.active_refs = [5; 2];
        let (list0, _) = build_lists(&sps(), &s, &meta, 0).unwrap();
        assert_eq!(frame_nums(&list0, &meta), vec![303, 302, 300, 2, 1]);
        let longs: Vec<u32> = list0[3..]
            .iter()
            .map(|e| meta[e.unwrap() as usize].long.unwrap())
            .collect();
        assert_eq!(longs, [0, 3]);
    }

    #[test]
    fn p_lists_wrap_frame_num_around_max() {
        // MaxFrameNum 16: the current frame_num 0 comes right after a wrap,
        // so frame_num 15 is the most recent reference (equation 8-27 wraps
        // it to -1), 14 the next, and 2/1 are the oldest (pre-wrap).
        let meta = refs(&[(2, 0, None), (15, 0, None), (1, 0, None), (14, 0, None)]);
        let mut s = slice(0);
        s.frame_num = 0;
        s.active_refs = [4; 2];
        let (list0, _) = build_lists(&sps(), &s, &meta, 0).unwrap();
        assert_eq!(frame_nums(&list0, &meta), vec![15, 14, 2, 1]);
    }

    #[test]
    fn b_lists_split_by_poc_around_the_current_picture() {
        let meta = refs(&[
            (3, 6, None),
            (2, 4, None),
            (1, -4, None),
            (0, -2, None),
            (5, 8, None),
        ]);
        let mut s = slice(1);
        s.active_refs = [5; 2];
        let (list0, list1) = build_lists(&sps(), &s, &meta, 0).unwrap();
        let pocs =
            |l: &[Entry]| -> Vec<i32> { l.iter().map(|e| meta[e.unwrap() as usize].poc).collect() };
        // List 0: past descending, then future ascending. List 1: future
        // ascending, then past descending.
        assert_eq!(pocs(&list0), vec![-2, -4, 4, 6, 8]);
        assert_eq!(pocs(&list1), vec![4, 6, 8, -2, -4]);
    }

    #[test]
    fn identical_b_lists_swap_their_first_two_entries() {
        // Both lists contain only past references, so list 0 is the reverse
        // of list 1 without the switch; with it, the first two swap.
        let meta = refs(&[(0, -2, None), (1, -4, None)]);
        let mut s = slice(1);
        s.active_refs = [2; 2];
        let (list0, list1) = build_lists(&sps(), &s, &meta, 0).unwrap();
        assert_eq!(list0[0], list1[1]);
        assert_eq!(list0[1], list1[0]);
        assert_eq!(list0, list1.iter().copied().rev().collect::<Vec<_>>());
    }

    #[test]
    fn identical_b_lists_switch_before_the_active_count_truncates() {
        // The oracle switches the first two list 1 entries on the full
        // initial lists, so it happens even when only one reference is
        // active (HCMP1_HHI_A's final B frame: L1[0] is the second
        // past picture, not the first).
        let meta = refs(&[(0, -2, None), (1, -4, None)]);
        let mut s = slice(1);
        s.active_refs = [1; 2];
        let (list0, list1) = build_lists(&sps(), &s, &meta, 0).unwrap();
        assert_eq!(frame_nums(&list0, &meta), vec![0]);
        assert_eq!(frame_nums(&list1, &meta), vec![1]);
    }

    #[test]
    fn identical_b_lists_switch_happens_before_modification() {
        // A modification of list 1 places its own picture at index 0 after
        // the switch, restoring the initial order (POC 496 of HCMP1_HHI_A:
        // the switch alone would leave picture 1 first, the modification
        // moves picture 0 back). Switching after the modification would see
        // the lists identical again and swap them wrongly.
        let meta = refs(&[(0, -2, None), (1, -4, None), (2, -6, None)]);
        let mut s = slice(1);
        s.active_refs = [2; 2];
        // modification_of_pic_nums_idc 0 (subtract) with 15: CurrPicNum 0
        // minus 16 wraps to 0, moving picture 0 to index 0 of list 1.
        s.modifications[1] = vec![(0, 15)];
        let (list0, list1) = build_lists(&sps(), &s, &meta, 0).unwrap();
        assert_eq!(frame_nums(&list0, &meta), vec![0, 1]);
        assert_eq!(frame_nums(&list1, &meta), vec![0, 1]);
    }

    #[test]
    fn modification_moves_a_picture_to_the_front_and_drops_duplicates() {
        let meta = refs(&[(0, 0, None), (1, 0, None), (2, 0, None)]);
        let mut s = slice(0);
        s.frame_num = 2;
        s.active_refs = [3; 2];
        // modification_of_pic_nums_idc 0 with abs_diff_pic_num_minus1 1:
        // move the picture with CurrPicNum - 2 = 0 to index 0.
        s.modifications[0] = vec![(0, 1)];
        let (list0, _) = build_lists(&sps(), &s, &meta, 0).unwrap();
        assert_eq!(frame_nums(&list0, &meta), vec![0, 2, 1]);
    }

    #[test]
    fn b_lists_skip_non_existing_pictures_with_poc_type_zero() {
        let mut meta = refs(&[(0, -4, None), (1, -2, None)]);
        meta[1].missing = true;
        let mut s = slice(1);
        s.active_refs = [1; 2];
        let sps = {
            let mut s = sps();
            s.poc_type = 0;
            s
        };
        let (list0, _) = build_lists(&sps, &s, &meta, 0).unwrap();
        assert_eq!(frame_nums(&list0, &meta), vec![0]);
    }
}
