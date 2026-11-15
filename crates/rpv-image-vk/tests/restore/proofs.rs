use super::*;

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn all_switches_at_zero_compression_without_a_model_are_byte_exact() {
    let Some(ctx) =
        guarded_device("proofs::all_switches_at_zero_compression_without_a_model_are_byte_exact")
    else {
        return;
    };
    for depth in [8, 10] {
        let extent = [48, 32];
        let (_, bytes) = fixture(extent, depth);
        for native in [false, true] {
            let off = settings(extent, depth, false);
            let (_, expected, _) = run(ctx.clone(), off.clone(), &bytes, 42, native);
            let mut on = off;
            on.deband.enabled = true;
            on.clean = true;
            on.chroma_guided = true;
            for quantizer in [
                None,
                Some(restore::level::Quantizer::h26x(
                    restore::level::Codec::Hevc,
                    0,
                )),
            ] {
                let (_, actual, retained) = run_grained(
                    ctx.clone(),
                    on.clone(),
                    &bytes,
                    42,
                    native,
                    quantizer,
                    (Some(&restore::grain::empty()), false),
                );
                assert_eq!(
                    actual, expected,
                    "depth={depth}, native={native}, quantizer={quantizer:?}"
                );
                assert_eq!(actual, retained);
            }
        }
    }
}
