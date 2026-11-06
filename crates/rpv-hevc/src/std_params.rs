//! Native parameter pointers exist only during the callback, borrowing owned data.
use crate::{Params, metadata::Hrd};
use ash::vk::native as n;
fn native_hrd(h: &Hrd) -> n::StdVideoH265HrdParameters {
    let mut raw = h.data.native();
    if !h.nal.is_empty() {
        raw.pSubLayerHrdParametersNal = h.nal.as_ptr();
    }
    if !h.vcl.is_empty() {
        raw.pSubLayerHrdParametersVcl = h.vcl.as_ptr();
    }
    raw
}
impl Params {
    pub fn with_std<T>(
        &self,
        f: impl FnOnce(
            &n::StdVideoH265VideoParameterSet,
            &n::StdVideoH265SequenceParameterSet,
            &n::StdVideoH265PictureParameterSet,
        ) -> T,
    ) -> T {
        let a = &self.vps;
        let b = &self.sps;
        let c = &self.pps;
        let hrd_vps = a.hrd.first().map(native_hrd);
        let hrd_sps = b.vui.as_ref().and_then(|v| v.hrd.as_ref()).map(native_hrd);
        let vui = b.vui.as_ref().map(|v| {
            let mut raw = v.data.native();
            raw.pHrdParameters = hrd_sps.as_ref().map_or(std::ptr::null(), |v| v);
            raw
        });
        let mut vps = a.data.native();
        vps.pProfileTierLevel = &a.profile;
        vps.pDecPicBufMgr = &a.dpb;
        vps.pHrdParameters = hrd_vps.as_ref().map_or(std::ptr::null(), |v| v);
        let short: Vec<_> = b.rps.iter().map(|r| r.native).collect();
        let mut sps = b.data.native();
        sps.pProfileTierLevel = &b.profile;
        sps.pDecPicBufMgr = &b.dpb;
        if b.data.flags.scaling_list_enabled_flag() != 0 {
            sps.pScalingLists = &b.scaling;
        }
        if !short.is_empty() {
            sps.pShortTermRefPicSet = short.as_ptr();
        }
        if b.data.flags.long_term_ref_pics_present_flag() != 0 {
            sps.pLongTermRefPicsSps = &b.long_term;
        }
        sps.pSequenceParameterSetVui = vui.as_ref().map_or(std::ptr::null(), |v| v);
        if b.data
            .flags
            .sps_palette_predictor_initializers_present_flag()
            != 0
        {
            sps.pPredictorPaletteEntries = &b.palette;
        }
        let mut pps = c.data.native();
        pps.sps_video_parameter_set_id = b.vps_id;
        pps.pScalingLists = c.scaling.as_ref().map_or(std::ptr::null(), |v| v);
        if c.data
            .flags
            .pps_palette_predictor_initializers_present_flag()
            != 0
        {
            pps.pPredictorPaletteEntries = &c.palette;
        }
        f(&vps, &sps, &pps)
    }
}
