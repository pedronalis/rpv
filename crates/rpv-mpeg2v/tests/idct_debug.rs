#[test]
fn idct_matches_reference() {
    let mut block = [0i16; 64];
    block[0] = 600;
    let mut out = [0u8; 64];
    rpv_mpeg2v::debug_idct(&mut block, &mut out, 8);
    assert_eq!(&out[..8], &[75; 8]);

    let mut block = [0i16; 64];
    block[0] = 456;
    block[1] = 20;
    block[2] = 85;
    block[3] = 38;
    block[4] = -26;
    block[5] = 6;
    block[6] = -36;
    block[7] = -17;
    let mut out = [0u8; 64];
    rpv_mpeg2v::debug_idct(&mut block, &mut out, 8);
    assert_eq!(&out[..8], &[74, 74, 42, 43, 42, 56, 70, 56]);
}
