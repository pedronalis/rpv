//! Debug helper: print SPS/PPS flags for one Annex-B HEVC file.
use rpv_core::{Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_hevc::{Event, Parser};
fn main() {
    let path = std::env::args().nth(1).expect("usage: params FILE");
    let data = std::fs::read(&path).expect("read");
    let info = StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::Hevc,
        time_base: Rational { num: 1, den: 25 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    };
    let mut p = Parser::new(&info).unwrap();
    let ev = p
        .push(&Packet {
            stream: 0,
            pts: Some(0),
            dts: Some(0),
            duration: None,
            keyframe: true,
            data,
        })
        .unwrap();
    for e in ev {
        if let Event::Params(params) = e {
            let s = &params.sps;
            let q = &params.pps;
            println!(
                "SPS depth={} chroma={} separate={} w={} h={} mvres={}",
                s.depth,
                s.chroma,
                s.separate,
                s.width,
                s.height,
                s.data.motion_vector_resolution_control_idc
            );
            println!(
                "flags ext_prec={} cc={} impl_rdpcm={} expl_rdpcm={} persist_rice={} bypass_align={} ts_rot={} ts_ctx={}",
                s.data.flags.extended_precision_processing_flag(),
                q.data.flags.cross_component_prediction_enabled_flag(),
                s.data.flags.implicit_rdpcm_enabled_flag(),
                s.data.flags.explicit_rdpcm_enabled_flag(),
                s.data.flags.persistent_rice_adaptation_enabled_flag(),
                s.data.flags.cabac_bypass_alignment_enabled_flag(),
                s.data.flags.transform_skip_rotation_enabled_flag(),
                s.data.flags.transform_skip_context_enabled_flag()
            );
            println!(
                "PPS ts={} cip={} dqh={} wpred={} wbipred={} highprec={}",
                q.data.flags.transform_skip_enabled_flag(),
                q.data.flags.constrained_intra_pred_flag(),
                q.data.diff_cu_qp_delta_depth,
                q.data.flags.weighted_pred_flag(),
                q.data.flags.weighted_bipred_flag(),
                s.data.flags.high_precision_offsets_enabled_flag()
            );
            println!(
                "PPS tiles={} cols={} rows={} entropy_sync={} uniform={}",
                q.data.flags.tiles_enabled_flag(),
                q.data.num_tile_columns_minus1 + 1,
                q.data.num_tile_rows_minus1 + 1,
                q.data.flags.entropy_coding_sync_enabled_flag(),
                q.data.flags.uniform_spacing_flag()
            );
        }
    }
}
