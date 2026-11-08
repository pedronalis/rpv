use rpv_vc1::{advanced, intra, parse_entry_point, parse_sequence_header, split_start_codes};
use std::fs;

#[test]
#[ignore]
fn first_intra_frame_matches_ffmpeg() {
    let data = fs::read("../../target/fate/vc1/SA00040.vc1").unwrap();
    let pieces = split_start_codes(&data);
    let seq_payload = pieces.iter().find(|(c, _)| *c == 0x0f).unwrap().1;
    let sequence = parse_sequence_header(seq_payload).unwrap();
    let entry_payload = pieces.iter().find(|(c, _)| *c == 0x0e).unwrap().1;
    let entry = parse_entry_point(entry_payload, &sequence).unwrap();
    let frame_payload = pieces.iter().find(|(c, _)| *c == 0x0d).unwrap().1;
    let header = advanced::parse_advanced_frame_header(frame_payload, &sequence, &entry).unwrap();
    eprintln!("header {header:?}");
    let planes = intra::decode_intra_frame(frame_payload, &entry, &header).unwrap();
    let reference = fs::read("../../target/sa40_all.yuv").unwrap();
    let reference_frame = 176 * 144 * 3 / 2;
    let mut ours = Vec::new();
    ours.extend_from_slice(&planes.y);
    ours.extend_from_slice(&planes.u);
    ours.extend_from_slice(&planes.v);
    let mut diff = 0usize;
    let mut max = 0i32;
    let ylen = planes.y.len();
    let ulen = planes.u.len();
    let first = &reference[..reference_frame];
    for (i, (a, b)) in ours.iter().zip(first).enumerate() {
        if a != b {
            let (plane, off) = if i < ylen {
                ("Y", i)
            } else if i < ylen + ulen {
                ("U", i - ylen)
            } else {
                ("V", i - ylen - ulen)
            };
            let stride = if plane == "Y" {
                planes.width
            } else {
                planes.width / 2
            };
            if diff < 40 {
                eprintln!(
                    "diff {plane} row {} col {}: ours {a} ref {b}",
                    off / stride,
                    off % stride
                );
            }
            diff += 1;
            max = max.max((*a as i32 - *b as i32).abs());
        }
    }
    eprintln!("differing samples: {diff}/{reference_frame} max delta {max}");
    assert_eq!(diff, 0);

    // The two whole-frame skipped P pictures repeat the intra reconstruction;
    // the FFmpeg oracle emits the same pixels for them.
    let frames = pieces
        .iter()
        .filter(|(c, _)| *c == 0x0d)
        .collect::<Vec<_>>();
    let mut previous = planes;
    for (index, frame) in frames.iter().take(3).enumerate().skip(1) {
        let header = advanced::parse_advanced_frame_header(frame.1, &sequence, &entry).unwrap();
        if header.picture_type == rpv_vc1::PictureType::SkippedP {
            previous = intra::decode_skipped_frame(&previous);
            let start = index * reference_frame;
            let expected = &reference[start..start + reference_frame];
            let actual = [&previous.y[..], &previous.u[..], &previous.v[..]].concat();
            assert_eq!(actual, expected, "skipped frame {index} differs");
        }
    }
}
