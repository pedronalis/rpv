//! Read-only Windows display HDR capability query via `dxgi.dll` (`IDXGIOutput6::GetDesc1`).
//!
//! Pure conversion helpers compile and are unit-tested on all platforms; the COM vtable calls
//! compile only on Windows with zero external crates.

use crate::hdr_output::{OutputDescription, OutputKey};

/// `DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709` (standard SDR sRGB output).
pub const DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709: u32 = 0;
/// `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020` (HDR10 PQ full-range output).
pub const DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020: u32 = 12;
/// `DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020` (HDR10 PQ limited-range output).
pub const DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020: u32 = 14;

/// Win32 `RECT` embedded in `DXGI_OUTPUT_DESC1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WinRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Exact ABI layout of Windows SDK `DXGI_OUTPUT_DESC1` (`dxgi1_6.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DxgiOutputDesc1 {
    pub device_name: [u16; 32],
    pub desktop_coordinates: WinRect,
    pub attached_to_desktop: i32,
    pub rotation: u32,
    pub monitor: isize,
    pub bits_per_color: u32,
    pub color_space: u32,
    pub red_primary: [f32; 2],
    pub green_primary: [f32; 2],
    pub blue_primary: [f32; 2],
    pub white_point: [f32; 2],
    pub min_luminance: f32,
    pub max_luminance: f32,
    pub max_full_frame_luminance: f32,
}

impl Default for DxgiOutputDesc1 {
    fn default() -> Self {
        Self {
            device_name: [0; 32],
            desktop_coordinates: WinRect::default(),
            attached_to_desktop: 0,
            rotation: 0,
            monitor: 0,
            bits_per_color: 0,
            color_space: 0,
            red_primary: [0.0; 2],
            green_primary: [0.0; 2],
            blue_primary: [0.0; 2],
            white_point: [0.0; 2],
            min_luminance: 0.0,
            max_luminance: 0.0,
            max_full_frame_luminance: 0.0,
        }
    }
}

/// Stable 32-bit output identifier derived from a Windows `HMONITOR`.
pub fn monitor_output_id(hmonitor: isize) -> u32 {
    let raw = hmonitor as u64;
    let folded = (raw as u32) ^ ((raw >> 32) as u32);
    if folded == 0 && raw != 0 { 1 } else { folded }
}

/// Whether Windows should wait for VRR settling before starting playback.
/// `DXGI_FEATURE_PRESENT_ALLOW_TEARING` reflects OS/adapter capability, not whether a specific
/// fixed-rate panel has VRR enabled, so active VRR still comes from `VK_EXT_present_timing`.
pub fn windows_vrr_expects(allow_tearing: bool, safe_mode: u8, fullscreen: bool) -> bool {
    allow_tearing && safe_mode == 0 && fullscreen
}

fn valid_hdr_peak(nits: f32) -> Option<f64> {
    let v = f64::from(nits);
    (v.is_finite() && v > 203.0 && v <= 10_000.0).then_some(v)
}

/// Exact ABI layout of Windows SDK `DXGI_FRAME_STATISTICS` (`dxgi.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DxgiFrameStatistics {
    pub present_count: u32,
    pub present_refresh_count: u32,
    pub sync_refresh_count: u32,
    pub sync_qpc_time: i64,
    pub sync_gpu_time: i64,
}

/// Converts per-output `DXGI_FRAME_STATISTICS` into monotonic nanoseconds matching `rpv_core::clock`.
/// Returns `None` when the output has no valid sync timestamp yet or `qpc_freq` is invalid.
pub fn dxgi_frame_stats_to_monotonic_ns(
    stats: &DxgiFrameStatistics,
    qpc_freq: i64,
) -> Option<(u32, u64)> {
    if stats.sync_refresh_count == 0 || stats.sync_qpc_time <= 0 || qpc_freq <= 0 {
        return None;
    }
    let ns = rpv_core::clock::qpc_to_ns(stats.sync_qpc_time, qpc_freq);
    (ns > 0).then_some((stats.sync_refresh_count, ns))
}

/// Converts a DXGI 1.6 `DXGI_OUTPUT_DESC1` into the renderer's `hdr_output::OutputDescription`.
///
/// Returns `None` when the output is detached or lacks valid peak luminance while reporting HDR10.
pub fn desc1_to_output(desc: &DxgiOutputDesc1, revision: u64) -> Option<OutputDescription> {
    if desc.attached_to_desktop == 0 || desc.monitor == 0 {
        return None;
    }
    let key = OutputKey {
        id: monitor_output_id(desc.monitor),
        revision,
    };
    let is_hdr10 = matches!(
        desc.color_space,
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 | DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
    );
    if is_hdr10 && desc.bits_per_color >= 10 {
        let peak_nits = valid_hdr_peak(desc.max_luminance)
            .or_else(|| valid_hdr_peak(desc.max_full_frame_luminance))?;
        return Some(OutputDescription {
            key,
            ready: true,
            primaries: 9,
            transfer: 16,
            peak_nits,
        });
    }
    // Attached SDR display: report BT.709 / sRGB so `hdr_output` stays or restores cleanly in SDR.
    Some(OutputDescription {
        key,
        ready: true,
        primaries: 1,
        transfer: 13,
        peak_nits: 203.0,
    })
}

#[cfg(windows)]
mod win_dxgi {
    use super::{DxgiOutputDesc1, desc1_to_output};
    use crate::hdr_output::OutputDescription;
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::time::{Duration, Instant};

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    static IID_IDXGIFACTORY1: Guid = Guid {
        data1: 0x770a_ae78,
        data2: 0xf26f,
        data3: 0x4dba,
        data4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    };

    static IID_IDXGIFACTORY5: Guid = Guid {
        data1: 0x7632_e1f5,
        data2: 0xee65,
        data3: 0x4dca,
        data4: [0x87, 0xfd, 0x84, 0xcd, 0x75, 0xf8, 0x83, 0x8d],
    };

    static IID_IDXGIOUTPUT6: Guid = Guid {
        data1: 0x0683_46e8,
        data2: 0xaaec,
        data3: 0x4b84,
        data4: [0xad, 0xd7, 0x13, 0x7f, 0x51, 0x3f, 0x77, 0xa1],
    };

    const DXGI_FEATURE_PRESENT_ALLOW_TEARING: u32 = 0;

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExA(
            name: *const std::ffi::c_char,
            file: *mut c_void,
            flags: u32,
        ) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const std::ffi::c_char)
        -> *const c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }

    type CreateDxgiFactory1Fn =
        unsafe extern "system" fn(riid: *const Guid, pp_factory: *mut *mut c_void) -> i32;
    type QueryInterfaceFn = unsafe extern "system" fn(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
    type ReleaseFn = unsafe extern "system" fn(this: *mut c_void) -> u32;
    type EnumAdapters1Fn = unsafe extern "system" fn(
        this: *mut c_void,
        adapter: u32,
        pp_adapter: *mut *mut c_void,
    ) -> i32;
    type EnumOutputsFn = unsafe extern "system" fn(
        this: *mut c_void,
        output: u32,
        pp_output: *mut *mut c_void,
    ) -> i32;
    type GetDesc1Fn =
        unsafe extern "system" fn(this: *mut c_void, p_desc: *mut DxgiOutputDesc1) -> i32;
    type GetFrameStatisticsFn = unsafe extern "system" fn(
        this: *mut c_void,
        p_stats: *mut super::DxgiFrameStatistics,
    ) -> i32;
    type CheckFeatureSupportFn = unsafe extern "system" fn(
        this: *mut c_void,
        feature: u32,
        p_data: *mut c_void,
        data_size: u32,
    ) -> i32;

    struct ComPtr(*mut c_void);

    impl ComPtr {
        unsafe fn vtable_entry(&self, index: usize) -> *const c_void {
            let vtable = unsafe { *(self.0 as *const *const *const c_void) };
            unsafe { *vtable.add(index) }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let release: ReleaseFn = std::mem::transmute(self.vtable_entry(2));
                    let _ = release(self.0);
                }
            }
        }
    }

    struct Lib(*mut c_void);
    impl Drop for Lib {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
            }
        }
    }

    /// Queries DXGI 1.6 for the `DXGI_OUTPUT_DESC1` matching `hmonitor`.
    pub fn query_desc1(hmonitor: isize) -> Option<DxgiOutputDesc1> {
        if hmonitor == 0 {
            return None;
        }
        let module = unsafe {
            LoadLibraryExA(
                c"dxgi.dll".as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        let _lib = Lib(module);
        let sym = unsafe { GetProcAddress(module, c"CreateDXGIFactory1".as_ptr()) };
        if sym.is_null() {
            return None;
        }
        let create_factory: CreateDxgiFactory1Fn = unsafe { std::mem::transmute(sym) };
        let mut factory_raw: *mut c_void = null_mut();
        if unsafe { create_factory(&raw const IID_IDXGIFACTORY1, &raw mut factory_raw) } < 0
            || factory_raw.is_null()
        {
            return None;
        }
        let factory = ComPtr(factory_raw);
        let enum_adapters1: EnumAdapters1Fn =
            unsafe { std::mem::transmute(factory.vtable_entry(12)) };

        for adapter_idx in 0..16u32 {
            let mut adapter_raw: *mut c_void = null_mut();
            let hr = unsafe { enum_adapters1(factory.0, adapter_idx, &raw mut adapter_raw) };
            if hr < 0 || adapter_raw.is_null() {
                break;
            }
            let adapter = ComPtr(adapter_raw);
            let enum_outputs: EnumOutputsFn =
                unsafe { std::mem::transmute(adapter.vtable_entry(7)) };
            for output_idx in 0..16u32 {
                let mut output_raw: *mut c_void = null_mut();
                let ohr = unsafe { enum_outputs(adapter.0, output_idx, &raw mut output_raw) };
                if ohr < 0 || output_raw.is_null() {
                    break;
                }
                let output = ComPtr(output_raw);
                let qi: QueryInterfaceFn = unsafe { std::mem::transmute(output.vtable_entry(0)) };
                let mut output6_raw: *mut c_void = null_mut();
                if unsafe { qi(output.0, &raw const IID_IDXGIOUTPUT6, &raw mut output6_raw) } < 0
                    || output6_raw.is_null()
                {
                    continue;
                }
                let output6 = ComPtr(output6_raw);
                let get_desc1: GetDesc1Fn =
                    unsafe { std::mem::transmute(output6.vtable_entry(27)) };
                let mut desc = DxgiOutputDesc1::default();
                if unsafe { get_desc1(output6.0, &raw mut desc) } >= 0 && desc.monitor == hmonitor {
                    return Some(desc);
                }
            }
        }
        None
    }

    /// Queries DXGI 1.5 `CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING)`.
    pub fn query_allow_tearing() -> bool {
        let module = unsafe {
            LoadLibraryExA(
                c"dxgi.dll".as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return false;
        }
        let _lib = Lib(module);
        let sym = unsafe { GetProcAddress(module, c"CreateDXGIFactory1".as_ptr()) };
        if sym.is_null() {
            return false;
        }
        let create_factory: CreateDxgiFactory1Fn = unsafe { std::mem::transmute(sym) };
        let mut factory_raw: *mut c_void = null_mut();
        if unsafe { create_factory(&raw const IID_IDXGIFACTORY1, &raw mut factory_raw) } < 0
            || factory_raw.is_null()
        {
            return false;
        }
        let factory = ComPtr(factory_raw);
        let qi: QueryInterfaceFn = unsafe { std::mem::transmute(factory.vtable_entry(0)) };
        let mut factory5_raw: *mut c_void = null_mut();
        if unsafe {
            qi(
                factory.0,
                &raw const IID_IDXGIFACTORY5,
                &raw mut factory5_raw,
            )
        } < 0
            || factory5_raw.is_null()
        {
            return false;
        }
        let factory5 = ComPtr(factory5_raw);
        let check: CheckFeatureSupportFn =
            unsafe { std::mem::transmute(factory5.vtable_entry(28)) };
        let mut allow_tearing: i32 = 0;
        let hr = unsafe {
            check(
                factory5.0,
                DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                (&raw mut allow_tearing).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            )
        };
        hr >= 0 && allow_tearing != 0
    }

    /// Lightweight per-monitor cache so the 165 Hz frame loop polls DXGI at most once per second
    /// unless the window moves to a different monitor.
    #[derive(Default)]
    pub struct Observer {
        last_monitor: isize,
        last_poll: Option<Instant>,
        revision: u64,
        cached: Option<OutputDescription>,
        allow_tearing: Option<bool>,
    }

    impl Observer {
        pub fn allow_tearing(&mut self) -> bool {
            *self.allow_tearing.get_or_insert_with(query_allow_tearing)
        }

        pub fn output(&mut self, hmonitor: isize) -> Option<OutputDescription> {
            let now = Instant::now();
            let stale = self.last_monitor != hmonitor
                || self
                    .last_poll
                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1));
            if stale {
                self.last_monitor = hmonitor;
                self.last_poll = Some(now);
                let next_rev = self.revision.wrapping_add(1);
                let fresh = query_desc1(hmonitor).and_then(|d| desc1_to_output(&d, next_rev));
                let changed = match (self.cached, fresh) {
                    (Some(a), Some(b)) => {
                        a.key.id != b.key.id
                            || a.primaries != b.primaries
                            || a.transfer != b.transfer
                            || (a.peak_nits - b.peak_nits).abs() > 1.0
                    }
                    (None, None) => false,
                    _ => true,
                };
                if changed {
                    self.revision = next_rev;
                    self.cached = fresh;
                }
            }
            self.cached
        }
    }

    /// Cached per-output `IDXGIOutput` handle matched by `HMONITOR` for `GetFrameStatistics`.
    /// Never calls `DwmGetCompositionTimingInfo` (which only reports the primary monitor).
    /// `_dxgi_lib` keeps `dxgi.dll` loaded for the lifetime of `output`.
    pub struct OutputTiming {
        hmonitor: isize,
        output: Option<ComPtr>,
        _dxgi_lib: Option<Lib>,
        last_refresh_count: u32,
        last_ns: u64,
        seen_valid: bool,
    }

    impl Default for OutputTiming {
        fn default() -> Self {
            Self {
                hmonitor: 0,
                output: None,
                _dxgi_lib: None,
                last_refresh_count: 0,
                last_ns: 0,
                seen_valid: false,
            }
        }
    }

    fn find_output_by_hmonitor(hmonitor: isize) -> Option<(Lib, ComPtr)> {
        if hmonitor == 0 {
            return None;
        }
        let module = unsafe {
            LoadLibraryExA(
                c"dxgi.dll".as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        let lib = Lib(module);
        let sym = unsafe { GetProcAddress(module, c"CreateDXGIFactory1".as_ptr()) };
        if sym.is_null() {
            return None;
        }
        let create_factory: CreateDxgiFactory1Fn = unsafe { std::mem::transmute(sym) };
        let mut factory_raw: *mut c_void = null_mut();
        if unsafe { create_factory(&raw const IID_IDXGIFACTORY1, &raw mut factory_raw) } < 0
            || factory_raw.is_null()
        {
            return None;
        }
        let factory = ComPtr(factory_raw);
        let enum_adapters1: EnumAdapters1Fn =
            unsafe { std::mem::transmute(factory.vtable_entry(12)) };
        for adapter_idx in 0..16u32 {
            let mut adapter_raw: *mut c_void = null_mut();
            if unsafe { enum_adapters1(factory.0, adapter_idx, &raw mut adapter_raw) } < 0
                || adapter_raw.is_null()
            {
                break;
            }
            let adapter = ComPtr(adapter_raw);
            let enum_outputs: EnumOutputsFn =
                unsafe { std::mem::transmute(adapter.vtable_entry(7)) };
            for output_idx in 0..16u32 {
                let mut output_raw: *mut c_void = null_mut();
                if unsafe { enum_outputs(adapter.0, output_idx, &raw mut output_raw) } < 0
                    || output_raw.is_null()
                {
                    break;
                }
                let output = ComPtr(output_raw);
                let qi: QueryInterfaceFn = unsafe { std::mem::transmute(output.vtable_entry(0)) };
                let mut output6_raw: *mut c_void = null_mut();
                if unsafe { qi(output.0, &raw const IID_IDXGIOUTPUT6, &raw mut output6_raw) } < 0
                    || output6_raw.is_null()
                {
                    continue;
                }
                let output6 = ComPtr(output6_raw);
                let get_desc1: GetDesc1Fn =
                    unsafe { std::mem::transmute(output6.vtable_entry(27)) };
                let mut desc = DxgiOutputDesc1::default();
                if unsafe { get_desc1(output6.0, &raw mut desc) } >= 0 && desc.monitor == hmonitor {
                    return Some((lib, output));
                }
            }
        }
        None
    }

    impl OutputTiming {
        pub fn set_hmonitor(&mut self, hmonitor: isize) {
            if self.hmonitor != hmonitor {
                self.hmonitor = hmonitor;
                // Drop `output` before unloading any previous `dxgi.dll` handle.
                self.output = None;
                self._dxgi_lib = None;
                if let Some((lib, output)) = find_output_by_hmonitor(hmonitor) {
                    self._dxgi_lib = Some(lib);
                    self.output = Some(output);
                }
                self.last_refresh_count = 0;
                self.last_ns = 0;
                self.seen_valid = false;
            }
        }

        pub fn trusted(&self) -> bool {
            self.output.is_some() && self.seen_valid
        }

        /// Returns a newly observed `(sync_refresh_count, monotonic_ns)` from `GetFrameStatistics`.
        pub fn poll(&mut self) -> Option<(u32, u64)> {
            let output = self.output.as_ref()?;
            let get_stats: GetFrameStatisticsFn =
                unsafe { std::mem::transmute(output.vtable_entry(18)) };
            let mut stats = super::DxgiFrameStatistics::default();
            if unsafe { get_stats(output.0, &raw mut stats) } < 0 {
                return None;
            }
            let freq = rpv_core::clock::qpc_frequency()?;
            let (refresh_count, ns) = super::dxgi_frame_stats_to_monotonic_ns(&stats, freq)?;
            self.seen_valid = true;
            if refresh_count != self.last_refresh_count && ns > self.last_ns {
                self.last_refresh_count = refresh_count;
                self.last_ns = ns;
                Some((refresh_count, ns))
            } else {
                None
            }
        }
    }
}

#[cfg(windows)]
pub use win_dxgi::{Observer, OutputTiming};

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr10_desc(monitor: isize, max_nits: f32, bits: u32) -> DxgiOutputDesc1 {
        DxgiOutputDesc1 {
            attached_to_desktop: 1,
            monitor,
            bits_per_color: bits,
            color_space: DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            red_primary: [0.68, 0.32],
            green_primary: [0.265, 0.69],
            blue_primary: [0.15, 0.06],
            white_point: [0.3127, 0.3290],
            min_luminance: 0.005,
            max_luminance: max_nits,
            max_full_frame_luminance: max_nits * 0.6,
            ..Default::default()
        }
    }

    #[test]
    fn desc1_maps_hdr10_monitor_to_bt2020_pq_output() {
        let desc = hdr10_desc(0x1_0001, 1000.0, 10);
        let out = desc1_to_output(&desc, 7).expect("valid HDR10 display");
        assert!(out.ready);
        assert_eq!(out.primaries, 9);
        assert_eq!(out.transfer, 16);
        assert!((out.peak_nits - 1000.0).abs() < 1e-3);
        assert_eq!(out.key.revision, 7);
        assert_ne!(out.key.id, 0);
    }

    #[test]
    fn desc1_falls_back_to_full_frame_luminance_and_rejects_detached_or_invalid_peak() {
        let mut fallback = hdr10_desc(0x2_0001, 0.0, 10);
        fallback.max_full_frame_luminance = 600.0;
        let out = desc1_to_output(&fallback, 1).expect("max_full_frame_luminance fallback");
        assert!((out.peak_nits - 600.0).abs() < 1e-3);

        let mut no_peak = hdr10_desc(0x2_0001, 0.0, 10);
        no_peak.max_full_frame_luminance = 0.0;
        assert!(desc1_to_output(&no_peak, 1).is_none());

        let mut detached = hdr10_desc(0x2_0001, 1000.0, 10);
        detached.attached_to_desktop = 0;
        assert!(desc1_to_output(&detached, 1).is_none());

        // 8-bit display claiming G2084 or standard sRGB display reports SDR.
        let sdr = DxgiOutputDesc1 {
            attached_to_desktop: 1,
            monitor: 0x3_0001,
            bits_per_color: 8,
            color_space: DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            max_luminance: 270.0,
            ..Default::default()
        };
        let out_sdr = desc1_to_output(&sdr, 2).expect("SDR display");
        assert_eq!(out_sdr.primaries, 1);
        assert_eq!(out_sdr.transfer, 13);
    }

    #[test]
    fn hdr10_desc_satisfies_hdr_output_reconcile_gate() {
        use crate::hdr_output::{
            self, Backend, Config, Encoding, HdrOutput, Outcome, Request, Source, SurfaceState,
            SurfaceSupport,
        };

        struct MockBackend(SurfaceState);
        impl Backend for MockBackend {
            type Error = String;
            fn observed(&self) -> SurfaceState {
                self.0
            }
            fn apply(
                &mut self,
                expected: u64,
                config: Config,
            ) -> Result<SurfaceState, hdr_output::ApplyFailure<Self::Error>> {
                assert_eq!(expected, self.0.generation);
                self.0 = SurfaceState {
                    generation: expected + 1,
                    config,
                };
                Ok(self.0)
            }
        }

        let mut ctl = HdrOutput::default();
        let mut backend = MockBackend(SurfaceState {
            generation: 1,
            config: Config::default(),
        });
        let output = desc1_to_output(&hdr10_desc(0x55AA, 800.0, 10), 1);
        let outcome = ctl
            .reconcile(
                Request {
                    enabled: true,
                    quality: true,
                    fullscreen: true,
                    source: Source {
                        transfer: 16,
                        max_cll: Some(1000),
                        max_fall: Some(400),
                    },
                    output,
                    support: SurfaceSupport {
                        hdr10: true,
                        metadata: true,
                        float_pipeline: true,
                    },
                },
                &mut backend,
            )
            .unwrap();
        assert_eq!(outcome, Outcome::Hdr);
        assert_eq!(backend.0.config.encoding, Encoding::Hdr10Pq);
        assert!((backend.0.config.target.peak_nits - 800.0).abs() < 1e-3);
    }

    #[test]
    fn windows_vrr_expects_requires_tearing_normal_mode_and_fullscreen() {
        assert!(windows_vrr_expects(true, 0, true));
        assert!(!windows_vrr_expects(false, 0, true));
        assert!(!windows_vrr_expects(true, 1, true));
        assert!(!windows_vrr_expects(true, 2, true));
        assert!(!windows_vrr_expects(true, 0, false));
    }

    #[test]
    fn dxgi_frame_statistics_converts_qpc_to_monotonic_ns_and_rejects_empty() {
        assert_eq!(std::mem::size_of::<DxgiFrameStatistics>(), 32);
        let empty = DxgiFrameStatistics::default();
        assert_eq!(dxgi_frame_stats_to_monotonic_ns(&empty, 10_000_000), None);
        let stats = DxgiFrameStatistics {
            present_count: 10,
            present_refresh_count: 50,
            sync_refresh_count: 49,
            sync_qpc_time: 12_345_678,
            sync_gpu_time: 0,
        };
        assert_eq!(
            dxgi_frame_stats_to_monotonic_ns(&stats, 10_000_000),
            Some((49, 1_234_567_800))
        );
        assert_eq!(dxgi_frame_stats_to_monotonic_ns(&stats, 0), None);
    }
}
