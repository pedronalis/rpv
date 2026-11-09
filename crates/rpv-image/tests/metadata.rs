use rpv_image::{color::*, metadata::*, *};
#[test]
fn per_field_priority_preserves_originals_presence_and_origin() {
    let mut decoded = FrameMetadata::declared(
        ColorSpec {
            matrix: 2,
            transfer: 16,
            ..sdr_preset(10)
        },
        Origin::Bitstream,
    );
    decoded.presence.range = false;
    decoded.presence.chroma_location = false;
    let container = FrameMetadata::declared(
        ColorSpec {
            matrix: 9,
            primaries: 9,
            transfer: 18,
            range: Range::Full,
            chroma_location: Some(ChromaLocation::Center),
            bit_depth: 12,
        },
        Origin::Container,
    );
    let result = resolve(&decoded, Some(&container), 10, sdr_preset(10));
    assert_eq!(result.metadata.color.value.matrix, 9);
    assert_eq!(result.origins.matrix, Origin::Container);
    assert_eq!(result.metadata.color.value.transfer, 16);
    assert_eq!(result.origins.transfer, Origin::Bitstream);
    assert_eq!(result.metadata.color.value.primaries, 1);
    assert_eq!(result.metadata.color.value.range, Range::Full);
    assert_eq!(
        result.metadata.color.value.chroma_location,
        Some(ChromaLocation::Center)
    );
    assert_eq!(result.metadata.color.value.bit_depth, 10);
    assert_eq!(decoded.color.value.matrix, 2);
    assert_eq!(container.color.value.transfer, 18);
}
#[test]
fn hdr_absence_and_zero_are_distinct_and_depth_never_implies_hdr() {
    let mut decoded = FrameMetadata::unspecified(10);
    let mut container = FrameMetadata::unspecified(0);
    container.light = Some(Tagged {
        value: ContentLight {
            max_cll: Some(0),
            max_fall: Some(0),
        },
        origin: Origin::Container,
    });
    let result = resolve(&decoded, Some(&container), 10, sdr_preset(10));
    assert_eq!(result.metadata.color.value.transfer, 1);
    assert_eq!(result.metadata.light, container.light);
    decoded.light = Some(Tagged {
        value: ContentLight {
            max_cll: Some(1000),
            max_fall: Some(203),
        },
        origin: Origin::Bitstream,
    });
    assert_eq!(
        resolve(&decoded, Some(&container), 10, sdr_preset(10))
            .metadata
            .light,
        decoded.light
    );
}
#[test]
fn reserved_codes_stay_unsupported_instead_of_becoming_a_preset() {
    let decoded = FrameMetadata::declared(
        ColorSpec {
            transfer: 255,
            ..sdr_preset(8)
        },
        Origin::Bitstream,
    );
    assert_eq!(
        resolve(&decoded, None, 8, sdr_preset(8))
            .metadata
            .color
            .value
            .transfer,
        255
    );
}
