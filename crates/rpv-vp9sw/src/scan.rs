//! Coefficient scan orders and transform-type derivation.
use crate::tables;

pub(crate) const BAND_COUNTS: [[u16; 6]; 4] = [
    [1, 2, 3, 4, 3, 3],
    [1, 2, 3, 4, 11, 43],
    [1, 2, 3, 4, 11, 235],
    [1, 2, 3, 4, 11, 1003],
];

pub(crate) fn scan(tx: usize, tx_type: u8) -> &'static [u16] {
    match (tx, tx_type) {
        (0, 1) => &tables::COL_SCAN_4X4,
        (0, 2) => &tables::ROW_SCAN_4X4,
        (1, 1) => &tables::COL_SCAN_8X8,
        (1, 2) => &tables::ROW_SCAN_8X8,
        (2, 1) => &tables::COL_SCAN_16X16,
        (2, 2) => &tables::ROW_SCAN_16X16,
        (0, _) => &tables::SCAN_4X4,
        (1, _) => &tables::SCAN_8X8,
        (2, _) => &tables::SCAN_16X16,
        _ => &tables::SCAN_32X32,
    }
}

pub(crate) fn neighbors(tx: usize, tx_type: u8) -> &'static [u16] {
    match (tx, tx_type) {
        (0, 1) => &tables::NB_COL_4X4,
        (0, 2) => &tables::NB_ROW_4X4,
        (1, 1) => &tables::NB_COL_8X8,
        (1, 2) => &tables::NB_ROW_8X8,
        (2, 1) => &tables::NB_COL_16X16,
        (2, 2) => &tables::NB_ROW_16X16,
        (0, _) => &tables::NB_4X4,
        (1, _) => &tables::NB_8X8,
        (2, _) => &tables::NB_16X16,
        _ => &tables::NB_32X32,
    }
}

/// Maps an intra prediction mode to its transform type, using the
/// specification's `mode2txfm_map`.
pub(crate) fn intra_type(mode: u8) -> u8 {
    match mode {
        0 => 2, // vertical: ADST_DCT
        1 => 1, // horizontal: DCT_ADST
        4 | 9 => 3,
        5 | 7 => 2,
        6 | 8 => 1,
        _ => 0,
    }
}
