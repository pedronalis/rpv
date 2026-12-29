//! VP3/Theora frame decoding: headers, superblocks, modes, motion, DCT
//! coefficients, DC prediction, inverse transform and loop filter.

use crate::bits::BitReader;
use crate::huffman::Huffman;
use crate::idct::{idct_add, idct_dc_add, idct_put};
use crate::tables::*;
use rpv_core::{ColorInfo, Error, PixelFormat, Result, VideoFrame};
use std::sync::{Arc, OnceLock};

#[inline]
fn theora_no_filter() -> bool {
    static NO_FILTER: OnceLock<bool> = OnceLock::new();
    *NO_FILTER.get_or_init(|| std::env::var_os("THNOFILTER").is_some())
}

const MODE_INTER_NO_MV: u8 = 0;
const MODE_INTRA: u8 = 1;
const MODE_INTER_PLUS_MV: u8 = 2;
const MODE_INTER_LAST_MV: u8 = 3;
const MODE_INTER_PRIOR_LAST: u8 = 4;
const MODE_USING_GOLDEN: u8 = 5;
const MODE_GOLDEN_MV: u8 = 6;
const MODE_INTER_FOURMV: u8 = 7;
const MODE_COPY: u8 = 8;

const SB_NOT_CODED: u8 = 0;
const SB_PARTIALLY_CODED: u8 = 1;
const SB_FULLY_CODED: u8 = 2;

const MAXIMUM_LONG_BIT_RUN: i32 = 4129;
/// Hard ceiling on coded dimensions, so a corrupt header cannot make the
/// decoder allocate an unbounded frame.
const MAX_DIMENSION: usize = 4096;

const HILBERT: [[usize; 2]; 16] = [
    [0, 0],
    [1, 0],
    [1, 1],
    [0, 1],
    [0, 2],
    [0, 3],
    [1, 3],
    [1, 2],
    [2, 2],
    [2, 3],
    [3, 3],
    [3, 2],
    [3, 1],
    [2, 1],
    [2, 0],
    [3, 0],
];

const MODE_ALPHABET: [[u8; 8]; 6] = [
    [
        MODE_INTER_LAST_MV,
        MODE_INTER_PRIOR_LAST,
        MODE_INTER_PLUS_MV,
        MODE_INTER_NO_MV,
        MODE_INTRA,
        MODE_USING_GOLDEN,
        MODE_GOLDEN_MV,
        MODE_INTER_FOURMV,
    ],
    [
        MODE_INTER_LAST_MV,
        MODE_INTER_PRIOR_LAST,
        MODE_INTER_NO_MV,
        MODE_INTER_PLUS_MV,
        MODE_INTRA,
        MODE_USING_GOLDEN,
        MODE_GOLDEN_MV,
        MODE_INTER_FOURMV,
    ],
    [
        MODE_INTER_LAST_MV,
        MODE_INTER_PLUS_MV,
        MODE_INTER_PRIOR_LAST,
        MODE_INTER_NO_MV,
        MODE_INTRA,
        MODE_USING_GOLDEN,
        MODE_GOLDEN_MV,
        MODE_INTER_FOURMV,
    ],
    [
        MODE_INTER_LAST_MV,
        MODE_INTER_PLUS_MV,
        MODE_INTER_NO_MV,
        MODE_INTER_PRIOR_LAST,
        MODE_INTRA,
        MODE_USING_GOLDEN,
        MODE_GOLDEN_MV,
        MODE_INTER_FOURMV,
    ],
    [
        MODE_INTER_NO_MV,
        MODE_INTER_LAST_MV,
        MODE_INTER_PRIOR_LAST,
        MODE_INTER_PLUS_MV,
        MODE_INTRA,
        MODE_USING_GOLDEN,
        MODE_GOLDEN_MV,
        MODE_INTER_FOURMV,
    ],
    [
        MODE_INTER_NO_MV,
        MODE_USING_GOLDEN,
        MODE_INTER_LAST_MV,
        MODE_INTER_PRIOR_LAST,
        MODE_INTER_PLUS_MV,
        MODE_INTRA,
        MODE_GOLDEN_MV,
        MODE_INTER_FOURMV,
    ],
];

#[derive(Clone, Copy, Default)]
struct Fragment {
    dc: i16,
    coding: u8,
    qpi: u8,
}

#[derive(Clone)]
struct Frame {
    planes: [Vec<u8>; 3],
    widths: [usize; 3],
    heights: [usize; 3],
    strides: [usize; 3],
}

impl Frame {
    fn new(width: usize, height: usize, cx: u32, cy: u32) -> Self {
        let mut widths = [0usize; 3];
        let mut heights = [0usize; 3];
        let mut strides = [0usize; 3];
        let mut planes: [Vec<u8>; 3] = Default::default();
        for plane in 0..3 {
            let shift = if plane > 0 { 1 } else { 0 };
            widths[plane] = width >> (shift * cx);
            heights[plane] = height >> (shift * cy);
            strides[plane] = widths[plane];
            planes[plane] = vec![0u8; strides[plane] * heights[plane]];
        }
        Self {
            planes,
            widths,
            heights,
            strides,
        }
    }

    /// Sample in codec coordinates: row 0 is the bottom row of the image,
    /// as in the VP3/Theora bitstream.
    #[inline]
    fn get_codec(&self, plane: usize, x: isize, y: isize) -> u8 {
        let h = self.heights[plane] as isize;
        let w = self.widths[plane] as isize;
        let x = x.clamp(0, w - 1) as usize;
        let y = y.clamp(0, h - 1) as usize;
        let display_row = h as usize - 1 - y;
        self.planes[plane][display_row * self.strides[plane] + x]
    }
}

#[derive(Clone)]
pub struct Decoder {
    // stream identity
    theora: u32,
    version: u32,
    pub width: usize,
    pub height: usize,
    visible_width: usize,
    visible_height: usize,
    offset_x: usize,
    offset_y: usize,
    chroma_x_shift: u32,
    chroma_y_shift: u32,
    theora_header: bool,
    theora_tables: bool,

    // tables from the setup header (or the VP3 defaults)
    coded_dc_scale: [[u16; 64]; 2],
    coded_ac_scale: [u16; 64],
    base_matrix: Vec<[u8; 64]>,
    qr_count: [[usize; 3]; 2],
    qr_size: [[[u8; 64]; 3]; 2],
    qr_base: [[[u16; 64]; 3]; 2],
    filter_limit_values: [u8; 64],
    huffman_entries: Vec<Vec<(u8, u8)>>,
    coeff_vlc: Vec<Huffman>,

    superblock_run_vlc: Huffman,
    fragment_run_vlc: Huffman,
    mode_code_vlc: Huffman,
    motion_vector_vlc: Huffman,

    // geometry
    y_sb_width: usize,
    y_sb_height: usize,
    c_sb_width: usize,
    c_sb_height: usize,
    u_sb_start: usize,
    v_sb_start: usize,
    superblock_count: usize,
    mb_width: usize,
    mb_height: usize,
    frag_width: [usize; 2],
    frag_height: [usize; 2],
    frag_start: [usize; 2],
    frag_count: usize,

    // per-frame decode state
    fragments: Vec<Fragment>,
    superblock_fragments: Vec<i32>,
    superblock_coding: Vec<u8>,
    macroblock_coding: Vec<u8>,
    motion_val: [Vec<[i8; 2]>; 2],
    coded_lists: [Vec<i32>; 3],
    num_coded_frags: [[i32; 64]; 3],
    dct_tokens: [[Vec<i16>; 64]; 3],
    dct_cursor: [[usize; 64]; 3],
    qps: [i32; 3],
    nqps: usize,
    qmat: [[[[i32; 64]; 3]; 2]; 3],
    bounding: Vec<i32>,

    current: Option<Arc<Frame>>,
    golden: Option<Arc<Frame>>,
    blank: Option<Arc<Frame>>,
    frame_pool: Vec<Frame>,
    frame_ready: bool,
    packet_pts: i64,
}

fn table_for_token(token: usize) -> &'static [i16] {
    match token {
        7 | 8 => &COEFF_TABLE_7_8,
        9 => &COEFF_TABLE_9,
        10 => &COEFF_TABLE_10,
        11 => &COEFF_TABLE_11,
        12 => &COEFF_TABLE_12,
        13 => &COEFF_TABLE_13,
        14 => &COEFF_TABLE_14,
        15 => &COEFF_TABLE_15,
        16 => &COEFF_TABLE_16,
        17 => &COEFF_TABLE_17,
        18 => &COEFF_TABLE_18,
        19 => &COEFF_TABLE_19,
        20 => &COEFF_TABLE_20,
        21 => &COEFF_TABLE_21,
        22 => &COEFF_TABLE_22,
        23..=29 => &COEFF_TABLE_23,
        30 | 31 => &COEFF_TABLE_30,
        _ => &COEFF_TABLE_7_8,
    }
}

impl Decoder {
    /// Build a Theora decoder from the Xiph-laced three headers.
    pub fn new(extradata: &[u8]) -> Result<Self> {
        let mut decoder = Self::empty(1, true);
        decoder.parse_extradata(extradata)?;
        decoder.finish_init()?;
        Ok(decoder)
    }

    /// Build a decoder for a bare VP3 stream. `version` is 0 for `VP30` and 1
    /// for `VP31`; the keyframe header can still carry the real version.
    pub fn vp3(version: u32, width: usize, height: usize) -> Self {
        let mut decoder = Self::empty(version, false);
        decoder.width = (width.min(MAX_DIMENSION) + 15) & !15;
        decoder.height = (height.min(MAX_DIMENSION) + 15) & !15;
        decoder.visible_width = decoder.width;
        decoder.visible_height = decoder.height;
        decoder.chroma_x_shift = 1;
        decoder.chroma_y_shift = 1;
        decoder.install_vp3_defaults();
        decoder.init_geometry();
        decoder
    }

    fn empty(version: u32, theora: bool) -> Self {
        let mut decoder = Self {
            theora: if theora { 1 } else { 0 },
            version,
            width: 0,
            height: 0,
            visible_width: 0,
            visible_height: 0,
            offset_x: 0,
            offset_y: 0,
            chroma_x_shift: 1,
            chroma_y_shift: 1,
            theora_header: false,
            theora_tables: false,
            coded_dc_scale: [[0; 64]; 2],
            coded_ac_scale: [0; 64],
            base_matrix: vec![[0; 64]; 384],
            qr_count: [[0; 3]; 2],
            qr_size: [[[0; 64]; 3]; 2],
            qr_base: [[[0; 64]; 3]; 2],
            filter_limit_values: [0; 64],
            huffman_entries: Vec::new(),
            coeff_vlc: Vec::new(),
            superblock_run_vlc: Huffman::default(),
            fragment_run_vlc: Huffman::default(),
            mode_code_vlc: Huffman::default(),
            motion_vector_vlc: Huffman::default(),
            y_sb_width: 0,
            y_sb_height: 0,
            c_sb_width: 0,
            c_sb_height: 0,
            u_sb_start: 0,
            v_sb_start: 0,
            superblock_count: 0,
            mb_width: 0,
            mb_height: 0,
            frag_width: [0; 2],
            frag_height: [0; 2],
            frag_start: [0; 2],
            frag_count: 0,
            fragments: Vec::new(),
            superblock_fragments: Vec::new(),
            superblock_coding: Vec::new(),
            macroblock_coding: Vec::new(),
            motion_val: [Vec::new(), Vec::new()],
            coded_lists: [Vec::new(), Vec::new(), Vec::new()],
            num_coded_frags: [[0; 64]; 3],
            dct_tokens: std::array::from_fn(|_| std::array::from_fn(|_| Vec::new())),
            dct_cursor: [[0; 64]; 3],
            qps: [-1; 3],
            nqps: 0,
            qmat: [[[[0; 64]; 3]; 2]; 3],
            bounding: vec![0; 260],
            current: None,
            golden: None,
            blank: None,
            frame_pool: Vec::new(),
            frame_ready: false,
            packet_pts: 0,
        };
        decoder.build_static_vlcs();
        decoder
    }

    fn build_static_vlcs(&mut self) {
        // Errors only on malformed built-in tables; fall back to empty tables.
        self.superblock_run_vlc =
            Huffman::from_lens(&SUPERBLOCK_RUN_LENGTH_VLC_LENS, 1).unwrap_or_default();
        self.fragment_run_vlc =
            Huffman::from_lens(&FRAGMENT_RUN_LENGTH_VLC_LENS, 0).unwrap_or_default();
        self.mode_code_vlc = Huffman::from_lens(&MODE_CODE_VLC_LENS, 0).unwrap_or_default();
        let pairs: Vec<(u8, u8)> = (0..63)
            .map(|i| {
                (
                    MOTION_VECTOR_VLC_TABLE[i * 2 + 1],
                    MOTION_VECTOR_VLC_TABLE[i * 2],
                )
            })
            .collect();
        self.motion_vector_vlc = Huffman::from_lengths(&pairs).unwrap_or_default();
    }

    fn install_vp3_defaults(&mut self) {
        for i in 0..64 {
            self.coded_dc_scale[0][i] = VP31_DC_SCALE_FACTOR[i];
            self.coded_dc_scale[1][i] = VP31_DC_SCALE_FACTOR[i];
            self.coded_ac_scale[i] = VP31_AC_SCALE_FACTOR[i];
            self.base_matrix[0][i] = VP31_INTRA_Y_DEQUANT[i];
            self.base_matrix[1][i] = MJPEG_CHROMA_QUANT[i];
            self.base_matrix[2][i] = VP31_INTER_DEQUANT[i];
            self.filter_limit_values[i] = VP31_FILTER_LIMIT_VALUES[i];
        }
        for inter in 0..2 {
            for plane in 0..3 {
                self.qr_count[inter][plane] = 1;
                self.qr_size[inter][plane][0] = 63;
                self.qr_base[inter][plane][0] =
                    (2 * inter + usize::from(plane > 0 && inter == 0)) as u16;
                self.qr_base[inter][plane][1] = self.qr_base[inter][plane][0];
            }
        }
        self.coeff_vlc = (0..80)
            .map(|i| {
                let mut lens = [0u8; 32];
                let mut symbols = [0u8; 32];
                for j in 0..32 {
                    symbols[j] = VP3_BIAS[i * 64 + j * 2];
                    lens[j] = VP3_BIAS[i * 64 + j * 2 + 1];
                }
                Huffman::from_lens_symbols(&lens, &symbols).unwrap_or_default()
            })
            .collect();
    }

    fn parse_extradata(&mut self, extradata: &[u8]) -> Result<()> {
        let (headers, lengths) = split_xiph_headers(extradata)?;
        for i in 0..3 {
            let data = &headers[i][..lengths[i]];
            if data.len() < 7 {
                continue;
            }
            let ptype = data[0];
            if &data[1..7] != b"theora" {
                continue;
            }
            let mut br = BitReader::new(&data[7..]);
            match ptype {
                0x80 => self.parse_identification(&mut br)?,
                0x81 => {}
                0x82 => self.parse_tables(&mut br)?,
                other => {
                    return Err(Error::Invalid(format!(
                        "theora: unknown header packet {other:#x}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn parse_identification(&mut self, br: &mut BitReader) -> Result<()> {
        self.theora = br.read(24)?;
        if self.theora == 0 {
            self.theora = 1;
        }
        if self.theora < 0x030200 {
            return Err(Error::Unsupported(
                "theora: pre-alpha3 flipped bitstreams".into(),
            ));
        }
        self.width = (br.read(16)? as usize) << 4;
        self.height = (br.read(16)? as usize) << 4;
        self.visible_width = br.read(24)? as usize;
        self.visible_height = br.read(24)? as usize;
        let offset_x = br.read(8)? as usize;
        let offset_y = br.read(8)? as usize;
        if self.width > MAX_DIMENSION
            || self.height > MAX_DIMENSION
            || self.visible_width < 18
            || self.visible_width + offset_x > self.width
            || self.visible_height + offset_y > self.height
            || self.visible_width + 512 < self.width
            || self.visible_height + 512 < self.height
        {
            return Err(Error::Invalid("theora: invalid frame dimensions".into()));
        }
        let _fps_num = br.read(32)?;
        let _fps_den = br.read(32)?;
        let _aspect_num = br.read(24)?;
        let _aspect_den = br.read(24)?;
        let _colorspace = br.read(8)?;
        let _bitrate = br.read(24)?;
        let _quality = br.read(6)?;
        let _keyframe_force = br.read(5)?;
        let pix_fmt = br.read(2)?;
        let _reserved = br.read(3)?;
        match pix_fmt {
            0 => {
                self.chroma_x_shift = 1;
                self.chroma_y_shift = 1;
            }
            2 => {
                self.chroma_x_shift = 1;
                self.chroma_y_shift = 0;
            }
            3 => {
                self.chroma_x_shift = 0;
                self.chroma_y_shift = 0;
            }
            _ => return Err(Error::Invalid("theora: invalid pixel format".into())),
        }
        self.offset_x = offset_x;
        self.offset_y = self.height - self.visible_height - offset_y;
        self.theora_header = true;
        Ok(())
    }

    fn parse_tables(&mut self, br: &mut BitReader) -> Result<()> {
        if !self.theora_header {
            return Err(Error::Invalid(
                "theora: setup header before identification".into(),
            ));
        }
        let n = br.read(3)?;
        if n != 0 {
            for value in &mut self.filter_limit_values {
                *value = br.read(n)? as u8;
            }
        }
        let n = br.read(4)? + 1;
        for value in &mut self.coded_ac_scale {
            *value = br.read(n)? as u16;
        }
        let n = br.read(4)? + 1;
        for i in 0..64 {
            self.coded_dc_scale[0][i] = br.read(n)? as u16;
            self.coded_dc_scale[1][i] = self.coded_dc_scale[0][i];
        }
        let matrices = br.read(9)? as usize + 1;
        self.base_matrix = vec![[0u8; 64]; matrices];
        for matrix in self.base_matrix.iter_mut() {
            for value in matrix.iter_mut() {
                *value = br.read(8)? as u8;
            }
        }
        for inter in 0..2 {
            for plane in 0..3 {
                let newqr = if inter != 0 || plane > 0 {
                    br.read_bool()?
                } else {
                    true
                };
                if !newqr {
                    let (qtj, plj);
                    if inter != 0 && br.read_bool()? {
                        qtj = 0;
                        plj = plane;
                    } else {
                        qtj = (3 * inter + plane - 1) / 3;
                        plj = (plane + 2) % 3;
                    }
                    self.qr_count[inter][plane] = self.qr_count[qtj][plj];
                    self.qr_size[inter][plane] = self.qr_size[qtj][plj];
                    self.qr_base[inter][plane] = self.qr_base[qtj][plj];
                } else {
                    let mut qri = 0usize;
                    let mut qi = 0usize;
                    let matrix_bits = if matrices > 1 {
                        usize::BITS - (matrices - 1).leading_zeros()
                    } else {
                        1
                    };
                    loop {
                        let i = br.read(matrix_bits)? as usize;
                        if i >= matrices {
                            return Err(Error::Invalid("theora: bad base matrix index".into()));
                        }
                        self.qr_base[inter][plane][qri] = i as u16;
                        if qi >= 63 {
                            break;
                        }
                        let bits = if 63 - qi > 1 {
                            usize::BITS - (63 - qi).leading_zeros()
                        } else {
                            1
                        };
                        let size = br.read(bits)? as usize + 1;
                        self.qr_size[inter][plane][qri] = size as u8;
                        qri += 1;
                        qi += size;
                    }
                    if qi > 63 {
                        return Err(Error::Invalid("theora: invalid quant range".into()));
                    }
                    self.qr_count[inter][plane] = qri;
                }
            }
        }
        self.huffman_entries.clear();
        for _ in 0..80 {
            let mut entries = Vec::new();
            read_huffman_tree(br, 0, &mut entries)?;
            self.huffman_entries.push(entries);
        }
        self.coeff_vlc = self
            .huffman_entries
            .iter()
            .map(|entries| Huffman::from_lengths(entries).unwrap_or_default())
            .collect();
        self.theora_tables = true;
        Ok(())
    }

    fn finish_init(&mut self) -> Result<()> {
        if self.width < 18 || self.height < 16 {
            return Err(Error::Invalid("theora: frame too small".into()));
        }
        if !self.theora_tables {
            return Err(Error::Invalid("theora: missing setup header".into()));
        }
        self.init_geometry();
        Ok(())
    }

    fn init_geometry(&mut self) {
        let width = self.width;
        let height = self.height;
        self.y_sb_width = width.div_ceil(32);
        self.y_sb_height = height.div_ceil(32);
        let c_width = width >> self.chroma_x_shift;
        let c_height = height >> self.chroma_y_shift;
        self.c_sb_width = c_width.div_ceil(32);
        self.c_sb_height = c_height.div_ceil(32);
        self.u_sb_start = self.y_sb_width * self.y_sb_height;
        self.v_sb_start = self.u_sb_start + self.c_sb_width * self.c_sb_height;
        self.superblock_count = self.v_sb_start + self.c_sb_width * self.c_sb_height;
        self.mb_width = width.div_ceil(16);
        self.mb_height = height.div_ceil(16);
        self.frag_width[0] = width / 8;
        self.frag_height[0] = height / 8;
        self.frag_width[1] = self.frag_width[0] >> self.chroma_x_shift;
        self.frag_height[1] = self.frag_height[0] >> self.chroma_y_shift;
        let y_frags = self.frag_width[0] * self.frag_height[0];
        let c_frags = self.frag_width[1] * self.frag_height[1];
        self.frag_start[0] = 0;
        self.frag_start[1] = y_frags;
        self.frag_count = y_frags + 2 * c_frags;

        self.superblock_fragments = Vec::with_capacity(self.superblock_count * 16);
        for plane in 0..3 {
            let (sb_w, sb_h) = if plane > 0 {
                (self.c_sb_width, self.c_sb_height)
            } else {
                (self.y_sb_width, self.y_sb_height)
            };
            let fw = self.frag_width[usize::from(plane > 0)];
            let fh = self.frag_height[usize::from(plane > 0)];
            let start = if plane == 0 {
                0
            } else if plane == 1 {
                self.frag_start[1]
            } else {
                self.frag_start[1] + fw * fh
            };
            for sb_y in 0..sb_h {
                for sb_x in 0..sb_w {
                    for [hx, hy] in HILBERT {
                        let x = 4 * sb_x + hx;
                        let y = 4 * sb_y + hy;
                        if x < fw && y < fh {
                            self.superblock_fragments.push((start + y * fw + x) as i32);
                        } else {
                            self.superblock_fragments.push(-1);
                        }
                    }
                }
            }
        }
        self.fragments = vec![Fragment::default(); self.frag_count];
        self.superblock_coding = vec![0; self.superblock_count];
        self.macroblock_coding = vec![MODE_COPY; self.mb_width * self.mb_height];
        self.motion_val = [
            vec![[0, 0]; self.frag_width[0] * self.frag_height[0]],
            vec![[0, 0]; self.frag_width[1] * self.frag_height[1]],
        ];
    }

    fn init_dequantizer(&mut self, qpi: usize) {
        let ac_scale = self.coded_ac_scale[self.qps[qpi] as usize] as i32;
        for inter in 0..2 {
            for plane in 0..3 {
                let dc_scale =
                    self.coded_dc_scale[usize::from(plane > 0)][self.qps[qpi] as usize] as i32;
                let mut sum = 0usize;
                let mut qri = 0usize;
                while qri < self.qr_count[inter][plane] {
                    sum += self.qr_size[inter][plane][qri] as usize;
                    if self.qps[qpi] as usize <= sum {
                        break;
                    }
                    qri += 1;
                }
                let qri = qri.min(self.qr_count[inter][plane] - 1);
                let qistart = sum - self.qr_size[inter][plane][qri] as usize;
                let bmi = self.qr_base[inter][plane][qri] as usize;
                let bmj = self.qr_base[inter][plane][qri + 1] as usize;
                let size = self.qr_size[inter][plane][qri] as i32;
                for i in 0..64 {
                    let coeff = (2
                        * (sum as i32 - self.qps[qpi])
                        * self.base_matrix[bmi][i] as i32
                        - 2 * (qistart as i32 - self.qps[qpi]) * self.base_matrix[bmj][i] as i32
                        + size)
                        / (2 * size);
                    let qmin = 8 << (inter as i32 + i32::from(i == 0));
                    let qscale = if i != 0 { ac_scale } else { dc_scale };
                    let qbias = (1 + inter as i32) * 3;
                    let value = if i == 0 || self.version < 2 {
                        ((qscale * coeff) / 100 * 4).clamp(qmin, 4096)
                    } else {
                        (qscale * (coeff - qbias) / 100 + qbias) * 4
                    };
                    self.qmat[qpi][inter][plane][transpose(i)] = value;
                }
                self.qmat[qpi][inter][plane][0] = self.qmat[0][inter][plane][0];
            }
        }
    }

    fn init_loop_filter(&mut self) {
        let limit = self.filter_limit_values[self.qps[0] as usize] as i32;
        self.bounding = vec![0; 260];
        let base = 127usize;
        for x in 0..limit {
            self.bounding[base - x as usize] = -x;
            self.bounding[base + x as usize] = x;
        }
        let mut value = limit;
        let mut x = limit;
        while x < 128 && value > 0 {
            self.bounding[base + x as usize] = value;
            self.bounding[base - x as usize] = -value;
            x += 1;
            value -= 1;
        }
        if value > 0 {
            self.bounding[base + 128] = value;
        }
    }

    pub fn send_packet(&mut self, data: &[u8], pts: i64) -> Result<()> {
        if self.has_frame() {
            return Err(Error::Invalid("theora: unconsumed output".into()));
        }
        if data.is_empty() && self.theora != 0 && self.current.is_some() {
            return Ok(());
        }
        self.packet_pts = pts;
        let mut br = BitReader::new(data);
        if self.theora != 0 && br.read_bool()? {
            let ptype = br.read(7)?;
            if data.len() < 7 || &data[1..7] != b"theora" {
                return Err(Error::Invalid("theora: bad header packet".into()));
            }
            br.skip(48)?;
            // Header changes are rare. Commit the new tables and geometry
            // together so malformed in-band headers cannot poison references.
            let mut next = self.clone();
            match ptype {
                0 => {
                    next.parse_identification(&mut br)?;
                    next.finish_init()?;
                }
                2 => {
                    next.parse_tables(&mut br)?;
                    next.finish_init()?;
                }
                _ => return Ok(()),
            }
            next.reset();
            *self = next;
            return Ok(());
        }
        self.decode_frame(&mut br)
    }

    fn decode_frame(&mut self, br: &mut BitReader) -> Result<()> {
        let keyframe = !br.read_bool()?;
        if self.theora == 0 {
            br.skip(1)?;
        }
        let last_qps = self.qps;
        self.nqps = 0;
        loop {
            self.qps[self.nqps] = br.read(6)? as i32;
            self.nqps += 1;
            if !(self.theora >= 0x030200 && self.nqps < 3 && br.read_bool()?) {
                break;
            }
        }
        for i in self.nqps..3 {
            self.qps[i] = -1;
        }
        if self.qps[0] != last_qps[0] {
            self.init_loop_filter();
        }
        for i in 0..self.nqps {
            if self.qps[i] != last_qps[i] || self.qps[0] != last_qps[0] {
                self.init_dequantizer(i);
            }
        }
        if self.theora == 0 && keyframe {
            br.skip(4)?; // width code
            br.skip(4)?; // height code
            if self.version != 0 {
                self.version = br.read(5)?;
                if self.version >= 2 {
                    return Err(Error::Unsupported("theora: VP4 bitstream".into()));
                }
            }
        }
        if (self.version != 0 || self.theora != 0) && keyframe {
            let _coding_type = br.read_bool()?;
            br.skip(2)?;
        }
        if self.fragments.is_empty() {
            return Err(Error::Invalid("theora: frame before headers".into()));
        }

        self.fragments.fill(Fragment::default());
        self.unpack_superblocks(br, keyframe)?;
        self.unpack_modes(br, keyframe)?;
        self.unpack_vectors(br, keyframe)?;
        self.unpack_block_qpis(br)?;
        self.unpack_dct_coeffs(br)?;

        self.render(keyframe)?;
        self.frame_ready = true;
        Ok(())
    }

    fn unpack_superblocks(&mut self, br: &mut BitReader, keyframe: bool) -> Result<()> {
        let mut num_partial = 0usize;
        if keyframe {
            self.superblock_coding.fill(SB_FULLY_CODED);
        } else {
            let mut bit = u8::from(!br.read_bool()?);
            let mut current_run = 0i32;
            let mut current = 0usize;
            while current < self.superblock_count && br.bits_left() > 0 {
                if self.theora != 0 && current_run == MAXIMUM_LONG_BIT_RUN {
                    bit = u8::from(br.read_bool()?);
                } else {
                    bit ^= 1;
                }
                current_run = self.superblock_run_vlc.decode(br)?;
                if current_run == 34 {
                    current_run += br.read(12)? as i32;
                }
                if current_run <= 0 || current_run as usize > self.superblock_count - current {
                    return Err(Error::Invalid("theora: invalid superblock run".into()));
                }
                self.superblock_coding[current..current + current_run as usize].fill(bit);
                current += current_run as usize;
                if bit != 0 {
                    num_partial += current_run as usize;
                }
            }
            if num_partial < self.superblock_count {
                let mut decoded = 0usize;
                let mut current = 0usize;
                let mut bit = u8::from(!br.read_bool()?);
                let mut current_run = 0i32;
                while decoded < self.superblock_count - num_partial && br.bits_left() > 0 {
                    if self.theora != 0 && current_run == MAXIMUM_LONG_BIT_RUN {
                        bit = u8::from(br.read_bool()?);
                    } else {
                        bit ^= 1;
                    }
                    current_run = self.superblock_run_vlc.decode(br)?;
                    if current_run == 34 {
                        current_run += br.read(12)? as i32;
                    }
                    let mut j = 0;
                    while j < current_run {
                        if current >= self.superblock_count {
                            return Err(Error::Invalid(
                                "theora: invalid coded superblock run".into(),
                            ));
                        }
                        if self.superblock_coding[current] == SB_NOT_CODED {
                            self.superblock_coding[current] = 2 * bit;
                            j += 1;
                        }
                        current += 1;
                    }
                    decoded += current_run as usize;
                }
            }
        }

        self.macroblock_coding.fill(MODE_COPY);
        let mut plane0_coded = 0usize;
        let mut fragment_coding_run = 0i32;
        let mut fragment_bit = 0u8;
        if num_partial > 0 {
            fragment_coding_run = 0;
            fragment_bit = u8::from(br.read_bool()?);
            fragment_bit ^= 1;
        }
        let mut start = 0usize;
        for plane in 0..3 {
            let sb_end = start
                + if plane > 0 {
                    self.c_sb_width * self.c_sb_height
                } else {
                    self.y_sb_width * self.y_sb_height
                };
            let mut list = Vec::new();
            if keyframe {
                for i in start..sb_end {
                    for j in 0..16 {
                        let fragment = self.superblock_fragments[i * 16 + j];
                        if fragment >= 0 {
                            self.fragments[fragment as usize].coding = MODE_INTER_NO_MV;
                            list.push(fragment);
                        }
                    }
                }
            } else {
                for i in start..sb_end {
                    if br.bits_left() == 0 {
                        break;
                    }
                    if br.bits_left() < plane0_coded >> 2 {
                        return Err(Error::Invalid("theora: truncated fragment coding".into()));
                    }
                    for j in 0..16 {
                        let fragment = self.superblock_fragments[i * 16 + j];
                        if fragment < 0 {
                            continue;
                        }
                        let mut coded = self.superblock_coding[i];
                        if coded == SB_PARTIALLY_CODED {
                            if fragment_coding_run == 0 {
                                fragment_bit ^= 1;
                                fragment_coding_run = self.fragment_run_vlc.decode(br)?;
                            } else {
                                fragment_coding_run -= 1;
                            }
                            coded = fragment_bit;
                        }
                        if coded != 0 {
                            self.fragments[fragment as usize].coding = MODE_INTER_NO_MV;
                            list.push(fragment);
                        } else {
                            self.fragments[fragment as usize].coding = MODE_COPY;
                        }
                    }
                }
            }
            if plane == 0 {
                plane0_coded = list.len();
            }
            self.num_coded_frags[plane] = [list.len() as i32; 64];
            self.coded_lists[plane] = list;
            start = sb_end;
        }
        Ok(())
    }

    fn unpack_modes(&mut self, br: &mut BitReader, keyframe: bool) -> Result<()> {
        if keyframe {
            for fragment in self.fragments.iter_mut() {
                fragment.coding = MODE_INTRA;
            }
            return Ok(());
        }
        let scheme = br.read(3)?;
        let mut custom = [MODE_INTER_NO_MV; 8];
        let alphabet: &[u8; 8] = if scheme == 0 {
            for i in 0..8 {
                custom[br.read(3)? as usize] = i as u8;
            }
            &custom
        } else if scheme == 7 {
            &MODE_ALPHABET[0]
        } else {
            &MODE_ALPHABET[scheme as usize - 1]
        };
        let mw = self.mb_width;
        let fw = self.frag_width[0];
        let fh = self.frag_height[0];
        for sb_y in 0..self.y_sb_height {
            for sb_x in 0..self.y_sb_width {
                if br.bits_left() == 0 {
                    return Err(Error::Invalid("theora: truncated modes".into()));
                }
                for j in 0..4 {
                    let mb_x = 2 * sb_x + (j >> 1);
                    let mb_y = 2 * sb_y + (((j >> 1) + j) & 1);
                    if mb_x >= mw || mb_y >= self.mb_height {
                        continue;
                    }
                    let mb = mb_y * mw + mb_x;
                    let mut coded = false;
                    for k in 0..4 {
                        let bx = 2 * mb_x + (k & 1);
                        let by = 2 * mb_y + (k >> 1);
                        if bx < fw && by < fh && self.fragments[by * fw + bx].coding != MODE_COPY {
                            coded = true;
                            break;
                        }
                    }
                    if !coded {
                        self.macroblock_coding[mb] = MODE_INTER_NO_MV;
                        continue;
                    }
                    let coding_mode = if scheme == 7 {
                        br.read(3)? as u8
                    } else {
                        alphabet[self.mode_code_vlc.decode(br)? as usize]
                    };
                    self.macroblock_coding[mb] = coding_mode;
                    for k in 0..4 {
                        let bx = 2 * mb_x + (k & 1);
                        let by = 2 * mb_y + (k >> 1);
                        if bx >= fw || by >= fh {
                            continue;
                        }
                        let index = by * fw + bx;
                        if self.fragments[index].coding != MODE_COPY {
                            self.fragments[index].coding = coding_mode;
                        }
                    }
                    if self.chroma_y_shift != 0 {
                        self.set_chroma_modes(mb_y, mb_x, coding_mode, 1);
                    } else if self.chroma_x_shift != 0 {
                        self.set_chroma_modes(2 * mb_y, mb_x, coding_mode, 2);
                    } else {
                        for k in 0..4 {
                            let bx = 2 * mb_x + (k & 1);
                            let by = 2 * mb_y + (k >> 1);
                            let fw1 = self.frag_width[1];
                            let fh1 = self.frag_height[1];
                            if bx >= fw1 || by >= fh1 {
                                continue;
                            }
                            let index = by * fw1 + bx;
                            self.set_plane_mode(index, 1, coding_mode);
                            self.set_plane_mode(index, 2, coding_mode);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn set_plane_mode(&mut self, index: usize, plane: usize, coding: u8) {
        let base = if plane == 1 {
            self.frag_start[1]
        } else {
            self.frag_start[1] + self.frag_width[1] * self.frag_height[1]
        };
        let idx = base + index;
        if idx < self.fragments.len() && self.fragments[idx].coding != MODE_COPY {
            self.fragments[idx].coding = coding;
        }
    }

    fn set_chroma_modes(&mut self, row: usize, col: usize, coding: u8, rows: usize) {
        let fw = self.frag_width[1];
        for r in 0..rows {
            let index = (row + r) * fw + col;
            for plane in 1..3 {
                self.set_plane_mode(index, plane, coding);
            }
        }
    }

    fn unpack_vectors(&mut self, br: &mut BitReader, keyframe: bool) -> Result<()> {
        if keyframe {
            return Ok(());
        }
        let coding_mode = if self.version < 2 {
            u32::from(br.read_bool()?)
        } else {
            2
        };
        let mut last_motion = [0i32; 2];
        let mut prior_last = [0i32; 2];
        let mut motion = [[0i32; 2]; 4];
        let mw = self.mb_width;
        let fw0 = self.frag_width[0];
        let fh0 = self.frag_height[0];
        for sb_y in 0..self.y_sb_height {
            for sb_x in 0..self.y_sb_width {
                if br.bits_left() == 0 {
                    return Err(Error::Invalid("theora: truncated vectors".into()));
                }
                for j in 0..4 {
                    let mb_x = 2 * sb_x + (j >> 1);
                    let mb_y = 2 * sb_y + (((j >> 1) + j) & 1);
                    if mb_x >= mw || mb_y >= self.mb_height {
                        continue;
                    }
                    let mb = mb_y * mw + mb_x;
                    let mode = self.macroblock_coding[mb];
                    if mode == MODE_COPY {
                        continue;
                    }
                    match mode {
                        MODE_GOLDEN_MV | MODE_INTER_PLUS_MV => {
                            if coding_mode == 0 {
                                motion[0][0] = self.motion_vector_vlc.decode(br)? - 31;
                                motion[0][1] = self.motion_vector_vlc.decode(br)? - 31;
                            } else {
                                let mx = FIXED_MOTION_VECTOR_TABLE[br.read(6)? as usize] as i32;
                                let my = FIXED_MOTION_VECTOR_TABLE[br.read(6)? as usize] as i32;
                                motion[0] = [mx, my];
                            }
                            if mode == MODE_INTER_PLUS_MV {
                                prior_last = last_motion;
                                last_motion = motion[0];
                            }
                        }
                        MODE_INTER_FOURMV => {
                            prior_last = last_motion;
                            for (k, m) in motion.iter_mut().enumerate() {
                                let bx = 2 * mb_x + (k & 1);
                                let by = 2 * mb_y + (k >> 1);
                                let coded = bx < fw0
                                    && by < fh0
                                    && self.fragments[by * fw0 + bx].coding != MODE_COPY;
                                if coded {
                                    if coding_mode == 0 {
                                        m[0] = self.motion_vector_vlc.decode(br)? - 31;
                                        m[1] = self.motion_vector_vlc.decode(br)? - 31;
                                    } else {
                                        let mx =
                                            FIXED_MOTION_VECTOR_TABLE[br.read(6)? as usize] as i32;
                                        let my =
                                            FIXED_MOTION_VECTOR_TABLE[br.read(6)? as usize] as i32;
                                        *m = [mx, my];
                                    }
                                    last_motion = *m;
                                } else {
                                    *m = [0, 0];
                                }
                            }
                        }
                        MODE_INTER_LAST_MV => {
                            motion[0] = last_motion;
                        }
                        MODE_INTER_PRIOR_LAST => {
                            motion[0] = prior_last;
                            prior_last = last_motion;
                            last_motion = motion[0];
                        }
                        _ => {
                            motion[0] = [0, 0];
                        }
                    }
                    for k in 0..4 {
                        let bx = 2 * mb_x + (k & 1);
                        let by = 2 * mb_y + (k >> 1);
                        if bx >= fw0 || by >= fh0 {
                            continue;
                        }
                        let index = by * fw0 + bx;
                        let value = if mode == MODE_INTER_FOURMV {
                            motion[k]
                        } else {
                            motion[0]
                        };
                        self.motion_val[0][index] = [value[0] as i8, value[1] as i8];
                    }
                    if self.chroma_y_shift != 0 {
                        if mode == MODE_INTER_FOURMV {
                            motion[0][0] =
                                rshift2(motion[0][0] + motion[1][0] + motion[2][0] + motion[3][0]);
                            motion[0][1] =
                                rshift2(motion[0][1] + motion[1][1] + motion[2][1] + motion[3][1]);
                        }
                        if self.version <= 2 {
                            motion[0][0] = (motion[0][0] >> 1) | (motion[0][0] & 1);
                            motion[0][1] = (motion[0][1] >> 1) | (motion[0][1] & 1);
                        }
                        let fw1 = self.frag_width[1];
                        let index = mb_y * fw1 + mb_x;
                        if index < self.motion_val[1].len() {
                            self.motion_val[1][index] = [motion[0][0] as i8, motion[0][1] as i8];
                        }
                    } else if self.chroma_x_shift != 0 {
                        if mode == MODE_INTER_FOURMV {
                            motion[0][0] = rshift1(motion[0][0] + motion[1][0]);
                            motion[0][1] = rshift1(motion[0][1] + motion[1][1]);
                            motion[1][0] = rshift1(motion[2][0] + motion[3][0]);
                            motion[1][1] = rshift1(motion[2][1] + motion[3][1]);
                        } else {
                            motion[1] = motion[0];
                        }
                        if self.version <= 2 {
                            for m in motion.iter_mut().take(2) {
                                m[0] = (m[0] >> 1) | (m[0] & 1);
                            }
                        }
                        let fw1 = self.frag_width[1];
                        let mut index = 2 * mb_y * fw1 + mb_x;
                        for m in motion.iter().take(2) {
                            if index < self.motion_val[1].len() {
                                self.motion_val[1][index] = [m[0] as i8, m[1] as i8];
                            }
                            index += fw1;
                        }
                    } else {
                        let fw1 = self.frag_width[1];
                        for k in 0..4 {
                            let bx = 2 * mb_x + (k & 1);
                            let by = 2 * mb_y + (k >> 1);
                            if bx >= fw1 || by >= self.frag_height[1] {
                                continue;
                            }
                            let index = by * fw1 + bx;
                            let value = if mode == MODE_INTER_FOURMV {
                                motion[k]
                            } else {
                                motion[0]
                            };
                            self.motion_val[1][index] = [value[0] as i8, value[1] as i8];
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn unpack_block_qpis(&mut self, br: &mut BitReader) -> Result<()> {
        // The reference keeps the three planes in one contiguous list, so a
        // quantizer run can cross plane boundaries.
        let all: Vec<i32> = self.coded_lists.iter().flatten().copied().collect();
        let mut num_blocks = all.len();
        for qpi in 0..self.nqps.saturating_sub(1) {
            if num_blocks == 0 {
                break;
            }
            let mut i = 0usize;
            let mut decoded = 0usize;
            let mut at_qpi = 0usize;
            let mut bit = u8::from(!br.read_bool()?);
            let mut run = 0i32;
            loop {
                if run == MAXIMUM_LONG_BIT_RUN {
                    bit = u8::from(br.read_bool()?);
                } else {
                    bit ^= 1;
                }
                run = self.superblock_run_vlc.decode(br)?;
                if run == 34 {
                    run += br.read(12)? as i32;
                }
                decoded += run as usize;
                if bit == 0 {
                    at_qpi += run as usize;
                }
                let mut j = 0;
                while j < run {
                    if i >= all.len() {
                        return Err(Error::Invalid("theora: invalid block qpi run".into()));
                    }
                    let fragment = all[i] as usize;
                    if self.fragments[fragment].qpi as usize == qpi {
                        self.fragments[fragment].qpi += bit;
                        j += 1;
                    }
                    i += 1;
                }
                if decoded >= num_blocks || br.bits_left() == 0 {
                    break;
                }
            }
            num_blocks -= at_qpi;
        }
        Ok(())
    }

    fn unpack_vlcs(
        &mut self,
        br: &mut BitReader,
        vlc: usize,
        coeff_index: usize,
        plane: usize,
        mut eob_run: i32,
    ) -> Result<i32> {
        let num = self.num_coded_frags[plane][coeff_index].max(0) as usize;
        let (mut coeff_i, mut blocks_ended) = if eob_run > num as i32 {
            eob_run -= num as i32;
            (num, num)
        } else {
            let ended = eob_run as usize;
            eob_run = 0;
            (ended, ended)
        };
        let mut tokens = std::mem::take(&mut self.dct_tokens[plane][coeff_index]);
        if blocks_ended > 0 {
            tokens.push(((blocks_ended as i32) << 2) as i16);
        }
        while coeff_i < num && br.bits_left() > 0 {
            let token = self.coeff_vlc[vlc].decode(br)?;
            if (0..=6).contains(&token) {
                let token = token as usize;
                let mut run = EOB_RUN_BASE[token] as i32;
                if EOB_RUN_BITS[token] != 0 {
                    run += br.read(EOB_RUN_BITS[token] as u32)? as i32;
                }
                if run == 0 {
                    run = i32::MAX;
                }
                if run > (num - coeff_i) as i32 {
                    let n = (num - coeff_i) as i32;
                    tokens.push((n << 2) as i16);
                    blocks_ended += n as usize;
                    eob_run = run - n;
                    coeff_i = num;
                } else {
                    tokens.push((run << 2) as i16);
                    blocks_ended += run as usize;
                    coeff_i += run as usize;
                    eob_run = 0;
                }
            } else {
                let token = token as usize;
                if token >= 32 {
                    return Err(Error::Invalid("theora: invalid coefficient token".into()));
                }
                let mut bits = COEFF_GET_BITS[token] as u32;
                let index = if bits != 0 {
                    bits = br.read(bits)?;
                    bits as usize
                } else {
                    0
                };
                let table = table_for_token(token);
                let coeff = *table
                    .get(index)
                    .ok_or_else(|| Error::Invalid("theora: coefficient table overflow".into()))?
                    as i32;
                let mut zero_run = ZERO_RUN_BASE[token] as i32;
                if ZERO_RUN_GET_BITS[token] != 0 {
                    zero_run += br.read(ZERO_RUN_GET_BITS[token] as u32)? as i32;
                }
                if zero_run != 0 {
                    tokens.push((coeff * 512 + zero_run * 4 + 1) as i16);
                } else {
                    if coeff_index == 0 {
                        let fragment = self.coded_lists[plane][coeff_i] as usize;
                        self.fragments[fragment].dc = coeff as i16;
                    }
                    tokens.push((coeff * 4 + 2) as i16);
                }
                if coeff_index as i32 + zero_run >= 64 {
                    zero_run = 63 - coeff_index as i32;
                }
                for slot in &mut self.num_coded_frags[plane]
                    [coeff_index + 1..=coeff_index + zero_run as usize]
                {
                    *slot -= 1;
                }
                coeff_i += 1;
            }
        }
        if blocks_ended > 0 {
            for slot in &mut self.num_coded_frags[plane][coeff_index + 1..64] {
                *slot -= blocks_ended as i32;
            }
        }
        self.dct_tokens[plane][coeff_index] = tokens;
        Ok(eob_run)
    }

    fn unpack_dct_coeffs(&mut self, br: &mut BitReader) -> Result<()> {
        for plane in 0..3 {
            for level in 0..64 {
                self.dct_tokens[plane][level].clear();
                self.dct_cursor[plane][level] = 0;
            }
        }
        if br.bits_left() < 16 {
            return Err(Error::Invalid("theora: truncated DCT header".into()));
        }
        let dc_y = br.read(4)? as usize;
        let dc_c = br.read(4)? as usize;
        let mut eob_run = self.unpack_vlcs(br, dc_y, 0, 0, 0)?;
        self.reverse_dc_prediction(0);
        if br.bits_left() < 8 {
            return Err(Error::Invalid("theora: truncated DCT header".into()));
        }
        eob_run = self.unpack_vlcs(br, dc_c, 0, 1, eob_run)?;
        eob_run = self.unpack_vlcs(br, dc_c, 0, 2, eob_run)?;
        self.reverse_dc_prediction(1);
        self.reverse_dc_prediction(2);
        let ac_y = br.read(4)? as usize;
        let ac_c = br.read(4)? as usize;
        for i in 1..64 {
            let group = match i {
                1..=5 => 16,
                6..=14 => 32,
                15..=27 => 48,
                _ => 64,
            };
            eob_run = self.unpack_vlcs(br, ac_y + group, i, 0, eob_run)?;
            eob_run = self.unpack_vlcs(br, ac_c + group, i, 1, eob_run)?;
            eob_run = self.unpack_vlcs(br, ac_c + group, i, 2, eob_run)?;
        }
        Ok(())
    }

    fn reverse_dc_prediction(&mut self, plane: usize) {
        const PREDICTOR_TRANSFORM: [[i32; 4]; 16] = [
            [0, 0, 0, 0],
            [0, 0, 0, 128],
            [0, 0, 128, 0],
            [0, 0, 53, 75],
            [0, 128, 0, 0],
            [0, 64, 0, 64],
            [0, 128, 0, 0],
            [0, 0, 53, 75],
            [128, 0, 0, 0],
            [0, 0, 0, 128],
            [64, 0, 64, 0],
            [0, 0, 53, 75],
            [0, 128, 0, 0],
            [-104, 116, 0, 116],
            [24, 80, 24, 0],
            [-104, 116, 0, 116],
        ];
        const COMPATIBLE: [u8; 9] = [1, 0, 1, 1, 1, 2, 2, 1, 3];
        let (first, fw, fh) = if plane == 0 {
            (0usize, self.frag_width[0], self.frag_height[0])
        } else {
            let fw = self.frag_width[1];
            let fh = self.frag_height[1];
            if plane == 1 {
                (self.frag_start[1], fw, fh)
            } else {
                (self.frag_start[1] + fw * fh, fw, fh)
            }
        };
        let mut last_dc = [0i16; 3];
        let mut i = first;
        for y in 0..fh {
            for x in 0..fw {
                if self.fragments[i].coding != MODE_COPY {
                    let frame_type = COMPATIBLE[self.fragments[i].coding as usize];
                    let mut transform = 0usize;
                    let (mut vl, mut vul, mut vu, mut vur) = (0i16, 0i16, 0i16, 0i16);
                    if x > 0 {
                        let l = i - 1;
                        vl = self.fragments[l].dc;
                        if COMPATIBLE[self.fragments[l].coding as usize] == frame_type {
                            transform |= 1;
                        }
                    }
                    if y > 0 {
                        let u = i - fw;
                        vu = self.fragments[u].dc;
                        if COMPATIBLE[self.fragments[u].coding as usize] == frame_type {
                            transform |= 4;
                        }
                        if x > 0 {
                            let ul = i - fw - 1;
                            vul = self.fragments[ul].dc;
                            if COMPATIBLE[self.fragments[ul].coding as usize] == frame_type {
                                transform |= 8;
                            }
                        }
                        if x + 1 < fw {
                            let ur = i - fw + 1;
                            vur = self.fragments[ur].dc;
                            if COMPATIBLE[self.fragments[ur].coding as usize] == frame_type {
                                transform |= 2;
                            }
                        }
                    }
                    let predicted = if transform == 0 {
                        last_dc[frame_type as usize] as i32
                    } else {
                        let t = PREDICTOR_TRANSFORM[transform];
                        let mut value = t[0] * vul as i32
                            + t[1] * vu as i32
                            + t[2] * vur as i32
                            + t[3] * vl as i32;
                        value /= 128;
                        if transform == 15 || transform == 13 {
                            if (value - vu as i32).abs() > 128 {
                                value = vu as i32;
                            } else if (value - vl as i32).abs() > 128 {
                                value = vl as i32;
                            } else if (value - vul as i32).abs() > 128 {
                                value = vul as i32;
                            }
                        }
                        value
                    };
                    self.fragments[i].dc = self.fragments[i].dc.wrapping_add(predicted as i16);
                    last_dc[frame_type as usize] = self.fragments[i].dc;
                }
                i += 1;
            }
        }
    }

    fn render(&mut self, keyframe: bool) -> Result<()> {
        let width = self.width;
        let height = self.height;
        let last = self.current.take();
        let golden = self.golden.clone();
        if !keyframe && last.is_none() {
            return Err(Error::Invalid(
                "theora: first frame is not a keyframe".into(),
            ));
        }
        let cw = width >> self.chroma_x_shift;
        let ch = height >> self.chroma_y_shift;
        self.frame_pool.retain(|f| {
            f.widths[0] == width
                && f.heights[0] == height
                && f.widths[1] == cw
                && f.heights[1] == ch
        });
        let mut out = self
            .frame_pool
            .pop()
            .unwrap_or_else(|| Frame::new(width, height, self.chroma_x_shift, self.chroma_y_shift));
        let blank_storage = if last.is_none() || golden.is_none() {
            let need_blank = self.blank.as_ref().is_none_or(|b| {
                b.widths[0] != width
                    || b.heights[0] != height
                    || b.widths[1] != cw
                    || b.heights[1] != ch
            });
            if need_blank {
                self.blank = Some(Arc::new(Frame::new(
                    width,
                    height,
                    self.chroma_x_shift,
                    self.chroma_y_shift,
                )));
            }
            self.blank.clone()
        } else {
            None
        };
        let last_ref = last
            .as_deref()
            .unwrap_or_else(|| blank_storage.as_deref().expect("blank initialized"));
        let golden_ref = golden
            .as_deref()
            .unwrap_or_else(|| blank_storage.as_deref().expect("blank initialized"));

        let c_sb_height = self.c_sb_height;
        for slice in 0..c_sb_height {
            self.render_slice(slice, &mut out, last_ref, golden_ref);
        }
        if self.version < 2
            && self.filter_limit_values[self.qps[0] as usize] != 0
            && !theora_no_filter()
        {
            for plane in 0..3 {
                let row = (self.height >> (3 + u32::from(plane > 0) * self.chroma_y_shift)) - 1;
                self.apply_loop_filter(&mut out, plane, row, row + 1);
            }
        }
        let out = Arc::new(out);
        let old_golden = if keyframe {
            self.golden.replace(Arc::clone(&out))
        } else {
            None
        };
        self.current = Some(out);
        drop(golden);
        for old in [last, old_golden].into_iter().flatten() {
            if let Ok(reclaimed) = Arc::try_unwrap(old)
                && self.frame_pool.len() < 3
            {
                self.frame_pool.push(reclaimed);
            }
        }
        Ok(())
    }

    fn render_slice(&mut self, slice: usize, out: &mut Frame, last: &Frame, golden: &Frame) {
        if slice >= self.c_sb_height {
            return;
        }
        for plane in 0..3 {
            let plane_h = out.heights[plane];
            let stride = out.strides[plane];
            let fw = self.frag_width[usize::from(plane > 0)];
            let fh = self.frag_height[usize::from(plane > 0)];
            let frag_start = if plane == 0 {
                0
            } else if plane == 1 {
                self.frag_start[1]
            } else {
                self.frag_start[1] + self.frag_width[1] * self.frag_height[1]
            };
            let sb_w = if plane > 0 {
                self.c_sb_width
            } else {
                self.y_sb_width
            };
            let mut sb_y = slice << usize::from(plane == 0 && self.chroma_y_shift != 0);
            let slice_height = sb_y + 1 + usize::from(plane == 0 && self.chroma_y_shift != 0);
            while sb_y < slice_height {
                for sb_x in 0..sb_w {
                    for [hx, hy] in HILBERT {
                        let x = 4 * sb_x + hx;
                        let y = 4 * sb_y + hy;
                        if x >= fw || y >= fh {
                            continue;
                        }
                        let fragment = y * fw + x;
                        let index = frag_start + fragment;
                        // Codec row 8*y is display row height-1-8*y; the inverse
                        // transform advances upward in memory.
                        let base = (plane_h - 1 - 8 * y) * stride + 8 * x;
                        let step = -(stride as isize);
                        let coding = self.fragments[index].coding;
                        if coding == MODE_COPY {
                            let src_plane = &last.planes[plane];
                            let dst_plane = &mut out.planes[plane];
                            for row in 0..8 {
                                let src = (plane_h - 1 - 8 * y - row) * stride + 8 * x;
                                let dst = (base as isize + row as isize * step) as usize;
                                dst_plane[dst..dst + 8].copy_from_slice(&src_plane[src..src + 8]);
                            }
                            continue;
                        }
                        let (mx, my) = if coding > MODE_INTRA && coding != MODE_USING_GOLDEN {
                            let mv = self.motion_val[usize::from(plane > 0)][fragment];
                            (mv[0] as i32, mv[1] as i32)
                        } else {
                            (0, 0)
                        };
                        let source = if coding == MODE_USING_GOLDEN || coding == MODE_GOLDEN_MV {
                            golden
                        } else {
                            last
                        };
                        if coding != MODE_INTRA {
                            let sx = (mx >> 1) + 8 * x as i32;
                            let sy = (my >> 1) + 8 * y as i32;
                            copy_block(
                                &mut out.planes[plane],
                                base,
                                step,
                                source,
                                plane,
                                sx,
                                sy,
                                mx,
                                my,
                            );
                        }
                        let mut block = [0i16; 64];
                        let inter = i32::from(coding != MODE_INTRA);
                        let last_index = self.vp3_dequant(index, plane, inter, &mut block);
                        let dst = &mut out.planes[plane];
                        if coding == MODE_INTRA {
                            idct_put(&mut block, dst, base, step);
                        } else if last_index != 0 {
                            idct_add(&mut block, dst, base, step);
                        } else {
                            idct_dc_add(&mut block, dst, base, step);
                        }
                    }
                }
                if self.version < 2
                    && self.filter_limit_values[self.qps[0] as usize] != 0
                    && !theora_no_filter()
                {
                    let ystart = 4 * sb_y - usize::from(sb_y > 0);
                    let yend = (4 * sb_y + 3).min(fh - 1);
                    self.apply_loop_filter(out, plane, ystart, yend);
                }
                sb_y += 1;
            }
        }
    }

    fn vp3_dequant(&mut self, frag: usize, plane: usize, inter: i32, block: &mut [i16; 64]) -> i32 {
        let qpi = self.fragments[frag].qpi as usize;
        let dequant = &self.qmat[qpi][inter as usize][plane];
        let mut i = 0usize;
        loop {
            if i >= 64 {
                i = 63;
                break;
            }
            let cursor = self.dct_cursor[plane][i];
            let tokens = &mut self.dct_tokens[plane][i];
            if cursor >= tokens.len() {
                // Malformed stream: treat as an end of block.
                i = i.saturating_sub(1);
                break;
            }
            let token = tokens[cursor] as i32;
            match token & 3 {
                0 => {
                    let run = token >> 2;
                    if run <= 1 {
                        self.dct_cursor[plane][i] += 1;
                    } else {
                        tokens[cursor] = (token - 4) as i16;
                    }
                    break;
                }
                1 => {
                    self.dct_cursor[plane][i] += 1;
                    i += ((token >> 2) & 0x7f) as usize;
                    if i > 63 {
                        break;
                    }
                    let pos = idct_scantable(i);
                    block[pos] = ((token >> 9) * dequant[pos]) as i16;
                    i += 1;
                }
                _ => {
                    let pos = idct_scantable(i);
                    block[pos] = ((token >> 2) * dequant[pos]) as i16;
                    self.dct_cursor[plane][i] += 1;
                    i += 1;
                }
            }
        }
        block[0] = (self.fragments[frag].dc as i32 * self.qmat[0][inter as usize][plane][0]) as i16;
        i as i32
    }

    fn apply_loop_filter(&mut self, frame: &mut Frame, plane: usize, ystart: usize, yend: usize) {
        let width = self.frag_width[usize::from(plane > 0)];
        let height = self.frag_height[usize::from(plane > 0)];
        let plane_start = if plane == 0 {
            0
        } else if plane == 1 {
            self.frag_start[1]
        } else {
            self.frag_start[1] + self.frag_width[1] * self.frag_height[1]
        };
        let mut fragment = plane_start + ystart * width;
        let stride = frame.strides[plane];
        for y in ystart..yend.min(height) {
            for x in 0..width {
                if self.fragments[fragment].coding != MODE_COPY {
                    if x > 0 {
                        h_loop_filter(
                            &mut frame.planes[plane],
                            stride,
                            frame.heights[plane],
                            8 * x,
                            8 * y,
                            &self.bounding,
                        );
                    }
                    if y > 0 {
                        v_loop_filter(
                            &mut frame.planes[plane],
                            stride,
                            frame.heights[plane],
                            8 * x,
                            8 * y,
                            &self.bounding,
                        );
                    }
                    if x < width - 1 && self.fragments[fragment + 1].coding == MODE_COPY {
                        h_loop_filter(
                            &mut frame.planes[plane],
                            stride,
                            frame.heights[plane],
                            8 * x + 8,
                            8 * y,
                            &self.bounding,
                        );
                    }
                    if y < height - 1 && self.fragments[fragment + width].coding == MODE_COPY {
                        v_loop_filter(
                            &mut frame.planes[plane],
                            stride,
                            frame.heights[plane],
                            8 * x,
                            8 * y + 8,
                            &self.bounding,
                        );
                    }
                }
                fragment += 1;
            }
        }
    }

    pub fn make_frame(&self, pts: i64) -> VideoFrame {
        let format = if self.chroma_x_shift == 1 && self.chroma_y_shift == 1 {
            PixelFormat::Yuv420p
        } else if self.chroma_x_shift == 1 {
            PixelFormat::Yuv422p
        } else {
            PixelFormat::Yuv444p
        };
        let mut planes = Vec::new();
        if let Some(frame) = &self.current {
            for plane in 0..3 {
                let shift = u32::from(plane > 0);
                let w = self.visible_width >> (shift * self.chroma_x_shift);
                let h = self.visible_height >> (shift * self.chroma_y_shift);
                let ox = self.offset_x >> (shift * self.chroma_x_shift);
                let oy = self.offset_y >> (shift * self.chroma_y_shift);
                let mut data = Vec::with_capacity(w * h);
                for row in 0..h {
                    let start = (oy + row) * frame.strides[plane] + ox;
                    data.extend_from_slice(&frame.planes[plane][start..start + w]);
                }
                planes.push(rpv_core::Plane { stride: w, data });
            }
        }
        VideoFrame::new(rpv_core::VideoFrameParts {
            pts,
            width: self.visible_width as u32,
            height: self.visible_height as u32,
            format,
            color: ColorInfo {
                matrix: 0,
                primaries: 0,
                transfer: 0,
                full_range: false,
            },
            planes,
        })
    }

    pub fn has_frame(&self) -> bool {
        self.frame_ready && self.current.is_some()
    }

    pub fn clear_frame(&mut self) {
        self.frame_ready = false;
    }

    pub fn reset(&mut self) {
        self.current = None;
        self.golden = None;
        self.blank = None;
        self.frame_pool.clear();
        self.frame_ready = false;
        self.packet_pts = 0;
        self.qps = [-1; 3];
        self.nqps = 0;
    }

    pub fn packet_pts(&self) -> i64 {
        self.packet_pts
    }

    /// Decode one standalone packet (used by the conformance harness).
    pub fn decode_packet(&mut self, data: &[u8], pts: i64) -> Result<Option<VideoFrame>> {
        self.send_packet(data, pts)?;
        if self.has_frame() {
            self.frame_ready = false;
            Ok(Some(self.make_frame(self.packet_pts)))
        } else {
            Ok(None)
        }
    }
}

/// `RSHIFT` for two bits: positive values round to nearest, negative ones
/// round toward minus infinity (the reference macro subtracts one first).
fn rshift2(value: i32) -> i32 {
    if value > 0 {
        (value + 2) >> 2
    } else {
        (value + 1) >> 2
    }
}

fn rshift1(value: i32) -> i32 {
    if value > 0 {
        (value + 1) >> 1
    } else {
        value >> 1
    }
}

fn transpose(i: usize) -> usize {
    ((i >> 3) | ((i & 7) << 3)) & 63
}

fn idct_scantable(i: usize) -> usize {
    transpose(ZIGZAG[i] as usize)
}

fn read_huffman_tree(br: &mut BitReader, length: u8, entries: &mut Vec<(u8, u8)>) -> Result<()> {
    if br.read_bool()? {
        if entries.len() >= 32 {
            return Err(Error::Invalid("theora: huffman tree overflow".into()));
        }
        let token = br.read(5)? as u8;
        entries.push((length, token));
    } else {
        if length >= 31 {
            return Err(Error::Invalid("theora: huffman tree too deep".into()));
        }
        read_huffman_tree(br, length + 1, entries)?;
        read_huffman_tree(br, length + 1, entries)?;
    }
    Ok(())
}

fn split_xiph_headers(extradata: &[u8]) -> Result<([&[u8]; 3], [usize; 3])> {
    let mut lengths = [0usize; 3];
    let mut starts = [0usize; 3];
    if extradata.len() >= 6 && u16::from_be_bytes([extradata[0], extradata[1]]) == 42 {
        let mut at = 0usize;
        for i in 0..3 {
            if at + 2 > extradata.len() {
                return Err(Error::Invalid("theora: truncated extradata".into()));
            }
            let len = u16::from_be_bytes([extradata[at], extradata[at + 1]]) as usize;
            at += 2;
            lengths[i] = len;
            starts[i] = at;
            at += len;
            if at > extradata.len() {
                return Err(Error::Invalid("theora: truncated extradata".into()));
            }
        }
    } else if extradata.len() >= 3 && extradata[0] == 2 {
        let mut at = 1usize;
        let mut overall = 3usize;
        for length in lengths.iter_mut().take(2) {
            let mut len = 0usize;
            while overall < extradata.len() && extradata[at] == 0xff {
                len += 0xff;
                overall += 0xff + 1;
                at += 1;
            }
            if at >= extradata.len() {
                return Err(Error::Invalid("theora: truncated extradata".into()));
            }
            len += extradata[at] as usize;
            overall += extradata[at] as usize;
            at += 1;
            if overall > extradata.len() {
                return Err(Error::Invalid("theora: truncated extradata".into()));
            }
            *length = len;
        }
        lengths[2] = extradata.len() - overall;
        starts[0] = at;
        starts[1] = starts[0] + lengths[0];
        starts[2] = starts[1] + lengths[1];
    } else {
        return Err(Error::Invalid(
            "theora: unsupported extradata layout".into(),
        ));
    }
    let header0 = &extradata[starts[0]..starts[0] + lengths[0]];
    let header1 = &extradata[starts[1]..starts[1] + lengths[1]];
    let header2 = &extradata[starts[2]..starts[2] + lengths[2]];
    Ok(([header0, header1, header2], lengths))
}

#[inline]
fn clip8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

#[allow(clippy::too_many_arguments)]
fn copy_block(
    dst: &mut [u8],
    base: usize,
    step: isize,
    source: &Frame,
    plane: usize,
    sx: i32,
    sy: i32,
    mx: i32,
    my: i32,
) {
    let hy = (my & 1) as usize;
    let hx = (mx & 1) as usize;
    for row in 0..8 {
        for col in 0..8 {
            let x = sx + col;
            let y = sy + row;
            let p00 = source.get_codec(plane, x as isize, y as isize);
            let value = match (hx, hy) {
                (0, 0) => p00,
                (1, 0) => {
                    let p01 = source.get_codec(plane, (x + 1) as isize, y as isize);
                    ((p00 as u32 + p01 as u32) >> 1) as u8
                }
                (0, 1) => {
                    let p10 = source.get_codec(plane, x as isize, (y + 1) as isize);
                    ((p00 as u32 + p10 as u32) >> 1) as u8
                }
                _ => {
                    let d = if (mx ^ my) < 0 { -1i32 } else { 0i32 };
                    let (ax, ay, bx, by) = if d == 0 {
                        (x + 1, y + 1, x, y)
                    } else {
                        (x + 1, y, x, y + 1)
                    };
                    let a = source.get_codec(plane, ax as isize, ay as isize) as u32;
                    let b = source.get_codec(plane, bx as isize, by as isize) as u32;
                    ((a + b) >> 1) as u8
                }
            };
            let at = (base as isize + row as isize * step + col as isize) as usize;
            dst[at] = value;
        }
    }
}

fn h_loop_filter(
    data: &mut [u8],
    stride: usize,
    height: usize,
    x: usize,
    y: usize,
    bounding: &[i32],
) {
    for row in 0..8 {
        let drow = height - 1 - (y + row);
        let pos = drow * stride + x;
        if x < 2 || x + 1 >= stride {
            continue;
        }
        let filter = (data[pos - 2] as i32 - data[pos + 1] as i32)
            + (data[pos] as i32 - data[pos - 1] as i32) * 3;
        let index = ((filter + 4) >> 3) + 127;
        if !(0..bounding.len() as i32).contains(&index) {
            continue;
        }
        let value = bounding[index as usize];
        data[pos - 1] = clip8(data[pos - 1] as i32 + value);
        data[pos] = clip8(data[pos] as i32 - value);
    }
}

fn v_loop_filter(
    data: &mut [u8],
    stride: usize,
    height: usize,
    x: usize,
    y: usize,
    bounding: &[i32],
) {
    for col in 0..8 {
        let drow = height - 1 - y;
        let pos = drow * stride + x + col;
        if y < 2 || pos + 2 * stride >= data.len() {
            continue;
        }
        let filter = (data[pos + 2 * stride] as i32 - data[pos - stride] as i32)
            + (data[pos] as i32 - data[pos + stride] as i32) * 3;
        let index = ((filter + 4) >> 3) + 127;
        if !(0..bounding.len() as i32).contains(&index) {
            continue;
        }
        let value = bounding[index as usize];
        data[pos + stride] = clip8(data[pos + stride] as i32 + value);
        data[pos] = clip8(data[pos] as i32 - value);
    }
}

#[cfg(test)]
mod reset_tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind, VideoDecoder};
    #[test]
    fn reset_uses_new_setup_scales_even_when_the_qi_does_not_change() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.ogv");
        let mut demux = rpv_ogg::OggDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let packet = demux.read_packet().unwrap().unwrap();
        let mut warmed = Decoder::new(&info.extradata).unwrap();
        warmed.send(&packet).unwrap();
        warmed.receive().unwrap();
        warmed.reset();
        let mut fresh = Decoder::new(&info.extradata).unwrap();
        for decoder in [&mut warmed, &mut fresh] {
            for scale in decoder.coded_dc_scale.iter_mut().flatten() {
                *scale = scale.saturating_mul(2);
            }
            decoder.send(&packet).unwrap();
        }
        let actual = warmed.receive().unwrap().unwrap();
        let expected = fresh.receive().unwrap().unwrap();
        assert!(
            actual
                .planes
                .iter()
                .zip(&expected.planes)
                .all(|(a, b)| a.data == b.data)
        );
    }
}
