#![forbid(unsafe_code)]
//! H.264 software video decoding (phase 4): I macroblocks and P/B
//! macroblocks of progressive 4:2:0 streams of 8 or 10 bit depth (High
//! and High 10 profiles, the 8x8 transform included), with both CAVLC
//! and CABAC entropy coding.
//!
//! The decoder reuses the syntax parsing and output ordering of `rpv-h264`
//! and adds pixel reconstruction: I_PCM, Intra_4x4 and Intra_16x16
//! macroblocks, intra chroma prediction, P and B slices with motion
//! prediction, P_Skip, spatial and temporal B_Direct, weighted
//! prediction, dequantisation with SPS/PPS scaling matrices, the integer
//! 4x4 transform with the Hadamard DC of Intra_16x16 and chroma DC, the
//! 8x8 transform of Intra_8x8 and inter macroblocks, and the complete
//! deblocking filter. Output is 4:2:0 at the coded bit depth (`yuv420p`
//! or `yuv420p10le`).

mod cabac;
mod cabac_tables;
mod cavlc;
mod cavlc_tables;
mod deblock;
mod entropy;
mod inter;
mod intra;
mod mc;
mod picture;
mod refs;
mod transform;

use rpv_core::Result;
use rpv_core::{ColorInfo, Error, PixelFormat, Plane, VideoDecoder, VideoFrame};
use rpv_h264::syntax::{Pps, PredWeights, Sps};
use rpv_h264::{Event, Params, Parser, Picture as ParserPicture};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

fn unsupported(s: &str) -> Error {
    Error::Unsupported(format!("H.264 software: {s}"))
}

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 software: {s}"))
}

const MAX_CODED_PIXELS: u64 = 4096 * 4096;
const MAX_RECONSTRUCTION_BYTES: usize = 384 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 128 * 1024 * 1024;
const MAX_OUTPUT_FRAMES: usize = 64;
const MAX_SLICES: usize = 4096;

/// SubWidthC and SubHeightC of the supported chroma formats (Table 6-1).
fn chroma_subsampling(sps: &Sps) -> (u64, u64) {
    match sps.chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    }
}

fn output_bytes(sps: &Sps) -> Result<usize> {
    let (w, h) = (u64::from(sps.width), u64::from(sps.height));
    let (sx, sy) = chroma_subsampling(sps);
    let samples = w
        .checked_mul(h)
        .and_then(|l| {
            w.div_ceil(sx)
                .checked_mul(h.div_ceil(sy))
                .and_then(|c| l.checked_add(c * 2))
        })
        .and_then(|n| n.checked_mul(u64::from(sps.depth_luma.div_ceil(8))))
        .ok_or_else(|| unsupported("output size overflow"))?;
    usize::try_from(samples).map_err(|_| unsupported("output size overflow"))
}

fn picture_storage_budget(sps: &Sps, slices: usize) -> Result<usize> {
    let mbs = u64::from(sps.width_mbs) * u64::from(sps.height_map_units);
    if mbs == 0 || mbs > MAX_CODED_PIXELS / 256 || slices > MAX_SLICES {
        return Err(unsupported("coded geometry/slice count exceeds CPU budget"));
    }
    // Includes temporary reconstruction, retained motion and lists, and
    // per-macroblock slice state. All products follow the bounded MB count.
    let per_mb = (match sps.chroma {
        1 => 768,
        2 => 1024,
        _ => 1536,
    }) + 16 * std::mem::size_of::<picture::Motion>()
        + 16 * std::mem::size_of::<[[u8; 2]; 2]>()
        + std::mem::size_of::<picture::MbState>()
        + std::mem::size_of::<u16>();
    Ok(mbs as usize * per_mb + slices * (64 + std::mem::size_of::<picture::SliceParams>()))
}

fn prune_obsolete_missing(events: &mut Vec<Event>) {
    // Start with every final DPB slot potentially needed by the next packet.
    // Walk lifetimes backwards: a Free separates generations of that slot.
    let mut needed = [true; 256];
    let mut keep = vec![true; events.len()];
    for (i, event) in events.iter().enumerate().rev() {
        match event {
            Event::Free { slot } => needed[*slot as usize] = false,
            Event::Output { slot, .. } => needed[*slot as usize] = true,
            Event::Decode(pic) => {
                keep[i] = !pic.missing || needed[pic.slot as usize];
                needed[pic.slot as usize] = false;
                if keep[i] {
                    for (slot, _) in &pic.references {
                        needed[*slot as usize] = true;
                    }
                }
            }
            Event::Params(_) => {}
        }
    }
    let mut index = 0;
    events.retain(|_| {
        let retain = keep[index];
        index += 1;
        retain
    });
}

/// A fully reconstructed picture: deblocked planes with padding, plus
/// the per 4x4 block motion data and reference list identities that
/// B_Direct of later pictures reads as the colocated picture.
struct Decoded {
    metadata: rpv_core::VideoMetadata,
    stride: usize,
    chroma_stride: usize,
    luma: Vec<u16>,
    cb: Vec<u16>,
    cr: Vec<u16>,
    motion: Vec<picture::Motion>,
    mb_slice: Vec<u16>,
    /// Per slice of the picture: the identity (DPB slot, `u16::MAX` for
    /// none) of its list 0 entries.
    lists: Vec<[u16; 32]>,
}

impl Decoded {
    fn storage_bytes(&self) -> usize {
        (self.luma.capacity() + self.cb.capacity() + self.cr.capacity()) * 2
            + self.motion.capacity() * std::mem::size_of::<picture::Motion>()
            + self.mb_slice.capacity() * 2
            + self.lists.capacity() * 64
    }
}

/// Checks that a picture is inside the scope of this decoder: progressive
/// 4:2:0 pictures of 8 or 10 bit depth, CAVLC or CABAC, 4x4 and 8x8
/// transforms, no FMO.
fn check_scope(sps: &Sps, pps: &Pps, pic: &ParserPicture) -> Result<()> {
    if !matches!(sps.chroma, 1..=3) || sps.separate_plane {
        return Err(unsupported(
            "chroma format is monochrome or separate colour planes",
        ));
    }
    picture_storage_budget(sps, pic.slices.len())?;
    if sps.qp_bypass {
        return Err(unsupported("transform bypass is not implemented"));
    }
    // The output pixel formats above 10 bit (yuv420p12le and friends)
    // are not wired into the frame contract yet, so depths above 10
    // stay out of the declared scope for now.
    if !matches!(sps.depth_luma, 8 | 10) || !matches!(sps.depth_chroma, 8 | 10) {
        return Err(unsupported("bit depth is outside 8..=10"));
    }
    if sps.depth_luma != sps.depth_chroma {
        return Err(unsupported("mixed luma/chroma bit depths"));
    }
    if !sps.frame_only {
        return Err(unsupported("field pictures"));
    }
    if sps.mbaff {
        return Err(unsupported("MBAFF frame/field macroblock pairs"));
    }
    if pps.groups > 1 {
        return Err(unsupported("FMO slice groups"));
    }
    if pic.slices.iter().any(|s| matches!(s.kind % 5, 3 | 4)) {
        return Err(unsupported("SP/SI slices"));
    }
    Ok(())
}

/// Reconstructs one picture from the parser's bitstream (clauses 8.3,
/// 8.4 and 8.5) and applies the deblocking filter.
fn decode_one(
    slots: &HashMap<u8, (Arc<Sps>, Arc<Decoded>)>,
    sps: &Sps,
    pps: &Pps,
    pic: &ParserPicture,
) -> Result<Decoded> {
    check_scope(sps, pps, pic)?;
    let retained: usize = slots.values().map(|(_, d)| d.storage_bytes()).sum();
    let scratch = picture_storage_budget(sps, pic.slices.len())?;
    if scratch > MAX_RECONSTRUCTION_BYTES.saturating_sub(retained) {
        return Err(unsupported(
            "aggregate DPB/reconstruction memory budget exceeded",
        ));
    }
    let stride = sps.width_mbs as usize * 16;
    let chroma_stride = if sps.chroma == 3 { stride } else { stride / 2 };
    let chroma_rows = sps.height_map_units as usize * if sps.chroma == 1 { 8 } else { 16 };
    let coded = (stride, sps.height_map_units as usize * 16);
    if pic.missing {
        // Non-existing pictures of frame number gaps: gray fill, matching
        // the concealment of the software oracle without a prior
        // reference, and zeroed motion data (every block of the
        // concealed picture seems to reference index zero).
        let gray = 1u16 << (sps.depth_luma - 1);
        return Ok(Decoded {
            metadata: metadata_of(sps, pic.hdr),
            stride,
            chroma_stride,
            luma: vec![gray; stride * coded.1],
            cb: vec![gray; chroma_stride * chroma_rows],
            cr: vec![gray; chroma_stride * chroma_rows],
            motion: vec![picture::Motion::default(); coded.0 / 16 * coded.1 / 16 * 16],
            mb_slice: vec![0; coded.0 / 16 * coded.1 / 16],
            lists: vec![[u16::MAX; 32]; pic.slices.len()],
        });
    }
    // Reference metadata and pictures of this picture's DPB view, in the
    // order the parser reports the references.
    let meta: Vec<refs::RefMeta> = pic
        .references
        .iter()
        .map(|(slot, info)| refs::RefMeta {
            slot: *slot,
            frame_num: info.FrameNum,
            long: (info.flags.used_for_long_term_reference() == 1).then_some(info.FrameNum as u32),
            poc: info.PicOrderCnt[0],
            missing: info.flags.is_non_existing() == 1,
        })
        .collect();
    let mut ref_pics = Vec::with_capacity(meta.len());
    for (slot, _) in &pic.references {
        let (reference_sps, decoded) = slots
            .get(slot)
            .ok_or_else(|| invalid("reference slot not decoded yet"))?;
        if reference_sps.width_mbs != sps.width_mbs
            || reference_sps.height_map_units != sps.height_map_units
            || reference_sps.depth_luma != sps.depth_luma
            || reference_sps.depth_chroma != sps.depth_chroma
            || reference_sps.chroma != sps.chroma
            || decoded.stride != coded.0
            || decoded.chroma_stride != chroma_stride
            || decoded.luma.len() != coded.0 * coded.1
            || decoded.cb.len() != chroma_stride * chroma_rows
            || decoded.cr.len() != chroma_stride * chroma_rows
            || decoded.motion.len() != coded.0 * coded.1 / 16
            || decoded.mb_slice.len() != coded.0 * coded.1 / 256
        {
            return Err(unsupported("incompatible SPS/reference geometry or depth"));
        }
        ref_pics.push(mc::RefPic {
            luma: &decoded.luma,
            cb: &decoded.cb,
            cr: &decoded.cr,
            stride: decoded.stride,
            width: coded.0,
            height: coded.1,
            chroma_height: chroma_rows,
            depth: sps.depth_luma as u32,
        });
    }
    let default_weights = PredWeights {
        luma_log2: 0,
        chroma_log2: 0,
        luma: [[(1, 0); 32]; 2],
        chroma: [[[(1, 0); 2]; 32]; 2],
    };
    let curr_poc = pic.header.PicOrderCnt[0];
    // Per slice: the flattened reference lists, the colocated picture of B
    // slices, the weight table flag and the list 0 identities. The contexts
    // borrow them, so they live for the whole picture decode.
    let mut lists0 = Vec::with_capacity(pic.slices.len());
    let mut lists1 = Vec::with_capacity(pic.slices.len());
    let mut colocateds = Vec::with_capacity(pic.slices.len());
    let mut use_weights = Vec::with_capacity(pic.slices.len());
    let mut lists = Vec::with_capacity(pic.slices.len());
    for slice in &pic.slices {
        if slice.kind % 5 == 2 {
            lists0.push(Vec::new());
            lists1.push(Vec::new());
            colocateds.push(None);
            use_weights.push(false);
            lists.push([u16::MAX; 32]);
            continue;
        }
        let (l0, l1) = refs::build_lists(sps, slice, &meta, curr_poc)?;
        // The modification syntax can leave "no picture" entries; the
        // builder already concealed them, so flatten the picture indices.
        lists0.push(l0.iter().map(|e| e.unwrap_or(0)).collect());
        lists1.push(l1.iter().map(|e| e.unwrap_or(0)).collect());
        let weights = slice.weights.as_deref().unwrap_or(&default_weights);
        use_weights.push(slice_active(slice).iter().any(|&(list, n)| {
            (0..n).any(|i| {
                weights.luma[list][i] != (1 << weights.luma_log2, 0)
                    || weights.chroma[list][i]
                        .iter()
                        .any(|&c| c != (1 << weights.chroma_log2, 0))
            })
        }));
        if slice.kind % 5 == 1 {
            let entry = *lists1
                .last()
                .unwrap()
                .first()
                .ok_or_else(|| invalid("B slice without list 1"))?;
            let slot = meta[entry as usize].slot;
            let (_, decoded) = slots
                .get(&slot)
                .ok_or_else(|| invalid("colocated slot not decoded yet"))?;
            colocateds.push(Some(inter::Colocated {
                motion: &decoded.motion,
                lists: &decoded.lists,
                mb_slice: &decoded.mb_slice,
                long_term: meta[entry as usize].long.is_some(),
            }));
        } else {
            colocateds.push(None);
        }
        let mut identity = [u16::MAX; 32];
        for (i, &e) in lists0.last().unwrap().iter().enumerate() {
            identity[i] = u16::from(meta[e as usize].slot);
        }
        lists.push(identity);
    }
    let mut ctxs = Vec::with_capacity(pic.slices.len());
    for (index, slice) in pic.slices.iter().enumerate() {
        if slice.kind % 5 == 2 {
            ctxs.push(None);
            continue;
        }
        ctxs.push(Some(inter::InterCtx {
            sps,
            pps,
            slice,
            refs: &ref_pics,
            meta: &meta,
            list0: &lists0[index],
            list1: &lists1[index],
            col: colocateds[index].as_ref(),
            poc: curr_poc,
            use_weight: use_weights[index],
            weights: slice.weights.as_deref().unwrap_or(&default_weights),
        }));
    }
    // The contexts borrow `ref_pics` and the decoded references; decode
    // before returning them to the mutable decoder state.
    let ctx_refs: Vec<Option<&inter::InterCtx<'_>>> = ctxs.iter().map(|c| c.as_ref()).collect();
    let mut frame = picture::decode_picture(
        sps,
        pps,
        &pic.slices,
        &pic.bitstream,
        &pic.offsets,
        &ctx_refs,
    )?;
    deblock::deblock_picture(
        &mut frame,
        [pps.chroma_qp as i32, pps.second_chroma_qp as i32],
    );
    Ok(Decoded {
        metadata: metadata_of(sps, pic.hdr),
        stride,
        chroma_stride,
        luma: frame.luma,
        cb: frame.cb,
        cr: frame.cr,
        motion: frame.motion,
        mb_slice: frame.mb.iter().map(|m| m.slice as u16).collect(),
        lists,
    })
}

/// Per list of one slice: the list index and its active reference count.
fn slice_active(slice: &rpv_h264::syntax::Slice) -> Vec<(usize, usize)> {
    if slice.kind % 5 == 1 {
        vec![
            (0, slice.active_refs[0] as usize),
            (1, slice.active_refs[1] as usize),
        ]
    } else {
        vec![(0, slice.active_refs[0] as usize)]
    }
}

/// Colour description of a picture from its VUI (unspecified when absent,
/// which is what the software oracle reports).
fn color_info(sps: &Sps) -> ColorInfo {
    sps.vui.as_ref().map(|v| v.color).unwrap_or(ColorInfo {
        matrix: 2,
        primaries: 2,
        transfer: 2,
        full_range: false,
    })
}

fn metadata_of(sps: &Sps, hdr: rpv_core::hdr::HdrState) -> rpv_core::VideoMetadata {
    let vui = sps.vui.as_ref();
    rpv_core::VideoMetadata::h26x(
        color_info(sps),
        sps.depth_luma,
        vui.is_some_and(|v| v.colour_description),
        vui.is_some_and(|v| v.video_signal),
        vui.and_then(|v| v.chroma_loc),
        hdr,
    )
}

/// Crops the padded planes into tightly packed `VideoFrame` planes. Above
/// 8 bit each sample packs into little-endian bytes, the exact byte
/// sequence `framemd5 -pix_fmt yuv420p10le` hashes.
fn crop(decoded: &Decoded, sps: &Sps, pts: i64) -> VideoFrame {
    let (w, h) = (sps.width as usize, sps.height as usize);
    let (sx, sy) = chroma_subsampling(sps);
    let (sx, sy) = (sx as usize, sy as usize);
    let (cw, ch) = (w.div_ceil(sx), h.div_ceil(sy));
    let bytes = (sps.depth_luma as usize).div_ceil(8);
    // frame_cropping offsets the output region on every side in units of
    // CropUnitX/CropUnitY, the chroma subsampling of frames (clause 7.4.2.1.1).
    let (luma_x, luma_y) = (sx * sps.crop[0] as usize, sy * sps.crop[2] as usize);
    let (chroma_x, chroma_y) = (sps.crop[0] as usize, sps.crop[2] as usize);
    let mut planes = Vec::with_capacity(3);
    for (src, src_stride, width, height, off_x, off_y) in [
        (&decoded.luma, decoded.stride, w, h, luma_x, luma_y),
        (
            &decoded.cb,
            decoded.chroma_stride,
            cw,
            ch,
            chroma_x,
            chroma_y,
        ),
        (
            &decoded.cr,
            decoded.chroma_stride,
            cw,
            ch,
            chroma_x,
            chroma_y,
        ),
    ] {
        let mut data = Vec::with_capacity(width * height * bytes);
        for row in 0..height {
            let at = (off_y + row) * src_stride + off_x;
            if bytes == 1 {
                data.extend(src[at..at + width].iter().map(|&s| s as u8));
            } else {
                for &sample in &src[at..at + width] {
                    data.extend_from_slice(&sample.to_le_bytes());
                }
            }
        }
        planes.push(Plane {
            stride: width * bytes,
            data,
        });
    }
    VideoFrame::new(rpv_core::VideoFrameParts {
        pts,
        width: sps.width,
        height: sps.height,
        format: match (sps.chroma, bytes) {
            (2, 1) => PixelFormat::Yuv422p,
            (2, _) => PixelFormat::Yuv422p10,
            (3, 1) => PixelFormat::Yuv444p,
            (3, _) => PixelFormat::Yuv444p10,
            (_, 1) => PixelFormat::Yuv420p,
            _ => PixelFormat::Yuv420p10,
        },
        color: color_info(sps),
        planes,
    })
    .with_metadata(decoded.metadata)
}

type HeldPicture = (Arc<Sps>, Arc<Decoded>, i64);

enum QueuedFrame {
    Ready(VideoFrame),
    Held(HeldPicture),
}
impl QueuedFrame {
    fn bytes(&self) -> usize {
        match self {
            Self::Ready(frame) => frame.planes.iter().map(|p| p.data.len()).sum(),
            Self::Held((sps, _, _)) => output_bytes(sps).expect("validated output geometry"),
        }
    }
    fn materialize(self) -> VideoFrame {
        match self {
            Self::Ready(frame) => frame,
            Self::Held((sps, decoded, pts)) => crop(&decoded, &sps, pts),
        }
    }
    #[cfg(test)]
    fn identity(&self) -> u64 {
        match self {
            Self::Ready(frame) => frame.identity(),
            Self::Held(_) => panic!("expected ready frame"),
        }
    }
}

/// Software H.264 `VideoDecoder` on top of the `rpv-h264` parser.
pub struct Decoder {
    parser: Parser,
    sps: BTreeMap<u8, Arc<Sps>>,
    pps: BTreeMap<u8, Arc<Pps>>,
    /// Decoded pictures per DPB slot, with the SPS needed to crop them.
    slots: HashMap<u8, (Arc<Sps>, Arc<Decoded>)>,
    frames: VecDeque<QueuedFrame>,
    checkpoint: Vec<HeldPicture>,
    unoutput: HashSet<u8>,
    queued_bytes: usize,
    recovering: bool,
    #[cfg(test)]
    decoded_attempts: usize,
}

impl Decoder {
    /// Creates a decoder for one H.264 stream.
    pub fn new(info: &rpv_core::StreamInfo) -> Result<Self> {
        Ok(Self {
            parser: Parser::new(info)?,
            sps: BTreeMap::new(),
            pps: BTreeMap::new(),
            slots: HashMap::new(),
            frames: VecDeque::new(),
            checkpoint: Vec::new(),
            unoutput: HashSet::new(),
            queued_bytes: 0,
            recovering: false,
            #[cfg(test)]
            decoded_attempts: 0,
        })
    }

    /// Signals the end of the stream; pending pictures are decoded and
    /// queued, mirroring `BridgeVideoDecoder::finish`.
    pub fn finish(&mut self) -> Result<()> {
        if self.recovering {
            return Ok(());
        }
        self.checkpoint = self.pending_complete();
        let mut events = match self.parser.end_access_unit() {
            Ok(events) => events,
            Err(error) => {
                self.preserve_checkpoint();
                self.reset_references(false);
                return Err(error);
            }
        };
        events.extend(self.parser.flush());
        let result = self.handle(events);
        if result.is_err() {
            self.preserve_checkpoint();
        } else {
            self.checkpoint.clear();
        }
        result
    }

    fn pending_complete(&self) -> Vec<HeldPicture> {
        self.parser
            .pending_outputs()
            .into_iter()
            .filter_map(|(slot, pts)| {
                self.slots
                    .get(&slot)
                    .map(|(sps, decoded)| (sps.clone(), decoded.clone(), pts))
            })
            .collect()
    }

    fn preserve_checkpoint(&mut self) {
        for picture in self.checkpoint.drain(..) {
            let frame = QueuedFrame::Held(picture);
            self.queued_bytes += frame.bytes();
            self.frames.push_back(frame);
        }
        debug_assert!(self.frames.len() <= MAX_OUTPUT_FRAMES);
        debug_assert!(self.queued_bytes <= MAX_OUTPUT_BYTES);
    }

    fn reconstruction_bytes(&self) -> usize {
        let mut seen = HashSet::new();
        let retained = self
            .slots
            .values()
            .map(|(_, d)| d)
            .chain(self.checkpoint.iter().map(|(_, d, _)| d))
            .chain(self.frames.iter().filter_map(|f| match f {
                QueuedFrame::Held((_, d, _)) => Some(d),
                _ => None,
            }));
        retained
            .filter(|d| seen.insert(Arc::as_ptr(d)))
            .map(|d| d.storage_bytes())
            .sum()
    }

    fn reset_references(&mut self, keep_random_access: bool) {
        self.recovering = !self.parser.recover_after_error(keep_random_access);
        self.slots.clear();
        self.unoutput.clear();
    }

    fn handle(&mut self, events: Vec<Event>) -> Result<()> {
        let count = self.frames.len();
        let bytes = self.queued_bytes;
        let result = self.handle_inner(events);
        if result.is_err() {
            self.frames.truncate(count);
            self.queued_bytes = bytes;
            self.reset_references(true);
        }
        result
    }

    fn handle_inner(&mut self, mut events: Vec<Event>) -> Result<()> {
        prune_obsolete_missing(&mut events);
        let mut work = 0usize;
        for event in events {
            match event {
                Event::Params(p) => {
                    let Params { sps, pps } = p;
                    self.sps.insert(sps.id, sps);
                    self.pps.insert(pps.id, pps);
                }
                Event::Decode(pic) => {
                    #[cfg(test)]
                    {
                        self.decoded_attempts += 1;
                    }
                    let sps = self
                        .sps
                        .get(&pic.header.seq_parameter_set_id)
                        .ok_or_else(|| invalid("picture without SPS"))?
                        .clone();
                    let pps = self
                        .pps
                        .get(&pic.header.pic_parameter_set_id)
                        .ok_or_else(|| invalid("picture without PPS"))?
                        .clone();
                    check_scope(&sps, &pps, &pic)?;
                    let bytes = picture_storage_budget(&sps, pic.slices.len())?;
                    if bytes > MAX_RECONSTRUCTION_BYTES.saturating_sub(work) {
                        return Err(unsupported("packet reconstruction work budget exceeded"));
                    }
                    work += bytes;
                    if self.slots.contains_key(&pic.slot) {
                        return Err(invalid("slot reused before it was freed"));
                    }
                    if bytes > MAX_RECONSTRUCTION_BYTES.saturating_sub(self.reconstruction_bytes())
                    {
                        return Err(unsupported("recovery/DPB memory budget exceeded"));
                    }
                    if !pic.missing {
                        let pending_bytes: usize = self
                            .unoutput
                            .iter()
                            .map(|slot| {
                                output_bytes(&self.slots[slot].0).expect("validated geometry")
                            })
                            .sum();
                        if self.frames.len() + self.unoutput.len() >= MAX_OUTPUT_FRAMES
                            || output_bytes(&sps)?
                                > MAX_OUTPUT_BYTES.saturating_sub(self.queued_bytes + pending_bytes)
                        {
                            return Err(unsupported(
                                "complete picture/output credit budget exceeded",
                            ));
                        }
                    }
                    let decoded = Arc::new(decode_one(&self.slots, &sps, &pps, &pic)?);
                    if !pic.missing {
                        self.unoutput.insert(pic.slot);
                    }
                    if self.slots.insert(pic.slot, (sps, decoded)).is_some() {
                        return Err(invalid("slot reused before it was freed"));
                    }
                }
                Event::Output { slot, pts } => {
                    // The picture stays in the DPB: with output reordering
                    // it can be output while it is still a reference for
                    // later pictures, so only Free releases it.
                    let (sps, decoded) = self
                        .slots
                        .get(&slot)
                        .ok_or_else(|| invalid("output of an unknown slot"))?;
                    let bytes = output_bytes(sps)?;
                    if self.frames.len() >= MAX_OUTPUT_FRAMES
                        || bytes > MAX_OUTPUT_BYTES.saturating_sub(self.queued_bytes)
                    {
                        return Err(unsupported("decoded output queue budget exceeded"));
                    }
                    self.frames
                        .push_back(QueuedFrame::Ready(crop(decoded, sps, pts)));
                    self.unoutput.remove(&slot);
                    self.queued_bytes += bytes;
                }
                Event::Free { slot } => {
                    self.slots.remove(&slot);
                    self.unoutput.remove(&slot);
                }
            }
        }
        Ok(())
    }
}

impl VideoDecoder for Decoder {
    fn send(&mut self, pkt: &rpv_core::Packet) -> Result<()> {
        self.checkpoint = self.pending_complete();
        let mut events = match self.parser.push(pkt) {
            Ok(events) => events,
            Err(error) => {
                self.preserve_checkpoint();
                self.reset_references(false);
                return Err(error);
            }
        };
        if self.recovering {
            let boundary = events.iter().position(|e| {
                matches!(e, Event::Decode(p) if p.slices.iter().any(|s| s.idr)
                    || p.recovery.is_some() && p.slices.iter().all(|s| s.kind % 5 == 2))
            });
            if let Some(boundary) = boundary {
                let mut index = 0;
                events.retain(|event| {
                    let keep = index >= boundary || matches!(event, Event::Params(_));
                    index += 1;
                    keep
                });
            } else if self.parser.pending_random_access() {
                self.parser.recover_after_error(true);
                events.retain(|event| matches!(event, Event::Params(_)));
            } else {
                self.reset_references(false);
                return Ok(());
            }
            self.recovering = false;
        }
        let result = self.handle(events);
        if result.is_err() {
            self.preserve_checkpoint();
        } else {
            self.checkpoint.clear();
        }
        result
    }

    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        Ok(self.frames.pop_front().map(|frame| {
            self.queued_bytes -= frame.bytes();
            frame.materialize()
        }))
    }

    fn flush(&mut self) {
        self.parser.reset();
        self.slots.clear();
        self.frames.clear();
        self.checkpoint.clear();
        self.unoutput.clear();
        self.queued_bytes = 0;
        self.recovering = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpv_h264::syntax::Slice;

    pub(crate) fn test_sps() -> Sps {
        Sps {
            profile: 66,
            constraints: 0,
            level: 10,
            id: 0,
            chroma: 1,
            separate_plane: false,
            depth_luma: 8,
            depth_chroma: 8,
            qp_bypass: false,
            scaling_present: false,
            scaling: flat_scaling(),
            log2_frame_num: 4,
            poc_type: 2,
            log2_poc: 4,
            delta_always_zero: false,
            offset_non_ref: 0,
            offset_top_bottom: 0,
            offsets: Vec::new(),
            max_refs: 1,
            gaps_allowed: false,
            width_mbs: 2,
            height_map_units: 2,
            frame_only: true,
            mbaff: false,
            direct_8x8: true,
            crop: [0; 4],
            width: 32,
            height: 32,
            vui: None,
        }
    }

    fn flat_scaling() -> rpv_h264::ash::vk::native::StdVideoH264ScalingLists {
        rpv_h264::ash::vk::native::StdVideoH264ScalingLists {
            scaling_list_present_mask: 0,
            use_default_scaling_matrix_mask: 0,
            ScalingList4x4: [[16; 16]; 6],
            ScalingList8x8: [[16; 64]; 6],
        }
    }

    pub(crate) fn test_pps() -> Pps {
        Pps {
            id: 0,
            sps_id: 0,
            entropy: false,
            bottom_poc: false,
            groups: 1,
            map_type: 0,
            change_rate: 1,
            group_data: Vec::new(),
            default_refs: [1; 2],
            weighted: false,
            weighted_bipred: 0,
            init_qp: 0,
            init_qs: 0,
            chroma_qp: 0,
            second_chroma_qp: 0,
            deblock: false,
            constrained_intra: false,
            redundant: false,
            transform8: false,
            scaling_present: false,
            scaling: flat_scaling(),
        }
    }

    pub(crate) fn test_picture() -> ParserPicture {
        let slices = vec![Slice {
            first_mb: 0,
            kind: 2,
            pps_id: 0,
            frame_num: 0,
            field: false,
            bottom: false,
            idr: true,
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
        }];
        let header = rpv_h264::picture_header(&slices[0], 0, 0, [0, 0]);
        ParserPicture {
            hdr: Default::default(),
            header,
            slices,
            bitstream: Vec::new(),
            offsets: Vec::new(),
            slot: 0,
            references: Vec::new(),
            pts: 0,
            missing: false,
            recovery: None,
        }
    }

    fn test_info() -> rpv_core::StreamInfo {
        rpv_core::StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Video,
            codec: rpv_core::Codec::H264,
            time_base: rpv_core::Rational { num: 1, den: 24 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: Vec::new(),
            width: 32,
            height: 32,
            sample_rate: 0,
            channels: 0,
        }
    }

    #[test]
    fn output_queue_byte_limit_precedes_frame_allocation() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let mut sps = test_sps();
        sps.width_mbs = 120;
        sps.height_map_units = 68;
        sps.width = 1920;
        sps.height = 1080;
        sps.crop[3] = 4;
        sps.depth_luma = 10;
        sps.depth_chroma = 10;
        let mut pic = test_picture();
        pic.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(sps),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(pic),
        ])
        .unwrap();
        let bytes = 1920 * 1080 * 3;
        let capacity = MAX_OUTPUT_BYTES / bytes;
        for pts in 0..capacity {
            dec.handle(vec![Event::Output {
                slot: 0,
                pts: pts as i64,
            }])
            .unwrap();
        }
        assert!(matches!(
            dec.handle(vec![Event::Output { slot: 0, pts: 100 }]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(dec.frames.len(), capacity);
        assert_eq!(dec.queued_bytes, capacity * bytes);
        dec.receive().unwrap();
        assert_eq!(dec.queued_bytes, (capacity - 1) * bytes);
        dec.flush();
        assert_eq!(dec.queued_bytes, 0);
    }

    #[test]
    fn failed_batch_rolls_back_new_outputs_and_resets_reference_state() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let mut complete = test_picture();
        complete.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(test_sps()),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(complete.clone()),
            Event::Output { slot: 0, pts: 0 },
        ])
        .unwrap();
        let prior_id = dec.frames[0].identity();
        let prior_bytes = dec.queued_bytes;
        complete.slot = 1;
        let mut broken = test_picture();
        broken.slot = 2;
        assert!(matches!(
            dec.handle(vec![
                Event::Decode(complete),
                Event::Output { slot: 1, pts: 1 },
                Event::Decode(broken)
            ]),
            Err(Error::Invalid(_))
        ));
        assert_eq!(dec.frames.len(), 1);
        assert_eq!(dec.frames[0].identity(), prior_id);
        assert_eq!(dec.queued_bytes, prior_bytes);
        assert!(dec.slots.is_empty());
    }

    #[test]
    fn obsolete_gap_pictures_do_not_trigger_pixel_reconstruction() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let mut events = vec![Event::Params(Params {
            sps: Arc::new(test_sps()),
            pps: Arc::new(test_pps()),
        })];
        let mut missing = test_picture();
        missing.missing = true;
        for _ in 0..1000 {
            events.push(Event::Decode(missing.clone()));
            events.push(Event::Free { slot: 0 });
        }
        events.push(Event::Decode(missing));
        dec.handle(events).unwrap();
        assert_eq!(dec.decoded_attempts, 1);
        assert_eq!(dec.slots.len(), 1);
    }

    #[test]
    fn hdr_and_vui_snapshots_survive_reorder_and_flush() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let nals =
            rpv_core::bits::nal_units(include_bytes!("../tests/data/hi10-cabac-4x4.h264"), 0)
                .unwrap();
        let nal = nals.iter().find(|n| n[0] & 31 == 7).unwrap();
        let mut sps = rpv_h264::syntax::parse_sps(nal).unwrap();
        let vui = sps.vui.as_mut().unwrap();
        vui.colour_description = true;
        vui.video_signal = true;
        vui.chroma_loc = Some([2, 2]);
        vui.color = ColorInfo {
            matrix: 9,
            primaries: 9,
            transfer: 16,
            full_range: true,
        };
        let mut a = test_picture();
        a.missing = true;
        assert!(a.hdr.sei(&[144, 4, 3, 232, 0, 200, 128]));
        let mut b = a.clone();
        b.slot = 1;
        assert!(b.hdr.sei(&[144, 4, 7, 208, 0, 200, 128]));
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(sps),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(a),
            Event::Decode(b),
            Event::Output { slot: 1, pts: 2 },
            Event::Output { slot: 0, pts: 1 },
        ])
        .unwrap();
        for expected in [2000, 1000] {
            let frame = dec.receive().unwrap().unwrap();
            let metadata = frame.metadata().decoded;
            assert_eq!(metadata.light.unwrap().value.max_cll, Some(expected));
            assert!(
                metadata.presence.matrix
                    && metadata.presence.range
                    && metadata.presence.chroma_location
            );
            assert_eq!(metadata.color.value.matrix, 9);
        }
        dec.flush();
        let mut blank = test_picture();
        blank.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(test_sps()),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(blank),
            Event::Output { slot: 0, pts: 0 },
        ])
        .unwrap();
        let blank = dec.receive().unwrap().unwrap().metadata().decoded;
        assert!(blank.light.is_none());
        assert!(!blank.presence.matrix && !blank.presence.range && !blank.presence.chroma_location);
    }

    #[test]
    fn unsafe_geometries_and_unimplemented_depths_are_refused_before_allocation() {
        let (sps, pps, pic) = (test_sps(), test_pps(), test_picture());
        let mut huge = sps.clone();
        huge.width_mbs = 1024;
        huge.height_map_units = 1024;
        assert!(matches!(
            check_scope(&huge, &pps, &pic),
            Err(Error::Unsupported(_))
        ));
        let mut nine = sps.clone();
        nine.depth_luma = 9;
        nine.depth_chroma = 9;
        assert!(matches!(
            check_scope(&nine, &pps, &pic),
            Err(Error::Unsupported(_))
        ));
        let mut bypass = sps;
        bypass.qp_bypass = true;
        assert!(matches!(
            check_scope(&bypass, &pps, &pic),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn output_queue_is_bounded_and_flush_restores_capacity() {
        let mut dec = Decoder::new(&test_info()).unwrap();
        let sps = test_sps();
        let mut pic = test_picture();
        pic.missing = true;
        let pixels = decode_one(&HashMap::new(), &sps, &test_pps(), &pic).unwrap();
        dec.slots.insert(0, (Arc::new(sps), Arc::new(pixels)));
        for pts in 0..64 {
            dec.handle(vec![Event::Output { slot: 0, pts }]).unwrap();
        }
        assert!(matches!(
            dec.handle(vec![Event::Output { slot: 0, pts: 64 }]),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(dec.frames.len(), 64);
        dec.receive().unwrap().unwrap();
        let mut restored = test_picture();
        restored.missing = true;
        dec.handle(vec![
            Event::Params(Params {
                sps: Arc::new(test_sps()),
                pps: Arc::new(test_pps()),
            }),
            Event::Decode(restored),
            Event::Output { slot: 0, pts: 65 },
        ])
        .unwrap();
        dec.flush();
        assert!(dec.frames.is_empty());
        assert!(dec.slots.is_empty());
    }

    #[test]
    fn incompatible_reference_sps_is_refused_before_motion_compensation() {
        let old = test_sps();
        let mut missing = test_picture();
        missing.missing = true;
        let decoded = decode_one(&HashMap::new(), &old, &test_pps(), &missing).unwrap();
        let mut slots = HashMap::new();
        slots.insert(0, (Arc::new(old.clone()), Arc::new(decoded)));
        let mut current = old;
        current.width_mbs *= 2;
        current.width *= 2;
        let mut pic = test_picture();
        use rpv_h264::ash::vk::native as stdv;
        pic.references.push((
            0,
            stdv::StdVideoDecodeH264ReferenceInfo {
                flags: stdv::StdVideoDecodeH264ReferenceInfoFlags {
                    _bitfield_align_1: [],
                    _bitfield_1: stdv::__BindgenBitfieldUnit::new([0; 1]),
                    __bindgen_padding_0: [0; 3],
                },
                FrameNum: 0,
                reserved: 0,
                PicOrderCnt: [0, 0],
            },
        ));
        assert!(matches!(
            decode_one(&slots, &current, &test_pps(), &pic),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn out_of_scope_streams_are_refused_before_decoding() {
        let (sps, pps, pic) = (test_sps(), test_pps(), test_picture());
        assert!(check_scope(&sps, &pps, &pic).is_ok());
        // CABAC is in scope since this task.
        let mut cabac = pps.clone();
        cabac.entropy = true;
        assert!(check_scope(&sps, &cabac, &pic).is_ok());
        // High 10 (10 bit, 4:2:0) is in scope since this task, with the
        // 8x8 transform and scaling lists.
        let mut sps10 = sps.clone();
        sps10.depth_luma = 10;
        sps10.depth_chroma = 10;
        let mut pps8 = pps.clone();
        pps8.transform8 = true;
        assert!(check_scope(&sps10, &pps8, &pic).is_ok());
        // Chroma depth must match the luma depth.
        let mut mixed = sps10.clone();
        mixed.depth_chroma = 8;
        assert!(check_scope(&mixed, &pps, &pic).is_err());
        // Bit depths above 10 stay out: the output pixel formats for
        // 12 and 14 bit are not wired yet.
        let mut sps12 = sps.clone();
        sps12.depth_luma = 12;
        sps12.depth_chroma = 12;
        assert!(check_scope(&sps12, &pps, &pic).is_err());
        // Field pictures are out of scope.
        let mut field = sps.clone();
        field.frame_only = false;
        assert!(check_scope(&field, &pps, &pic).is_err());
        // 4:2:2 shares the 8/10-bit reconstruction paths.
        let mut c422 = sps.clone();
        c422.chroma = 2;
        assert!(check_scope(&c422, &pps, &pic).is_ok());
        c422.depth_luma = 10;
        c422.depth_chroma = 10;
        assert!(check_scope(&c422, &pps, &pic).is_ok());
        c422.separate_plane = true;
        assert!(check_scope(&c422, &pps, &pic).is_err());
        c422.separate_plane = false;
        // 4:4:4 codes Cb/Cr like luma; separate colour planes and
        // monochrome stay out of scope.
        c422.chroma = 3;
        assert!(check_scope(&c422, &pps, &pic).is_ok());
        c422.separate_plane = true;
        assert!(check_scope(&c422, &pps, &pic).is_err());
        c422.separate_plane = false;
        c422.chroma = 0;
        assert!(check_scope(&c422, &pps, &pic).is_err());
        // P and B slices are in scope since this task.
        let mut inter = pic.clone();
        inter.slices[0].kind = 0;
        assert!(check_scope(&sps, &pps, &inter).is_ok());
        inter.slices[0].kind = 1;
        assert!(check_scope(&sps, &pps, &inter).is_ok());
        // SP and SI slices are out of scope: switching between streams is
        // not trivial to support and stays a future task.
        inter.slices[0].kind = 3;
        assert!(check_scope(&sps, &pps, &inter).is_err());
    }

    #[test]
    fn crop422_uses_single_line_vertical_units_in_both_depths() {
        for depth in [8, 10] {
            let mut s = test_sps();
            s.chroma = 2;
            s.depth_luma = depth;
            s.depth_chroma = depth;
            s.crop = [1, 1, 1, 1];
            s.width = 28;
            s.height = 30;
            let base = if depth == 10 { 512 } else { 0 };
            let luma: Vec<u16> = (0..1024)
                .map(|i| (base + i % 32 + i / 32 * 5) as u16)
                .collect();
            let chroma: Vec<u16> = (0..512)
                .map(|i| (base + i % 16 + i / 16 * 3) as u16)
                .collect();
            let decoded = Decoded {
                metadata: metadata_of(&s, Default::default()),
                stride: 32,
                chroma_stride: 16,
                luma: luma.clone(),
                cb: chroma.clone(),
                cr: chroma.clone(),
                motion: Vec::new(),
                mb_slice: Vec::new(),
                lists: Vec::new(),
            };
            let frame = crop(&decoded, &s, 0);
            let bytes = if depth == 8 { 1 } else { 2 };
            assert_eq!((frame.width, frame.height), (28, 30));
            for plane in 0..3 {
                let width = if plane == 0 { 28 } else { 14 };
                let (source, stride, x0) = if plane == 0 {
                    (&luma, 32, 2)
                } else {
                    (&chroma, 16, 1)
                };
                assert_eq!(frame.planes[plane].data.len(), width * 30 * bytes);
                for y in 0..30 {
                    for x in 0..width {
                        let at = (y * width + x) * bytes;
                        let data = &frame.planes[plane].data;
                        let actual = if bytes == 1 {
                            u16::from(data[at])
                        } else {
                            u16::from_le_bytes([data[at], data[at + 1]])
                        };
                        assert_eq!(
                            actual,
                            source[(y + 1) * stride + x + x0],
                            "depth {depth} plane {plane} ({x},{y})"
                        );
                    }
                }
            }
        }
    }

    /// `crop` must offset the output region by the frame cropping offsets:
    /// task 411 found CVFC1_Sony_C (crop on every side) decoded with the
    /// region taken from the coded top-left corner instead.
    #[test]
    fn crop_offsets_the_region_on_every_side() {
        let sps0 = test_sps();
        let mut s = sps0.clone();
        s.crop = [1, 1, 1, 1];
        // Coded 32x32 with a crop of 2 luma samples on every side: the
        // output is the 28x28 region starting at (2, 2).
        s.width = 28;
        s.height = 28;
        let stride = 32usize;
        let luma: Vec<u16> = (0..32u32 * 32)
            .map(|i| (i % 32 + i / 32 * 7) as u16)
            .collect();
        let chroma: Vec<u16> = (0..16u32 * 16)
            .map(|i| (i % 16 + i / 16 * 5) as u16)
            .collect();
        let decoded = Decoded {
            metadata: metadata_of(&s, Default::default()),
            stride,
            chroma_stride: 16,
            luma: luma.clone(),
            cb: chroma.clone(),
            cr: chroma.clone(),
            motion: Vec::new(),
            mb_slice: Vec::new(),
            lists: Vec::new(),
        };
        let frame = crop(&decoded, &s, 0);
        assert_eq!((frame.width, frame.height), (28, 28));
        for y in 0..28usize {
            for x in 0..28usize {
                let at = (y + 2) * stride + x + 2;
                assert_eq!(
                    u16::from(frame.planes[0].data[y * 28 + x]),
                    luma[at],
                    "luma ({x},{y})"
                );
            }
        }
        for plane in 1..3 {
            for y in 0..14usize {
                for x in 0..14usize {
                    let at = (y + 1) * 16 + x + 1;
                    assert_eq!(
                        u16::from(frame.planes[plane].data[y * 14 + x]),
                        chroma[at],
                        "chroma {plane} ({x},{y})"
                    );
                }
            }
        }
    }

    #[test]
    fn missing_pictures_fill_gray() {
        let (sps, pps) = (test_sps(), test_pps());
        let mut pic = test_picture();
        pic.missing = true;
        let decoded = decode_one(&HashMap::new(), &sps, &pps, &pic).unwrap();
        assert_eq!(decoded.luma.len(), 32 * 32);
        assert!(decoded.luma.iter().all(|&v| v == 128));
        assert!(decoded.cb.iter().all(|&v| v == 128));
        assert!(decoded.cr.iter().all(|&v| v == 128));
    }
}
