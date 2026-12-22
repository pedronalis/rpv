//! Proof tool of the `rpv-nn` GPU executor. Run only through the main checkout's screen guard:
//!   phase3-screen-guard.py env nice -n 19 <bin> ops --precision fp32|int8 --vectors <dir> --report <json>
//!   rpv-nn-check model <file.rpvnn> --input <f32> [--expect <f32>] --size <W>x<H> [--precision p] [--dump <f32>]
//!   rpv-nn-check bundle --bundle <dir> --vectors <dir> --report <tsv>: each file of the RIFE bundle on each case's
//!     stored input, int8, against the stored output (mean abs <= 1e-4, max abs <= 1e-2)
//!   rpv-nn-check time <file.rpvnn> --size <W>x<H> --precision fp32|int8 --report <json> [--runs W:R] [--idle]
//!     [--dump <f32>]
//!   rpv-nn-check rife-equal --manifest <json> --vectors <dir> --report <tsv> [--cases a,b] [--cache <case>]
//!   rpv-nn-check rife-pair --manifest <json> --input0 <f32> --input1 <f32> --size WxH [--dump <f32>]
//!     [--report <json>] [--runs W:R]: the RIFE runner on two restored pictures
//!   rpv-nn-check time-sample --fetches <f> --quads <q> [--previous] [--float] --grid WxH --source WxH [--from WxH]
//! `RPV_NN_GENERIC=1` keeps every int8 convolution on the generic loop (the checking path of the variants).
//! `RPV_NN_VALIDATE=1` loads the Vulkan validation layer with synchronization validation; any warning or
//! error it reports makes the run exit non-zero.
use ash::vk::{self, TaggedStructure as _};
use rpv_image_vk::production::DeviceOwner;
use rpv_nn::{
    ChromaLayout, Error, Model, NN_BUDGET, Plan, Precision, Rife, RifeCanvasTarget, RifeFrameIn,
    RifeOptions, RifePanParams, RifeYuvTarget, SampleProbe, Transfer, download, sha256, upload,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

static FINDINGS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn on_message(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _: *mut std::ffi::c_void,
) -> vk::Bool32 {
    if severity.intersects(
        vk::DebugUtilsMessageSeverityFlagsEXT::WARNING
            | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR,
    ) {
        FINDINGS.fetch_add(1, Ordering::Relaxed);
        let text = unsafe { std::ffi::CStr::from_ptr((*data).p_message) };
        eprintln!("validation: {}", text.to_string_lossy());
    }
    vk::FALSE
}

struct Gpu {
    _entry: ash::Entry,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    device: ash::Device,
    pipeline_cache: std::sync::RwLock<vk::PipelineCache>,
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    queue: vk::Queue,
    family: u32,
    name: String,
    int8: bool,
    coop_k_tile: u32,
    coop_subgroup: bool,
    pipeline_creation_cache_control: bool,
    timestamps: bool,
    ms_per_tick: f64,
    tick_mask: u64,
}
unsafe impl DeviceOwner for Gpu {
    fn device(&self) -> &ash::Device {
        &self.device
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical)
        }
    }
    fn format(&self, f: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.instance
                .get_physical_device_format_properties(self.physical, f)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe { self.instance.get_physical_device_properties(self.physical) }.limits
    }
    fn int8_dot_enabled(&self) -> bool {
        self.int8
    }
    fn coop_matrix_int8_16x16x32(&self) -> bool {
        self.coop_k_tile == 32
    }
    fn coop_matrix_k_tile(&self) -> u32 {
        self.coop_k_tile
    }
    fn coop_matrix_needs_subgroup_size_control(&self) -> bool {
        self.coop_subgroup
    }
    fn check(&self) -> rpv_image_vk::Result<()> {
        Ok(())
    }
    fn pipeline_cache(&self) -> Option<&std::sync::RwLock<vk::PipelineCache>> {
        Some(&self.pipeline_cache)
    }
    fn pipeline_creation_cache_control(&self) -> bool {
        self.pipeline_creation_cache_control
    }
    fn transfer_queue(&self) -> Option<(vk::Queue, u32)> {
        Some((self.queue, self.family))
    }
}
impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let cache = *self
                .pipeline_cache
                .get_mut()
                .unwrap_or_else(|e| e.into_inner());
            if cache != vk::PipelineCache::null() {
                self.device.destroy_pipeline_cache(cache, None);
            }
            self.device.destroy_device(None);
            if let Some((utils, messenger)) = &self.debug {
                utils.destroy_debug_utils_messenger(*messenger, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

fn open_gpu() -> Res<Arc<Gpu>> {
    let validate = std::env::var_os("RPV_NN_VALIDATE").is_some_and(|v| v == "1");
    unsafe {
        let entry = ash::Entry::load()?;
        let layers = [c"VK_LAYER_KHRONOS_validation".as_ptr()];
        let extensions = [
            ash::ext::debug_utils::NAME.as_ptr(),
            ash::ext::validation_features::NAME.as_ptr(),
        ];
        let enabled = [vk::ValidationFeatureEnableEXT::SYNCHRONIZATION_VALIDATION];
        let mut features =
            vk::ValidationFeaturesEXT::default().enabled_validation_features(&enabled);
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let mut info = vk::InstanceCreateInfo::default().application_info(&app);
        if validate {
            info = info
                .enabled_layer_names(&layers)
                .enabled_extension_names(&extensions)
                .push(&mut features);
        }
        let instance = entry.create_instance(&info, None)?;
        let physicals = instance.enumerate_physical_devices()?;
        let physical = physicals
            .iter()
            .copied()
            .find(|p| {
                instance.get_physical_device_properties(*p).device_type
                    == vk::PhysicalDeviceType::DISCRETE_GPU
            })
            .or(physicals.first().copied())
            .ok_or("no Vulkan device")?;
        let properties = instance.get_physical_device_properties(physical);
        let families = instance.get_physical_device_queue_family_properties(physical);
        let family = families
            .iter()
            .position(|q| {
                q.queue_flags.contains(vk::QueueFlags::COMPUTE) && q.timestamp_valid_bits > 0
            })
            .or_else(|| {
                families
                    .iter()
                    .position(|q| q.queue_flags.contains(vk::QueueFlags::COMPUTE))
            })
            .ok_or("no compute queue")?;
        let bits = families[family].timestamp_valid_bits;
        // The int8 path needs shaderInt8 (Vulkan 1.2) and shaderIntegerDotProduct (Vulkan 1.3); a device that
        // has them gets them, one that lacks them is created without and `Plan::probe` says so.
        let mut have12 = vk::PhysicalDeviceVulkan12Features::default();
        let mut have13 = vk::PhysicalDeviceVulkan13Features::default();
        let mut query = vk::PhysicalDeviceFeatures2::default()
            .push(&mut have12)
            .push(&mut have13);
        instance.get_physical_device_features2(physical, &mut query);
        // `RPV_TEST_NO_INT8=1`: a device created without them (the generic loop's card).
        let int8 = std::env::var_os("RPV_TEST_NO_INT8").is_none()
            && properties.api_version >= vk::API_VERSION_1_3
            && have12.shader_int8 == vk::TRUE
            && have13.shader_integer_dot_product == vk::TRUE;
        let cache_control = properties.api_version >= vk::API_VERSION_1_3
            && have13.pipeline_creation_cache_control == vk::TRUE;
        let coop = if int8 {
            rpv_nn::probe_coop_matrix_int8(&entry, &instance, physical)
        } else {
            rpv_nn::CoopMatrixSupport::default()
        };
        let mut dev_exts: Vec<*const std::ffi::c_char> = Vec::new();
        if coop.enabled() {
            dev_exts.push(ash::khr::cooperative_matrix::NAME.as_ptr());
        }
        let mut on12 = vk::PhysicalDeviceVulkan12Features::default()
            .shader_int8(int8)
            .vulkan_memory_model(coop.enabled())
            .vulkan_memory_model_device_scope(coop.enabled());
        let mut on13 = vk::PhysicalDeviceVulkan13Features::default()
            .pipeline_creation_cache_control(cache_control)
            .shader_integer_dot_product(int8)
            .subgroup_size_control(coop.need_subgroup_size_control);
        let mut on_coop =
            vk::PhysicalDeviceCooperativeMatrixFeaturesKHR::default().cooperative_matrix(true);
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family as u32)
            .queue_priorities(&[1.0])];
        let mut create = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&dev_exts);
        if int8 {
            create = create.push(&mut on12);
        }
        if int8 || cache_control {
            create = create.push(&mut on13);
        }
        if coop.enabled() {
            create = create.push(&mut on_coop);
        }
        let device = instance.create_device(physical, &create, None)?;
        let pipeline_cache = std::sync::RwLock::new(
            device
                .create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None)
                .unwrap_or(vk::PipelineCache::null()),
        );
        let debug = if validate {
            let utils = ash::ext::debug_utils::Instance::load(&entry, &instance);
            let messenger = utils.create_debug_utils_messenger(
                &vk::DebugUtilsMessengerCreateInfoEXT::default()
                    .message_severity(
                        vk::DebugUtilsMessageSeverityFlagsEXT::WARNING
                            | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR,
                    )
                    .message_type(
                        vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                            | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                            | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
                    )
                    .pfn_user_callback(Some(on_message)),
                None,
            )?;
            Some((utils, messenger))
        } else {
            None
        };
        eprintln!(
            "device: {}{}",
            properties.device_name_as_c_str()?.to_string_lossy(),
            if validate {
                " (validation layer on)"
            } else {
                ""
            }
        );
        Ok(Arc::new(Gpu {
            queue: device.get_device_queue(family as u32, 0),
            family: family as u32,
            name: properties
                .device_name_as_c_str()?
                .to_string_lossy()
                .into_owned(),
            int8,
            coop_k_tile: coop.k_tile,
            coop_subgroup: coop.need_subgroup_size_control,
            pipeline_creation_cache_control: cache_control,
            timestamps: bits > 0,
            ms_per_tick: f64::from(properties.limits.timestamp_period) / 1e6,
            tick_mask: if bits >= 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            },
            _entry: entry,
            instance,
            physical,
            device,
            pipeline_cache,
            debug,
        }))
    }
}

fn floats(path: &std::path::Path) -> Res<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect())
}

fn hex32(s: &str) -> Res<[u8; 32]> {
    if s.len() != 64 {
        return Err("bad sha256".into());
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)?;
    }
    Ok(out)
}

fn size_arg(s: &str) -> Res<[u32; 2]> {
    let (w, h) = s.split_once('x').ok_or("--size is WxH")?;
    Ok([w.parse()?, h.parse()?])
}

fn option<'a>(args: &'a [String], name: &str) -> Res<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
        .ok_or_else(|| format!("missing {name}").into())
}

/// What one vector's output is held to.
#[derive(Clone, Copy)]
enum Gate {
    /// Every value within `rel * |want| + abs * max(1, max |want|)` (the reference is only float32-accurate).
    Values { rel: f64, abs: f64 },
    /// PSNR (peak 1.0) at least `psnr` dB; the share of values within `rel * |want| + abs` is printed, not
    /// gated (float order in a first convolution flips a few requantisations).
    Network { psnr: f64, rel: f64, abs: f64 },
}

struct Figures {
    max_abs: f64,
    max_rel: f64,
    within: f64,
    psnr: f64,
    pass: bool,
}

fn nan_max(a: f64, b: f64) -> f64 {
    // `f64::max` drops a NaN; keep it so the report shows it.
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

/// Errors of `got` against `want`; the relative one skips values under 1e-3, where the absolute bound of the
/// gate dominates. A NaN fails every gate.
fn compare(got: &[f32], want: &[f32], gate: Gate) -> Figures {
    let peak = want.iter().fold(1.0f64, |m, w| m.max(f64::from(w.abs())));
    let (rel_tol, abs_tol) = match gate {
        Gate::Values { rel, abs } => (rel, abs * peak),
        Gate::Network { rel, abs, .. } => (rel, abs),
    };
    let (mut max_abs, mut max_rel, mut inside, mut squares) = (0.0f64, 0.0f64, 0usize, 0.0f64);
    for (g, w) in got.iter().zip(want) {
        let e = f64::from((g - w).abs());
        inside += usize::from(e <= rel_tol * f64::from(w.abs()) + abs_tol);
        squares += e * e;
        max_abs = nan_max(max_abs, e);
        if w.abs() >= 1e-3 {
            max_rel = nan_max(max_rel, e / f64::from(w.abs()));
        }
    }
    let same_len = got.len() == want.len();
    let within = inside as f64 / want.len().max(1) as f64;
    let mse = squares / want.len().max(1) as f64;
    let psnr = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (1.0 / mse).log10()
    };
    let pass = same_len
        && match gate {
            Gate::Values { .. } => inside == want.len(),
            Gate::Network { psnr: min_psnr, .. } => psnr >= min_psnr,
        };
    Figures {
        max_abs,
        max_rel,
        within,
        psnr,
        pass,
    }
}

/// A figure for the JSON report: a NaN or an infinity is written as a string (JSON has neither).
fn figure(x: f64) -> Value {
    if x.is_nan() {
        json!("NaN")
    } else if x.is_infinite() {
        json!("inf")
    } else {
        json!(x)
    }
}

fn precision_arg(args: &[String]) -> Res<Precision> {
    match option(args, "--precision")? {
        "fp32" => Ok(Precision::Fp32),
        "int8" => Ok(Precision::Int8),
        other => Err(format!("--precision is fp32 or int8, not {other}").into()),
    }
}

fn ops(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let precision = precision_arg(args)?;
    let int8 = precision == Precision::Int8;
    let dir = std::path::PathBuf::from(option(args, "--vectors")?);
    let index: Value = serde_json::from_slice(&std::fs::read(dir.join("index.json"))?)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let mut all_ok = true;
    let mut rows = Vec::new();
    let mut figures = Vec::new();
    // The int8 run takes the vectors that carry an int8 expectation.
    let vectors: Vec<&Value> = index["vectors"]
        .as_array()
        .ok_or("index: vectors")?
        .iter()
        .filter(|v| !int8 || v.get("output_int8").is_some())
        .collect();
    for (n, v) in vectors.iter().enumerate() {
        let name = v["name"].as_str().ok_or("name")?;
        let row = (|| -> Res<(Figures, usize)> {
            let bytes = std::fs::read(dir.join(v["model"].as_str().ok_or("model")?))?;
            let model = Model::parse(&bytes, &hex32(v["model_sha256"].as_str().ok_or("sha")?)?)?;
            let shape: Vec<u32> = serde_json::from_value(v["input_shape"].clone())?;
            let mut plan = Plan::new(
                owner.clone(),
                &model,
                [shape[3], shape[2]],
                precision,
                NN_BUDGET,
            )?;
            let out_shape: Vec<u32> = serde_json::from_value(v["output_shape"].clone())?;
            if plan.output_size() != [out_shape[1], out_shape[2], out_shape[3]] {
                return Err(
                    format!("output size {:?} != {out_shape:?}", plan.output_size()).into(),
                );
            }
            let input = floats(&dir.join(v["input"].as_str().ok_or("input")?))?;
            let want_key = if int8 { "output_int8" } else { "output" };
            let want = floats(&dir.join(v[want_key].as_str().ok_or("output")?))?;
            // Every other vector goes in two submissions at the middle step.
            let got = plan.run_once(gpu.queue, gpu.family, &input, n % 2 == 1)?;
            let gate = if int8 && v["kind"] == "network" {
                Gate::Network {
                    psnr: 60.0,
                    rel: 2e-3,
                    abs: 2e-3,
                }
            } else {
                Gate::Values {
                    rel: 1e-4,
                    abs: 1e-5,
                }
            };
            Ok((compare(&got, &want, gate), plan.generic_steps()))
        })();
        let (f, generic) = row.unwrap_or_else(|e| {
            eprintln!("{name}: {e}");
            (
                Figures {
                    max_abs: f64::NAN,
                    max_rel: f64::NAN,
                    within: 0.0,
                    psnr: f64::NAN,
                    pass: false,
                },
                0,
            )
        });
        println!(
            "{} {name}: max abs {:.3e}, max rel {:.3e}, within {:.5}, PSNR {:.2} dB, {generic} generic steps",
            if f.pass { "pass" } else { "FAIL" },
            f.max_abs,
            f.max_rel,
            f.within,
            f.psnr
        );
        all_ok &= f.pass;
        rows.push(json!({"name": name, "split_submission": n % 2 == 1, "max_abs_error": figure(f.max_abs),
            "max_rel_error": figure(f.max_rel), "within_fraction": f.within, "psnr_db": figure(f.psnr),
            "generic_steps": generic, "pass": f.pass}));
        figures.push((f.max_abs, f.max_rel));
    }

    let mut rejects = Vec::new();
    for r in index["reject"].as_array().ok_or("index: reject")? {
        let name = r["name"].as_str().ok_or("name")?;
        let bytes = std::fs::read(dir.join(r["file"].as_str().ok_or("file")?))?;
        let refused = matches!(
            Model::parse(&bytes, &hex32(r["model_sha256"].as_str().ok_or("sha")?)?),
            Err(Error::Invalid(_))
        );
        println!("{} reject {name}", if refused { "pass" } else { "FAIL" });
        all_ok &= refused;
        rejects.push(json!({"name": name, "refused": refused}));
    }

    // Budgets on the smallest network vector (network A in fp32 at 1080p needs more than the 768 MiB budget): 1 MiB trips the activation check in `Model::plan`; one byte under the real
    // allocation total (the sum of the buffers' `VkMemoryRequirements`) is above every activation total and so
    // trips only the allocation check, which the error's `needed` tells apart.
    let net = vectors
        .iter()
        .filter(|v| v["kind"] == "network")
        .min_by_key(|v| {
            std::fs::metadata(dir.join(v["model"].as_str().unwrap_or_default()))
                .map_or(u64::MAX, |m| m.len())
        })
        .ok_or("no network vector")?;
    let bytes = std::fs::read(dir.join(net["model"].as_str().ok_or("model")?))?;
    let model = Model::parse(&bytes, &hex32(net["model_sha256"].as_str().ok_or("sha")?)?)?;
    let budget_refused = matches!(
        Plan::new(owner.clone(), &model, [1920, 1080], precision, 1 << 20),
        Err(Error::TooLarge { .. })
    );
    println!(
        "{} budget of 1 MiB refused",
        if budget_refused { "pass" } else { "FAIL" }
    );
    all_ok &= budget_refused;
    let allocated = Plan::new(owner.clone(), &model, [1920, 1080], precision, NN_BUDGET)
        .map(|p| p.allocated_bytes());
    let allocation_refused = match &allocated {
        Ok(total) => matches!(
            Plan::new(owner.clone(), &model, [1920, 1080], precision, total - 1),
            Err(Error::TooLarge { needed, .. }) if needed == *total
        ),
        Err(_) => false,
    };
    println!(
        "{} budget one byte under the allocation total refused by the allocation check ({:?} bytes allocated)",
        if allocation_refused { "pass" } else { "FAIL" },
        allocated.as_ref().ok()
    );
    all_ok &= allocation_refused;

    let probe = if int8 { Plan::probe(&**gpu) } else { Ok(()) };
    println!(
        "{} probe: {probe:?}",
        if probe.is_ok() { "pass" } else { "FAIL" }
    );
    all_ok &= probe.is_ok();
    let self_test = Plan::self_test(owner.clone(), gpu.queue, gpu.family, precision);
    println!(
        "{} self_test: {self_test:?}",
        if self_test.is_ok() { "pass" } else { "FAIL" }
    );
    all_ok &= self_test.is_ok();

    let findings = FINDINGS.load(Ordering::Relaxed);
    if gpu.debug.is_some() {
        println!("validation findings: {findings}");
        all_ok &= findings == 0;
    }
    let worst = |pick: fn(&(f64, f64)) -> f64| figures.iter().map(pick).fold(0.0, nan_max);
    let (worst_abs, worst_rel) = (worst(|f| f.0), worst(|f| f.1));
    let gate_text = if int8 {
        "networks: PSNR >= 60 dB (the share of values within 2e-3 * |want| + 2e-3 is reported, not gated); single convolutions: every value within 1e-4 * |want| + 1e-5 * max(1, max |want|)"
    } else {
        "|got - want| <= 1e-4 * |want| + 1e-5 * max(1, max |want| of the vector) per value"
    };
    std::fs::write(
        option(args, "--report")?,
        serde_json::to_string_pretty(&json!({
            "precision": if int8 { "int8" } else { "fp32" },
            "gate": gate_text,
            "relative_error_note": "values with |want| < 1e-3 are skipped for the relative figure",
            "device": gpu.name,
            "generic_loop_forced": std::env::var_os("RPV_NN_GENERIC").is_some_and(|v| v == "1"),
            "validation_layer": gpu.debug.is_some(),
            "validation_findings": findings,
            "passed": rows.iter().filter(|r| r["pass"] == true).count(),
            "total": rows.len(),
            "worst_abs_error": figure(worst_abs),
            "worst_rel_error": figure(worst_rel),
            "vectors": rows,
            "reject": rejects,
            "budget_refused": budget_refused,
            "allocation_budget_refused": allocation_refused,
            "allocated_bytes_1080p": allocated.as_ref().ok(),
            "probe": match &probe {
                Ok(()) => json!({"pass": true}),
                Err(e) => json!({"pass": false, "error": format!("{e}")}),
            },
            "self_test": match &self_test {
                Ok(e) => json!({"pass": true, "max_abs_error": e}),
                Err(e) => json!({"pass": false, "error": format!("{e}")}),
            },
            "all_pass": all_ok,
        }))?,
    )?;
    println!("{}", if all_ok { "all pass" } else { "FAILED" });
    Ok(i32::from(!all_ok))
}

fn model(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let bytes = std::fs::read(&args[1])?;
    let [w, h] = size_arg(option(args, "--size")?)?;
    let input = floats(option(args, "--input")?.as_ref())?;
    // Without --expect the run only writes --dump.
    let want = match option(args, "--expect") {
        Ok(path) => Some(floats(path.as_ref())?),
        Err(_) if option(args, "--dump").is_ok() => None,
        Err(e) => return Err(e),
    };
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let mut plan = Plan::new(
        owner,
        &Model::parse(&bytes, &sha256(&bytes))?,
        [w, h],
        precision_arg(args).unwrap_or(Precision::Fp32),
        NN_BUDGET,
    )?;
    let got = plan.run_once(gpu.queue, gpu.family, &input, false)?;
    if let Ok(path) = option(args, "--dump") {
        std::fs::write(
            path,
            got.iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>(),
        )?;
    }
    let Some(want) = want else {
        println!("dumped {} values", got.len());
        return Ok(0);
    };
    if got.len() != want.len() {
        return Err(format!("output has {} values, expected {}", got.len(), want.len()).into());
    }
    let mse = got
        .iter()
        .zip(&want)
        .map(|(g, w)| f64::from(g - w).powi(2))
        .sum::<f64>()
        / want.len() as f64;
    let psnr = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (1.0 / mse).log10()
    };
    println!("PSNR {psnr:.2} dB (peak 1.0, {} values)", want.len());
    Ok(i32::from(psnr < 60.0 || psnr.is_nan()))
}

/// `op` of every entry of the header, with the convolution shapes.
fn step_labels(bytes: &[u8]) -> Vec<String> {
    let end = 12 + u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let header: Value = serde_json::from_slice(&bytes[12..end]).unwrap_or(Value::Null);
    header["ops"]
        .as_array()
        .map(|ops| {
            ops.iter()
                .map(|o| match o["op"].as_str().unwrap_or("?") {
                    "Conv2d" => format!("Conv2d {}->{} k{}", o["cin"], o["cout"], o["k"]),
                    other => other.to_owned(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `--runs <warm-up>:<measured>` (default: int8 50:200, fp32 20:100).
fn runs_arg(args: &[String], precision: Precision) -> Res<(usize, usize)> {
    match option(args, "--runs") {
        Ok(v) => {
            let (a, b) = v.split_once(':').ok_or("--runs <warm-up>:<measured>")?;
            Ok((a.parse()?, b.parse()?))
        }
        Err(_) if precision == Precision::Int8 => Ok((50, 200)),
        Err(_) => Ok((20, 100)),
    }
}

/// Submits the command buffer `record` fills (`n` steps, `n + 1` timestamps) `warmup + runs` times; returns the
/// per-step milliseconds of the measured runs and, with `idle`, the total of one more run after 2 s idle.
fn timed(
    gpu: &Gpu,
    n: usize,
    warmup: usize,
    runs: usize,
    idle: bool,
    record: &mut dyn FnMut(vk::CommandBuffer, vk::QueryPool) -> Res<()>,
) -> Res<(Vec<Vec<f64>>, Option<f64>)> {
    let d = &gpu.device;
    unsafe {
        let queries = d.create_query_pool(
            &vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(n as u32 + 1),
            None,
        )?;
        let pool = d.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(gpu.family),
            None,
        )?;
        let fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
        let cb = d.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1),
        )?[0];
        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default())?;
        d.cmd_reset_query_pool(cb, queries, 0, n as u32 + 1);
        record(cb, queries)?;
        d.end_command_buffer(cb)?;
        let mut ticks = vec![0u64; n + 1];
        let mut samples: Vec<Vec<f64>> = Vec::new();
        let mut after_idle = None;
        for run in 0..warmup + runs + usize::from(idle) {
            if run == warmup + runs {
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            d.queue_submit(
                gpu.queue,
                &[vk::SubmitInfo::default().command_buffers(&[cb])],
                fence,
            )?;
            d.wait_for_fences(&[fence], true, u64::MAX)?;
            d.reset_fences(&[fence])?;
            d.get_query_pool_results(
                queries,
                0,
                &mut ticks[..],
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )?;
            let ms: Vec<f64> = ticks
                .windows(2)
                .map(|t| (t[1].wrapping_sub(t[0]) & gpu.tick_mask) as f64 * gpu.ms_per_tick)
                .collect();
            if run == warmup + runs {
                after_idle = Some(ms.iter().sum());
            } else if run >= warmup {
                samples.push(ms);
            }
        }
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        d.destroy_query_pool(queries, None);
        Ok((samples, after_idle))
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// `--idle` adds one reading after 2 s idle; `--dump <file>` writes the first run's output as f32.
fn time(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let precision = precision_arg(args).unwrap_or(Precision::Fp32);
    let (warmup, runs) = runs_arg(args, precision)?;
    if !gpu.timestamps {
        return Err("the queue has no timestamps".into());
    }
    let bytes = std::fs::read(&args[1])?;
    let [w, h] = size_arg(option(args, "--size")?)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let model = Model::parse(&bytes, &sha256(&bytes))?;
    let mut plan = Plan::new(owner, &model, [w, h], precision, NN_BUDGET)?;
    let n = plan.steps();
    // Real-looking input once; later runs reuse whatever the buffers hold.
    let channels = model_input_channels(&bytes);
    let input: Vec<f32> = (0..(channels * w * h) as usize)
        .map(|i| ((i * 2654435761) % 1000) as f32 / 1000.0)
        .collect();
    let output = plan.run_once(gpu.queue, gpu.family, &input, false)?;
    if let Ok(path) = option(args, "--dump") {
        std::fs::write(
            path,
            output
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<u8>>(),
        )?;
    }
    let idle = args.iter().any(|a| a == "--idle");
    let (samples, after_idle) = timed(gpu, n, warmup, runs, idle, &mut |cb, queries| {
        Ok(unsafe { plan.record(cb, 0..n, Some((queries, 0))) }?)
    })?;
    let total = median(samples.iter().map(|s| s.iter().sum()).collect());
    let mut per_step: Vec<(usize, f64)> = (0..n)
        .map(|i| (i, median(samples.iter().map(|s| s[i]).collect())))
        .collect();
    per_step.sort_by(|a, b| b.1.total_cmp(&a.1));
    let labels = step_labels(&bytes);
    println!(
        "{w}x{h} {precision:?}: median {total:.3} ms per frame over {runs} runs ({n} steps, {} generic, {} MiB allocated){}",
        plan.generic_steps(),
        plan.allocated_bytes() >> 20,
        after_idle.map_or(String::new(), |t| format!(", {t:.3} ms after 2 s idle"))
    );
    for (i, ms) in per_step.iter().take(3) {
        println!(
            "  step {i} ({}): {ms:.3} ms",
            labels.get(*i).map_or("?", String::as_str)
        );
    }
    if let Ok(path) = option(args, "--report") {
        let mut steps: Vec<_> = per_step.clone();
        steps.sort_by_key(|s| s.0);
        std::fs::write(
            path,
            serde_json::to_string_pretty(&json!({
                "model": args[1], "size": [w, h], "precision": format!("{precision:?}"),
                "device": gpu.name, "warmup_frames": warmup, "measured_frames": runs,
                "generic_loop_forced": std::env::var_os("RPV_NN_GENERIC").is_some_and(|v| v == "1"),
                "generic_steps": plan.generic_steps(), "allocated_bytes": plan.allocated_bytes(),
                "median_frame_ms": total, "after_2s_idle_ms": after_idle,
                "median_step_ms": steps.iter().map(|(i, ms)| json!({"step": i,
                    "op": labels.get(*i).map_or("?", String::as_str), "ms": ms})).collect::<Vec<_>>(),
            }))?,
        )?;
    }
    Ok(0)
}

/// `time-sample --fetches <f> --quads <q> [--previous] [--float] --grid WxH --source WxH [--from WxH]
/// [--report <json>]`: the fused block-input stand-in, 50 + 200 runs.
fn time_sample(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    if !gpu.timestamps {
        return Err("the queue has no timestamps".into());
    }
    let f: u32 = option(args, "--fetches")?.parse()?;
    let q: u32 = option(args, "--quads")?.parse()?;
    let previous = args.iter().any(|a| a == "--previous");
    let packed = !args.iter().any(|a| a == "--float");
    let grid = size_arg(option(args, "--grid")?)?;
    let source = size_arg(option(args, "--source")?)?;
    let from = option(args, "--from").map_or(Ok(source), size_arg)?;
    let (warmup, runs) = runs_arg(args, Precision::Int8)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let mut probe = SampleProbe::new(owner, (f, q, previous, packed), grid, source, from)?;
    let idle = args.iter().any(|a| a == "--idle");
    let (samples, after_idle) = timed(gpu, 1, warmup, runs, idle, &mut |cb, queries| {
        Ok(unsafe { probe.record(cb, Some((queries, 0))) }?)
    })?;
    let ms = median(samples.iter().map(|s| s[0]).collect());
    println!(
        "sample f{f} q{q} previous {previous} packed {packed} grid {}x{}: median {ms:.3} ms",
        grid[0], grid[1]
    );
    if let Ok(path) = option(args, "--report") {
        std::fs::write(
            path,
            serde_json::to_string_pretty(&json!({
                "pass": "fused block input stand-in", "fetches": f, "quads": q, "previous": previous,
                "packed": packed, "grid": grid, "source": source, "from": from, "device": gpu.name,
                "warmup_frames": warmup, "measured_frames": runs, "median_ms": ms,
                "after_2s_idle_ms": after_idle,
            }))?,
        )?;
    }
    Ok(0)
}

fn model_input_channels(bytes: &[u8]) -> u32 {
    let end = 12 + u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    serde_json::from_slice::<Value>(&bytes[12..end])
        .ok()
        .and_then(|h| h["input_channels"].as_u64())
        .unwrap_or(3) as u32
}

/// The RIFE bundle's six files on every case of a `rife_vectors.py` folder (`index.json`): the head on `rgb0` and
/// `rgb1`, block i on `block{i}_codes`, int8, against `head{n}_k2` / `block{i}_k2`. One TSV row per run.
fn bundle(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let bdir = std::path::PathBuf::from(option(args, "--bundle")?);
    let vdir = std::path::PathBuf::from(option(args, "--vectors")?);
    let index: Value = serde_json::from_slice(&std::fs::read(vdir.join("index.json"))?)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let mut tsv =
        String::from("file\tcase\tinput\tmean_abs\tmax_abs\tgeneric_steps\tinput_packed\tpass\n");
    let mut all_ok = true;
    let files: Vec<String> = std::iter::once("head".to_owned())
        .chain((0..5).map(|i| format!("block{i}")))
        .collect();
    for file in &files {
        let bytes = std::fs::read(bdir.join(format!("{file}.rpvnn")))?;
        let model = Model::parse(&bytes, &sha256(&bytes))?;
        for case in index["cases"].as_array().ok_or("index: cases")? {
            let cname = case["name"].as_str().ok_or("case name")?;
            let tensor = |name: &str| -> Res<(std::path::PathBuf, Vec<u32>)> {
                let t = case["tensors"]
                    .as_array()
                    .ok_or("tensors")?
                    .iter()
                    .find(|t| t["name"] == name)
                    .ok_or_else(|| format!("{cname}: no tensor {name}"))?;
                Ok((
                    vdir.join(t["file"].as_str().ok_or("file")?),
                    serde_json::from_value(t["shape"].clone())?,
                ))
            };
            let runs: Vec<(String, String)> = if file == "head" {
                vec![
                    ("rgb0".into(), "head0_k2".into()),
                    ("rgb1".into(), "head1_k2".into()),
                ]
            } else {
                vec![(format!("{file}_codes"), format!("{file}_k2"))]
            };
            for (inp, out) in runs {
                let ((ipath, ishape), (opath, oshape)) = (tensor(&inp)?, tensor(&out)?);
                let input: Vec<f32> = if ipath.extension().is_some_and(|e| e == "i8") {
                    std::fs::read(&ipath)?
                        .iter()
                        .map(|&b| f32::from(b as i8))
                        .collect()
                } else {
                    floats(&ipath)?
                };
                let want = floats(&opath)?;
                let mut plan = Plan::new(
                    owner.clone(),
                    &model,
                    [ishape[2], ishape[1]],
                    Precision::Int8,
                    NN_BUDGET,
                )?;
                if plan.input_shape() != [ishape[0], ishape[1], ishape[2]]
                    || plan.output_size() != [oshape[0], oshape[1], oshape[2]]
                {
                    return Err(format!(
                        "{file} {cname}: plan {:?} -> {:?}, stored {ishape:?} -> {oshape:?}",
                        plan.input_shape(),
                        plan.output_size()
                    )
                    .into());
                }
                let got = plan.run_once(gpu.queue, gpu.family, &input, false)?;
                let (mut sum, mut max) = (0.0f64, 0.0f64);
                for (g, w) in got.iter().zip(&want) {
                    let d = (f64::from(*g) - f64::from(*w)).abs();
                    sum += d;
                    max = if d.is_nan() || max.is_nan() {
                        f64::NAN
                    } else {
                        max.max(d)
                    };
                }
                let mean = sum / want.len() as f64;
                let pass = got.len() == want.len()
                    && mean <= 1e-4
                    && max <= 1e-2
                    && plan.generic_steps() == 0;
                all_ok &= pass;
                let row = format!(
                    "{file}\t{cname}\t{inp}\t{mean:.3e}\t{max:.3e}\t{}\t{}\t{}\n",
                    plan.generic_steps(),
                    plan.input_packed(),
                    if pass { "pass" } else { "FAIL" }
                );
                print!("{row}");
                tsv += &row;
            }
        }
    }
    std::fs::write(option(args, "--report")?, tsv)?;
    println!("{}", if all_ok { "all pass" } else { "FAILED" });
    Ok(i32::from(!all_ok))
}

/// A device-local buffer standing in for the restoration plan's output (the runner's source).
struct Owned<'a>(&'a Gpu, vk::Buffer, vk::DeviceMemory);
impl Drop for Owned<'_> {
    fn drop(&mut self) {
        unsafe {
            self.0.device.destroy_buffer(self.1, None);
            self.0.device.free_memory(self.2, None);
        }
    }
}

fn source_buffer(gpu: &Gpu, size: u64) -> Res<Owned<'_>> {
    let d = &gpu.device;
    unsafe {
        let buffer = d.create_buffer(
            &vk::BufferCreateInfo::default().size(size).usage(
                vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_SRC
                    | vk::BufferUsageFlags::TRANSFER_DST,
            ),
            None,
        )?;
        let req = d.get_buffer_memory_requirements(buffer);
        let mem = gpu.memory();
        let fits = |i: &u32, flags| {
            req.memory_type_bits & (1 << i) != 0
                && mem.memory_types[*i as usize].property_flags.contains(flags)
        };
        let ty = (0..mem.memory_type_count)
            .find(|i| fits(i, vk::MemoryPropertyFlags::DEVICE_LOCAL))
            .or_else(|| {
                (0..mem.memory_type_count).find(|i| fits(i, vk::MemoryPropertyFlags::empty()))
            })
            .ok_or("no memory type")?;
        let memory = d.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(ty),
            None,
        )?;
        d.bind_buffer_memory(buffer, memory, 0)?;
        Ok(Owned(gpu, buffer, memory))
    }
}

/// `(c, h, w)` values to the activation layout (one quad per pixel; with `byte`, int8 codes packed four per
/// word, the same index at byte width), and back.
fn to_quads(v: &[f32], [c, h, w]: [usize; 3]) -> Vec<u8> {
    let q = c.div_ceil(4);
    let mut out = vec![0f32; h * w * q * 4];
    for ch in 0..c {
        for p in 0..h * w {
            out[(p * q + ch / 4) * 4 + ch % 4] = v[ch * h * w + p];
        }
    }
    out.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn from_quads(bytes: &[u8], [c, h, w]: [usize; 3], byte: bool) -> Vec<f32> {
    let q = c.div_ceil(4);
    let at = |i: usize| {
        if byte {
            f32::from(bytes[i] as i8)
        } else {
            f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap())
        }
    };
    let mut out = vec![0f32; c * h * w];
    for ch in 0..c {
        for p in 0..h * w {
            out[ch * h * w + p] = at((p * q + ch / 4) * 4 + ch % 4);
        }
    }
    out
}

fn bytes_f32(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

/// Mean and max absolute difference (a NaN or a length mismatch gives NaN).
fn mean_max(got: &[f32], want: &[f32]) -> (f64, f64) {
    if got.len() != want.len() {
        return (f64::NAN, f64::NAN);
    }
    let (mut sum, mut max) = (0.0f64, 0.0f64);
    for (g, w) in got.iter().zip(want) {
        let d = (f64::from(*g) - f64::from(*w)).abs();
        sum += d;
        max = nan_max(max, d);
    }
    (sum / want.len().max(1) as f64, max)
}

/// A picture row: Y'CbCr x 255, mean absolute difference <= 0.1 level and at most 0.1% of the pixels with a
/// channel more than 2 levels off. Returns (mean, max, share of such pixels, pass).
fn picture(got: &[f32], want: &[f32], pixels: usize) -> (f64, f64, f64, bool) {
    let (mean, max) = mean_max(got, want);
    let (mean, max) = (mean * 255.0, max * 255.0);
    let over = (0..pixels)
        .filter(|&p| {
            (0..3).any(|c| {
                (f64::from(got[c * pixels + p]) - f64::from(want[c * pixels + p])).abs() * 255.0
                    > 2.0
            })
        })
        .count();
    let share = over as f64 / pixels as f64;
    (mean, max, share, mean <= 0.1 && share <= 1e-3)
}

/// `rife-equal --manifest <json> --vectors <dir> --report <tsv> [--cases a,b] [--cache <case>]`: per case the whole
/// chain from the two restored pictures (colour, head and block outputs read back on the way), then each input
/// pass, the fit, hold and final passes alone on the stored inputs; with `--cache`, the pairs (a, b), (b, a) on one runner
/// against a fresh runner's (b, a).
fn rife_equal(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let manifest = std::path::PathBuf::from(option(args, "--manifest")?);
    let vdir = std::path::PathBuf::from(option(args, "--vectors")?);
    let index: Value = serde_json::from_slice(&std::fs::read(vdir.join("index.json"))?)?;
    let msha = hex32(
        index["bundle_manifest_sha256"]
            .as_str()
            .ok_or("index: bundle_manifest_sha256")?,
    )?;
    let only: Option<Vec<&str>> = option(args, "--cases").ok().map(|c| c.split(',').collect());
    let cache = option(args, "--cache").ok();
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let (q, f) = (gpu.queue, gpu.family);
    let mut tsv = String::from("case\tstage\tmean_abs\tmax_abs\tshare\tgate\n");
    let mut all_ok = true;
    let mut row = |tsv: &mut String,
                   case: &str,
                   stage: &str,
                   m: f64,
                   x: f64,
                   share: f64,
                   gate: Option<bool>| {
        let g = match gate {
            None => "info",
            Some(true) => "pass",
            Some(false) => "FAIL",
        };
        all_ok &= gate != Some(false);
        let line = format!("{case}\t{stage}\t{m:.3e}\t{x:.3e}\t{share:.3e}\t{g}\n");
        print!("{line}");
        tsv.push_str(&line);
    };
    for case in index["cases"].as_array().ok_or("index: cases")? {
        let cname = case["name"].as_str().ok_or("case name")?;
        if only.as_ref().is_some_and(|o| !o.contains(&cname)) {
            continue;
        }
        let tensor = |name: &str| -> Res<(Vec<u8>, [usize; 3])> {
            let t = case["tensors"]
                .as_array()
                .ok_or("tensors")?
                .iter()
                .find(|t| t["name"] == name)
                .ok_or_else(|| format!("{cname}: no tensor {name}"))?;
            let shape: Vec<usize> = serde_json::from_value(t["shape"].clone())?;
            Ok((
                std::fs::read(vdir.join(t["file"].as_str().ok_or("file")?))?,
                [shape[0], shape[1], shape[2]],
            ))
        };
        let size: Vec<u32> = serde_json::from_value(case["size"].clone())?;
        let (h, w) = (size[0], size[1]);
        let pixels = (w * h) as usize;
        let src = source_buffer(gpu, u64::from(w * h) * 16)?;
        let source = (src.1, u64::from(w * h) * 16);
        // The vectors are the chain with the hold and all 208 block4 channels on, whatever the default or env says.
        let new = || {
            rpv_nn::Rife::new_with_options(
                owner.clone(),
                &manifest,
                &msha,
                [w, h],
                Some(source),
                NN_BUDGET,
                rpv_nn::RifeOptions {
                    hold: true,
                    keep_block4_feat: true,
                    ..rpv_nn::RifeOptions::default()
                },
            )
        };
        let push = |r: &mut Rife, input: &str, cut: bool| -> Res<u64> {
            let (data, shape) = tensor(input)?;
            upload(&*owner, q, f, source.0, &to_quads(&bytes_f32(&data), shape))?;
            let (g, steps) = r.push(cut);
            r.run(q, f, g, steps)?;
            Ok(g)
        };
        let read = |r: &Rife, name: &str, shape: [usize; 3], byte: bool| -> Res<Vec<f32>> {
            let (buffer, len) = r.buffer(name).ok_or_else(|| format!("no buffer {name}"))?;
            Ok(from_quads(
                &download(&*owner, q, f, buffer, len)?,
                shape,
                byte,
            ))
        };
        {
            let mut r = new()?;
            push(&mut r, "input0_ycc", true)?;
            let g = push(&mut r, "input1_ycc", false)?;
            // The whole chain, then what it computed on the way (the first stage that differs).
            let (want, shape) = tensor("final_ycc")?;
            let (m, x, share, pass) = picture(
                &read(&r, "final_ycc", shape, false)?,
                &bytes_f32(&want),
                pixels,
            );
            row(&mut tsv, cname, "chain", m, x, share, Some(pass));
            let names: Vec<String> = ["rgb0", "rgb1", "head0", "head1"]
                .iter()
                .map(|s| s.to_string())
                .chain((0..5).map(|i| format!("block{i}_k2")))
                .collect();
            for name in &names {
                let stored = if name.starts_with("head") {
                    format!("{name}_k2")
                } else {
                    name.clone()
                };
                let (want, shape) = tensor(&stored)?;
                let (m, x) = mean_max(&read(&r, name, shape, false)?, &bytes_f32(&want));
                row(&mut tsv, cname, &format!("chain.{name}"), m, x, 0.0, None);
            }
            let steps = r.step_names();
            let at = |n: &str| steps.iter().position(|s| s == n).ok_or("step");
            // The pair again from the stored head outputs: what the head's own differences change downstream.
            for name in ["head0", "head1"] {
                let (data, shape) = tensor(&format!("{name}_k2"))?;
                upload(
                    &*owner,
                    q,
                    f,
                    r.buffer(name).ok_or("buffer")?.0,
                    &to_quads(&bytes_f32(&data), shape),
                )?;
            }
            r.run(q, f, g, at("input0")?..steps.len())?;
            let (want, shape) = tensor("final_ycc")?;
            let (m, x, share, _) = picture(
                &read(&r, "final_ycc", shape, false)?,
                &bytes_f32(&want),
                pixels,
            );
            row(&mut tsv, cname, "chain-from-stored-head", m, x, share, None);
            // Each pass alone on the stored inputs.
            for name in names.iter() {
                let stored = if name.starts_with("head") {
                    format!("{name}_k2")
                } else {
                    name.clone()
                };
                let (data, shape) = tensor(&stored)?;
                let (buffer, len) = r.buffer(name).ok_or("buffer")?;
                let bytes = to_quads(&bytes_f32(&data), shape);
                if bytes.len() as u64 != len {
                    return Err(format!(
                        "{cname} {name}: {} bytes stored, {len} in the runner",
                        bytes.len()
                    )
                    .into());
                }
                upload(&*owner, q, f, buffer, &bytes)?;
            }
            for i in 0..5 {
                let s = at(&format!("input{i}"))?;
                r.run(q, f, g, s..s + 1)?;
                let (want, shape) = tensor(&format!("block{i}_codes"))?;
                let got = read(&r, &format!("block{i}_codes"), shape, true)?;
                let want: Vec<f32> = want.iter().map(|&b| f32::from(b as i8)).collect();
                let (m, x) = mean_max(&got, &want);
                let share = got.iter().zip(&want).filter(|(g, w)| g != w).count() as f64
                    / want.len() as f64;
                row(
                    &mut tsv,
                    cname,
                    &format!("input{i}"),
                    m,
                    x,
                    share,
                    Some(x <= 1.0 && share <= 1e-4),
                );
            }
            // The fit and hold passes alone, each from the stored output of the pass before it; the gates are
            // in the passes' own units (levels and sums of levels; shares of 1).
            for (name, gate) in [("fit", 0.5), ("hold", 0.005)] {
                let s = at(name)?;
                r.run(q, f, g, s..s + 1)?;
                let (want, shape) = tensor(name)?;
                let (m, x) = mean_max(&read(&r, name, shape, false)?, &bytes_f32(&want));
                row(&mut tsv, cname, name, m, x, 0.0, Some(x <= gate));
                let (buffer, _) = r.buffer(name).ok_or("buffer")?;
                upload(&*owner, q, f, buffer, &to_quads(&bytes_f32(&want), shape))?;
            }
            let s = at("final")?;
            r.run(q, f, g, s..s + 1)?;
            let (want, shape) = tensor("final_ycc")?;
            let (m, x, share, pass) = picture(
                &read(&r, "final_ycc", shape, false)?,
                &bytes_f32(&want),
                pixels,
            );
            row(&mut tsv, cname, "final", m, x, share, Some(pass));
            drop(r);
            // Pruned block4 (80 flow+mask channels) must produce bit-identical final_ycc (`max_abs == 0.0`).
            let mut r_pruned = rpv_nn::Rife::new_with_options(
                owner.clone(),
                &manifest,
                &msha,
                [w, h],
                Some(source),
                NN_BUDGET,
                rpv_nn::RifeOptions {
                    hold: true,
                    keep_block4_feat: false,
                    ..rpv_nn::RifeOptions::default()
                },
            )?;
            push(&mut r_pruned, "input0_ycc", true)?;
            push(&mut r_pruned, "input1_ycc", false)?;
            let got_pruned = read(&r_pruned, "final_ycc", shape, false)?;
            let (m_p, x_p) = mean_max(&got_pruned, &bytes_f32(&want));
            let same_as_unpruned = {
                let mut r_full = new()?;
                push(&mut r_full, "input0_ycc", true)?;
                push(&mut r_full, "input1_ycc", false)?;
                let got_full = read(&r_full, "final_ycc", shape, false)?;
                mean_max(&got_pruned, &got_full).1 == 0.0
            };
            row(
                &mut tsv,
                cname,
                "pruned-block4",
                m_p,
                x_p,
                0.0,
                Some(same_as_unpruned),
            );
        }
        if cache == Some(cname) {
            let first = {
                let mut r = new()?;
                for (input, cut) in [
                    ("input0_ycc", true),
                    ("input1_ycc", false),
                    ("input0_ycc", false),
                ] {
                    push(&mut r, input, cut)?;
                }
                let (buffer, len) = r.output();
                (download(&*owner, q, f, buffer, len)?, r.counters())
            };
            let mut r = new()?;
            push(&mut r, "input1_ycc", true)?;
            push(&mut r, "input0_ycc", false)?;
            let (buffer, len) = r.output();
            let fresh = download(&*owner, q, f, buffer, len)?;
            let differ = first.0.iter().zip(&fresh).filter(|(a, b)| a != b).count();
            let c = first.1;
            let pass = differ == 0
                && first.0.len() == fresh.len()
                && c.heads == 3
                && c.pairs == 2
                && c.pushed == 3;
            println!("{cname} cache: {differ} bytes differ, counters {c:?}");
            row(
                &mut tsv,
                cname,
                "cache",
                differ as f64,
                c.heads as f64,
                c.pairs as f64,
                Some(pass),
            );
        }
    }
    std::fs::write(option(args, "--report")?, tsv)?;
    println!("{}", if all_ok { "all pass" } else { "FAILED" });
    Ok(i32::from(!all_ok))
}

/// `rife-pair --manifest <json> --input0 <f32> --input1 <f32> --size WxH [--fused] [--tmu] [--scale 0|1|2]
/// [--dump <f32>] [--dump-maps <f32>] [--report <json>] [--runs W:R]`: pushes the two restored pictures
/// (`(3, h, w)` floats) into one runner, runs the pair, writes the invented picture (`(3, h, w)` floats), with
/// `--dump-maps` the fit and hold passes' outputs (`(16, ph / 8, pw / 8)` then `(2, ph / 32, pw / 32)` floats)
/// and, with `--report`, the per-step medians of `W` warm-up and `R` measured runs of every step (cache in use:
/// one colour pass and one head per pair).
/// `RPV_RIFE_HOLD=0` in the environment runs it without the hold pass (the hold map is then written as zeros).
fn rife_pair(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let manifest = std::path::PathBuf::from(option(args, "--manifest")?);
    let [w, h] = size_arg(option(args, "--size")?)?;
    let bytes = std::fs::read(&manifest)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let (q, f) = (gpu.queue, gpu.family);
    let fused = args.iter().any(|a| a == "--fused");
    let tmu = args.iter().any(|a| a == "--tmu");
    let scale: u32 = option(args, "--scale")
        .ok()
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(0);
    let src = if fused {
        None
    } else {
        let [iw, ih] = if scale == 2 || (scale == 0 && u64::from(w) * u64::from(h) > 1920 * 1080) {
            [w.div_ceil(2), h.div_ceil(2)]
        } else {
            [w, h]
        };
        Some(source_buffer(gpu, u64::from(iw * ih) * 16)?)
    };
    let mut r = if fused || tmu || scale != 0 {
        Rife::new_with_options(
            owner.clone(),
            &manifest,
            &sha256(&bytes),
            [w, h],
            src.as_ref()
                .map(|s| (s.1, u64::from(r_internal_px(w, h, scale)) * 16)),
            NN_BUDGET,
            RifeOptions {
                hold: std::env::var_os("RPV_RIFE_HOLD").as_deref()
                    != Some(std::ffi::OsStr::new("0")),
                keep_block4_feat: false,
                fused_frame_in: fused,
                fused_frame_out: fused,
                tmu_input: tmu,
                internal_scale: scale,
                ..RifeOptions::default()
            },
        )?
    } else {
        Rife::new(
            owner.clone(),
            &manifest,
            &sha256(&bytes),
            [w, h],
            (src.as_ref().unwrap().1, u64::from(w * h) * 16),
        )?
    };
    let [iw, ih] = r.internal_size();
    let shape = [3, ih as usize, iw as usize];
    if !r.hold()
        && let Some((buffer, len)) = r.buffer("hold")
    {
        let ones: Vec<u8> = std::iter::repeat_n(1f32.to_le_bytes(), len as usize / 4)
            .flatten()
            .collect();
        upload(&*owner, q, f, buffer, &ones)?;
    }
    let _dummy_yuv = if let Some(src_buf) = src.as_ref() {
        for (i, input) in ["--input0", "--input1"].iter().enumerate() {
            let picture = floats(std::path::Path::new(option(args, input)?))?;
            if picture.len() != 3 * (iw * ih) as usize {
                return Err(
                    format!("{input}: {} floats, not 3 x {ih} x {iw}", picture.len()).into(),
                );
            }
            upload(&*owner, q, f, src_buf.1, &to_quads(&picture, shape))?;
            let (g, steps) = r.push(i == 0);
            r.run(q, f, g, steps)?;
        }
        None
    } else {
        let y_bytes = vec![128u8; (w * h) as usize];
        let uv_bytes = vec![128u8; ((w.div_ceil(2)) * (h.div_ceil(2)) * 2) as usize];
        let y_img = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &y_bytes,
        )?;
        let uv_img = TestImg::create_uploaded(
            gpu,
            w.div_ceil(2),
            h.div_ceil(2),
            vk::Format::R8G8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &uv_bytes,
        )?;
        r.set_frame_in(
            y_img.view,
            uv_img.view,
            [w, h],
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            false,
            [0, 0],
        )?;
        let _ = r.push(true);
        Some((y_img, uv_img))
    };
    if let Ok(path) = option(args, "--dump") {
        let (buffer, len) = r.output();
        let out = from_quads(&download(&*owner, q, f, buffer, len)?, shape, false);
        std::fs::write(
            path,
            out.iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<u8>>(),
        )?;
    }
    if let Ok(path) = option(args, "--dump-maps") {
        // What decided where picture k shows: the fit cells then the hold texels, planar.
        let (pw, ph) = (iw.div_ceil(64) as usize * 64, ih.div_ceil(64) as usize * 64);
        let mut out = Vec::new();
        for (name, shape) in [
            ("fit", [16, ph / 8, pw / 8]),
            ("hold", [2, ph / 32, pw / 32]),
        ] {
            let (buffer, len) = r.buffer(name).ok_or("buffer")?;
            let map = from_quads(&download(&*owner, q, f, buffer, len)?, shape, false);
            // With the hold off nothing is held: the map says so, whatever the unused texels contain.
            let used = name != "hold" || r.hold();
            out.extend(map.iter().map(|&x| if used { x } else { 0.0 }));
        }
        std::fs::write(
            path,
            out.iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<u8>>(),
        )?;
    }
    if let Ok(path) = option(args, "--report") {
        let (warmup, runs) = runs_arg(args, Precision::Int8)?;
        let ms = r.measure_steps(q, f, gpu.tick_mask.count_ones(), warmup, runs)?;
        let names = r.step_names();
        let total_ms: f64 = ms.iter().sum();
        let block_ms: f64 = names
            .iter()
            .zip(&ms)
            .filter(|(n, _)| n.starts_with("input") || n.starts_with("block"))
            .map(|(_, m)| *m)
            .sum();
        let alloc_bytes = r.allocated_bytes();
        let report = json!({
            "device": gpu.name,
            "size": [w, h],
            "internal_size": [iw, ih],
            "internal_scale": r.internal_scale(),
            "tmu_input": r.tmu_input(),
            "allocated_bytes": alloc_bytes,
            "warmup": warmup,
            "runs": runs,
            "counters": format!("{:?}", r.counters()),
            "total_ms": total_ms,
            "block0_4_ms": block_ms,
            "steps": names.iter().zip(&ms).map(|(n, m)| json!({"name": n, "ms": m})).collect::<Vec<_>>(),
        });
        std::fs::write(path, serde_json::to_string_pretty(&report)?)?;
        println!(
            "{} steps, {:.3} ms per pair, block0..4(t) {:.3} ms, {} MiB allocated",
            ms.len(),
            total_ms,
            block_ms,
            alloc_bytes >> 20
        );
    }
    println!("counters {:?}", r.counters());
    Ok(0)
}

fn r_internal_px(w: u32, h: u32, scale: u32) -> u32 {
    let s = if scale == 2 || (scale == 0 && u64::from(w) * u64::from(h) > 1920 * 1080) {
        2
    } else {
        1
    };
    w.div_ceil(s) * h.div_ceil(s)
}

struct TestImg<'a> {
    gpu: &'a Gpu,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    width: u32,
    height: u32,
}

impl Drop for TestImg<'_> {
    fn drop(&mut self) {
        let d = &self.gpu.device;
        unsafe {
            if self.view != vk::ImageView::null() {
                d.destroy_image_view(self.view, None);
            }
            if self.image != vk::Image::null() {
                d.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                d.free_memory(self.memory, None);
            }
        }
    }
}

fn run_cb(gpu: &Gpu, f: impl FnOnce(vk::CommandBuffer) -> Res<()>) -> Res<()> {
    let d = &gpu.device;
    unsafe {
        let pool = d.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(gpu.family),
            None,
        )?;
        let cb = d.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1),
        )?[0];
        let fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
        let res = (|| -> Res<()> {
            d.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            f(cb)?;
            d.end_command_buffer(cb)?;
            d.queue_submit(
                gpu.queue,
                &[vk::SubmitInfo::default().command_buffers(&[cb])],
                fence,
            )?;
            d.wait_for_fences(&[fence], true, u64::MAX)?;
            Ok(())
        })();
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        res
    }
}

fn staging_buf(gpu: &Gpu, bytes: u64, usage: vk::BufferUsageFlags) -> Res<Owned<'_>> {
    let d = &gpu.device;
    unsafe {
        let buf = d.create_buffer(
            &vk::BufferCreateInfo::default().size(bytes).usage(usage),
            None,
        )?;
        let req = d.get_buffer_memory_requirements(buf);
        let mem = gpu.memory();
        let want = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let ty = (0..mem.memory_type_count)
            .find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && mem.memory_types[i as usize].property_flags.contains(want)
            })
            .ok_or("no host-visible memory type")?;
        let memory = d.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(ty),
            None,
        )?;
        d.bind_buffer_memory(buf, memory, 0)?;
        Ok(Owned(gpu, buf, memory))
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_img_barrier(
    d: &ash::Device,
    cb: vk::CommandBuffer,
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
    src_access: vk::AccessFlags,
    dst_access: vk::AccessFlags,
) {
    let b = vk::ImageMemoryBarrier::default()
        .old_layout(old)
        .new_layout(new)
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    unsafe {
        d.cmd_pipeline_barrier(
            cb,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[b],
        );
    }
}

impl<'a> TestImg<'a> {
    fn create(
        gpu: &'a Gpu,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
    ) -> Res<Self> {
        let d = &gpu.device;
        unsafe {
            let image = d.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(usage)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )?;
            let req = d.get_image_memory_requirements(image);
            let mem = gpu.memory();
            let ty = (0..mem.memory_type_count)
                .find(|&i| {
                    req.memory_type_bits & (1 << i) != 0
                        && mem.memory_types[i as usize]
                            .property_flags
                            .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                })
                .ok_or("no device-local image memory type")?;
            let memory = d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )?;
            if let Err(e) = d.bind_image_memory(image, memory, 0) {
                d.destroy_image(image, None);
                d.free_memory(memory, None);
                return Err(e.into());
            }
            let view = match d.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    }),
                None,
            ) {
                Ok(v) => v,
                Err(e) => {
                    d.destroy_image(image, None);
                    d.free_memory(memory, None);
                    return Err(e.into());
                }
            };
            Ok(Self {
                gpu,
                image,
                memory,
                view,
                width,
                height,
            })
        }
    }

    fn create_uploaded(
        gpu: &'a Gpu,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        final_layout: vk::ImageLayout,
        data: &[u8],
    ) -> Res<Self> {
        let img = Self::create(
            gpu,
            width,
            height,
            format,
            usage | vk::ImageUsageFlags::TRANSFER_DST,
        )?;
        let stage = staging_buf(gpu, data.len() as u64, vk::BufferUsageFlags::TRANSFER_SRC)?;
        let d = &gpu.device;
        unsafe {
            let ptr = d.map_memory(stage.2, 0, data.len() as u64, vk::MemoryMapFlags::empty())?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
            d.unmap_memory(stage.2);
        }
        run_cb(gpu, |cb| {
            cmd_img_barrier(
                d,
                cb,
                img.image,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::empty(),
                vk::AccessFlags::TRANSFER_WRITE,
            );
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                });
            unsafe {
                d.cmd_copy_buffer_to_image(
                    cb,
                    stage.1,
                    img.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
            }
            cmd_img_barrier(
                d,
                cb,
                img.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                final_layout,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
            );
            Ok(())
        })?;
        Ok(img)
    }

    fn transition(&self, old: vk::ImageLayout, new: vk::ImageLayout) -> Res<()> {
        let d = &self.gpu.device;
        run_cb(self.gpu, |cb| {
            cmd_img_barrier(
                d,
                cb,
                self.image,
                old,
                new,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::AccessFlags::MEMORY_WRITE,
                vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            );
            Ok(())
        })
    }

    fn download(&self, cur_layout: vk::ImageLayout, bytes: usize) -> Res<Vec<u8>> {
        let d = &self.gpu.device;
        let stage = staging_buf(self.gpu, bytes as u64, vk::BufferUsageFlags::TRANSFER_DST)?;
        run_cb(self.gpu, |cb| {
            cmd_img_barrier(
                d,
                cb,
                self.image,
                cur_layout,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::TRANSFER_READ,
            );
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: self.width,
                    height: self.height,
                    depth: 1,
                });
            unsafe {
                d.cmd_copy_image_to_buffer(
                    cb,
                    self.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    stage.1,
                    &[region],
                );
            }
            cmd_img_barrier(
                d,
                cb,
                self.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                cur_layout,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::TRANSFER_READ,
                vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
            );
            Ok(())
        })?;
        let mut out = vec![0u8; bytes];
        unsafe {
            let ptr = d.map_memory(stage.2, 0, bytes as u64, vk::MemoryMapFlags::empty())?;
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr(), bytes);
            d.unmap_memory(stage.2);
        }
        Ok(out)
    }
}

fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x007f_ffff;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    } else if exp >= 31 {
        return sign | 0x7c00;
    }
    sign | ((exp as u16) << 10) | ((mant + 0x1000) >> 13) as u16
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = i32::from((h >> 10) & 0x1f);
    let mant = u32::from(h & 0x03ff);
    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut e = -14i32;
            let mut m = mant;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | (((exp - 15 + 127) as u32) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

fn srgb_to_linear(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(v: f32) -> f32 {
    let c = v.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn rgb_to_ycc709(r: f32, g: f32, b: f32) -> [f32; 3] {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = 0.5 + (b - y) / 1.8556;
    let cr = 0.5 + (r - y) / 1.5748;
    [
        ((16.0 + 219.0 * y) / 255.0).clamp(0.0, 1.0),
        ((128.0 + 224.0 * (cb - 0.5)) / 255.0).clamp(0.0, 1.0),
        ((128.0 + 224.0 * (cr - 0.5)) / 255.0).clamp(0.0, 1.0),
    ]
}

fn ycc_planar_to_rgba16f(ycc: &[f32], w: u32, h: u32) -> Vec<u8> {
    let px = (w * h) as usize;
    let mut out = Vec::with_capacity(px * 8);
    for i in 0..px {
        let y = (ycc[i] * 255.0 - 16.0) / 219.0;
        let cb = (ycc[px + i] * 255.0 - 128.0) / 224.0;
        let cr = (ycc[2 * px + i] * 255.0 - 128.0) / 224.0;
        let r = srgb_to_linear(y + 1.5748 * cr);
        let g = srgb_to_linear(y - 0.187324 * cb - 0.468124 * cr);
        let b = srgb_to_linear(y + 1.8556 * cb);
        out.extend_from_slice(&f32_to_f16(r).to_le_bytes());
        out.extend_from_slice(&f32_to_f16(g).to_le_bytes());
        out.extend_from_slice(&f32_to_f16(b).to_le_bytes());
        out.extend_from_slice(&f32_to_f16(1.0).to_le_bytes());
    }
    out
}

fn synthetic_ycc(w: u32, h: u32, shift_x: f32, shift_y: f32, noise_sigma: f32) -> Vec<f32> {
    let px = (w * h) as usize;
    let mut out = vec![0f32; px * 3];
    let mut rng: u64 = 0x9e37_79b9_7f4a_7c15 ^ (shift_x.to_bits() as u64) << 17;
    let mut next_gauss = || -> f32 {
        let mut u = || -> f32 {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (((rng >> 40) as u32) as f32 + 0.5) / 16777216.0
        };
        let u1 = u().max(1e-6);
        let u2 = u();
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
    };
    for y in 0..h {
        for x in 0..w {
            let sx = x as f32 - shift_x;
            let sy = y as f32 - shift_y;
            let wave1 = 0.5 + 0.5 * (sx * 0.035 + sy * 0.022).sin();
            let wave2 = 0.5 + 0.5 * (sx * 0.018 - sy * 0.041).cos();
            let cx = sx - w as f32 * 0.68;
            let cy = sy - h as f32 * 0.55;
            let disk = ((cx * cx + cy * cy).sqrt() < h as f32 * 0.18) as i32 as f32;
            let box_hit = sx > w as f32 * 0.15
                && sx < w as f32 * 0.45
                && sy > h as f32 * 0.2
                && sy < h as f32 * 0.65;
            let mut r = 0.14 + 0.36 * wave1 + 0.18 * wave2;
            let mut g = 0.12 + 0.30 * (sx / w as f32).clamp(0.0, 1.0) + 0.25 * wave2;
            let mut b = 0.18 + 0.42 * (sy / h as f32).clamp(0.0, 1.0) + 0.15 * wave1;
            if box_hit {
                r = 0.80;
                g = 0.28 + 0.20 * wave1;
                b = 0.22;
            } else if disk > 0.5 {
                r = 0.22;
                g = 0.72;
                b = 0.78;
            }
            if noise_sigma > 0.0 {
                let n = next_gauss() * (noise_sigma / 255.0);
                r += n;
                g += n;
                b += n;
            }
            let ycc = rgb_to_ycc709(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0));
            let idx = (y * w + x) as usize;
            out[idx] = ycc[0];
            out[px + idx] = ycc[1];
            out[2 * px + idx] = ycc[2];
        }
    }
    out
}

fn encode_plane_u8(vals: &[f32]) -> Vec<u8> {
    vals.iter()
        .map(|&v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect()
}

fn encode_plane_u16(vals: &[f32], bit_depth: u8, high_aligned: bool) -> Vec<u8> {
    let max_code = ((1u32 << bit_depth) - 1) as f32;
    let shift = if high_aligned { 16 - bit_depth } else { 0 };
    vals.iter()
        .flat_map(|&v| {
            let code = (v.clamp(0.0, 1.0) * max_code).round() as u16;
            (code << shift).to_le_bytes()
        })
        .collect()
}

fn rife_canvas_check(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let manifest = std::path::PathBuf::from(option(args, "--manifest")?);
    let mbytes = std::fs::read(&manifest)?;
    let msha = sha256(&mbytes);
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let (q, f) = (gpu.queue, gpu.family);
    let quick = args.iter().any(|a| a == "--quick");

    // Dedicated real-scene dump mode for Wave 1 blind visual vote.
    if let Ok(dump_dir) = option(args, "--dump-dir") {
        let dir = std::path::PathBuf::from(dump_dir);
        std::fs::create_dir_all(&dir)?;
        let [w, h] = size_arg(option(args, "--size")?)?;
        let [cw, ch] = option(args, "--canvas").map_or(Ok([w, h]), size_arg)?;
        let t: f32 = option(args, "--t")
            .ok()
            .map(|s| s.parse())
            .transpose()?
            .unwrap_or(0.5);
        let sigma_bg: f32 = option(args, "--sigma-bg")
            .ok()
            .map(|s| s.parse())
            .transpose()?
            .unwrap_or(-1.0);
        let h_cam: [f32; 6] = if let Ok(s) = option(args, "--h-cam") {
            let vals: Vec<f32> = s
                .split(',')
                .map(|x| x.parse())
                .collect::<std::result::Result<_, _>>()?;
            if vals.len() != 6 {
                return Err("--h-cam expects 6 comma-separated floats".into());
            }
            vals.try_into().unwrap()
        } else {
            [0.0; 6]
        };
        let f0_rgb = floats(std::path::Path::new(option(args, "--frame0")?))?;
        let f1_rgb = floats(std::path::Path::new(option(args, "--frame1")?))?;
        let px = (w * h) as usize;
        if f0_rgb.len() != px * 3 || f1_rgb.len() != px * 3 {
            return Err(
                "frame0/frame1 must be planar/interleaved RGB float32 matching 3*W*H".into(),
            );
        }
        // Input files are interleaved HWC linear RGB [0, 1].
        let make_canvas = |rgb: &[f32]| -> Vec<u8> {
            let mut out = Vec::with_capacity(px * 8);
            for i in 0..px {
                out.extend_from_slice(&f32_to_f16(rgb[i * 3]).to_le_bytes());
                out.extend_from_slice(&f32_to_f16(rgb[i * 3 + 1]).to_le_bytes());
                out.extend_from_slice(&f32_to_f16(rgb[i * 3 + 2]).to_le_bytes());
                out.extend_from_slice(&f32_to_f16(1.0).to_le_bytes());
            }
            out
        };
        let make_ycc = |rgb: &[f32]| -> (Vec<f32>, Vec<u8>, Vec<u8>) {
            let mut ycc = vec![0f32; px * 3];
            let mut y_u8 = vec![0u8; px];
            let cw2 = w.div_ceil(2) as usize;
            let ch2 = h.div_ceil(2) as usize;
            let mut uv_u8 = vec![0u8; cw2 * ch2 * 2];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let i = y * w as usize + x;
                    let s = rgb_to_ycc709(
                        linear_to_srgb(rgb[i * 3]),
                        linear_to_srgb(rgb[i * 3 + 1]),
                        linear_to_srgb(rgb[i * 3 + 2]),
                    );
                    ycc[i] = s[0];
                    ycc[px + i] = s[1];
                    ycc[2 * px + i] = s[2];
                    y_u8[i] = (s[0] * 255.0).round() as u8;
                }
            }
            for cy in 0..ch2 {
                for cx in 0..cw2 {
                    let mut cb = 0.0f32;
                    let mut cr = 0.0f32;
                    let mut n = 0.0f32;
                    for dy in 0..2 {
                        for dx in 0..2 {
                            let sx = (cx * 2 + dx).min(w as usize - 1);
                            let sy = (cy * 2 + dy).min(h as usize - 1);
                            let i = sy * w as usize + sx;
                            cb += ycc[px + i];
                            cr += ycc[2 * px + i];
                            n += 1.0;
                        }
                    }
                    uv_u8[(cy * cw2 + cx) * 2] = ((cb / n) * 255.0).round() as u8;
                    uv_u8[(cy * cw2 + cx) * 2 + 1] = ((cr / n) * 255.0).round() as u8;
                }
            }
            (ycc, y_u8, uv_u8)
        };
        let (ycc0, y0, uv0) = make_ycc(&f0_rgb);
        let (ycc1, y1, uv1) = make_ycc(&f1_rgb);
        let c0 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &make_canvas(&f0_rgb),
        )?;
        let c1 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &make_canvas(&f1_rgb),
        )?;
        let dst_img = TestImg::create(
            gpu,
            cw,
            ch,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC,
        )?;
        dst_img.transition(vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL)?;
        let yi0 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &y0,
        )?;
        let uvi0 = TestImg::create_uploaded(
            gpu,
            w.div_ceil(2),
            h.div_ceil(2),
            vk::Format::R8G8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &uv0,
        )?;
        let yi1 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &y1,
        )?;
        let uvi1 = TestImg::create_uploaded(
            gpu,
            w.div_ceil(2),
            h.div_ceil(2),
            vk::Format::R8G8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &uv1,
        )?;

        let mut r = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            [w, h],
            None,
            NN_BUDGET,
            RifeOptions {
                hold: true,
                fused_frame_in: true,
                tmu_input: true,
                canvas_only: true,
                internal_scale: 0,
                ..RifeOptions::default()
            },
        )?;
        let internal_scale = r.internal_scale();
        r.set_timestep_f32(0.5)?;
        r.set_pan_params(RifePanParams {
            h_cam,
            sigma_bg,
            var_b_grain: true,
        });
        let frame0 = RifeFrameIn {
            planes: [yi0.view, uvi0.view, uvi0.view],
            plane_count: 2,
            extent: [w, h],
            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            chroma: ChromaLayout::SemiPlanar420,
            bit_depth: 8,
            high_aligned: true,
            crop: [0, 0],
            transfer: Transfer::Sdr,
            matrix: rpv_nn::ColorMatrix::Bt709,
            full_range: false,
        };
        let frame1 = RifeFrameIn {
            planes: [yi1.view, uvi1.view, uvi1.view],
            plane_count: 2,
            extent: [w, h],
            layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            chroma: ChromaLayout::SemiPlanar420,
            bit_depth: 8,
            high_aligned: true,
            crop: [0, 0],
            transfer: Transfer::Sdr,
            matrix: rpv_nn::ColorMatrix::Bt709,
            full_range: false,
        };
        r.set_frame_in_ext(&frame0)?;
        let (g0, s0) = r.push(true);
        r.run(q, f, g0, s0)?;
        r.confirm(g0);
        r.set_frame_in_ext(&frame1)?;
        let (g1, _) = r.push(false);
        run_cb(gpu, |cb| {
            unsafe { r.record_detect(g1, cb)? };
            Ok(())
        })?;
        r.confirm(g1);
        run_cb(gpu, |cb| {
            unsafe { r.record_finish_anchor(g1, cb)? };
            Ok(())
        })?;
        run_cb(gpu, |cb| {
            unsafe { r.record_instant(g1, cb, t)? };
            Ok(())
        })?;
        let dump_target = |r: &mut Rife, name: &str| -> Res<()> {
            run_cb(gpu, |cb| {
                unsafe {
                    r.record_final_canvas(
                        g1,
                        cb,
                        &RifeCanvasTarget {
                            canvas0: c0.view,
                            canvas1: c1.view,
                            target: dst_img.view,
                            layout0: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            layout1: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            target_layout: vk::ImageLayout::GENERAL,
                            fp16: true,
                            canvas: [cw, ch],
                            origin: [0, 0],
                            output: [cw, ch],
                            black_nits: 0.0,
                            peak_nits: 1.0,
                            has_b: true,
                        },
                    )?
                };
                Ok(())
            })?;
            let raw = dst_img.download(vk::ImageLayout::GENERAL, (cw * ch * 8) as usize)?;
            let mut rgb_out = Vec::with_capacity((cw * ch * 3) as usize * 4);
            for chunk in raw.as_chunks::<8>().0 {
                let r = f16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]]));
                let g = f16_to_f32(u16::from_le_bytes([chunk[2], chunk[3]]));
                let b = f16_to_f32(u16::from_le_bytes([chunk[4], chunk[5]]));
                rgb_out.extend_from_slice(&r.to_le_bytes());
                rgb_out.extend_from_slice(&g.to_le_bytes());
                rgb_out.extend_from_slice(&b.to_le_bytes());
            }
            std::fs::write(dir.join(name), rgb_out)?;
            Ok(())
        };
        dump_target(&mut r, "var_b.f32")?;
        r.set_pan_params(RifePanParams {
            h_cam,
            sigma_bg,
            var_b_grain: false,
        });
        dump_target(&mut r, "var_a.f32")?;
        let hold_pct = if let Some((hb, hl)) = r.buffer("hold") {
            let hv = bytes_f32(&download(&*owner, q, f, hb, hl)?);
            let held = hv
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|c| c[2] > 0.34 || c[3] > 0.32)
                .count() as f32
                / (hv.len() / 4).max(1) as f32;
            held * 100.0
        } else {
            -1.0
        };
        drop(r);

        // Legacy stock SSBO baseline (sigma_bg=0.0, internal_scale=1).
        let src_s = source_buffer(gpu, u64::from(w * h) * 16)?;
        let mut r_stock = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            [w, h],
            Some((src_s.1, u64::from(w * h) * 16)),
            NN_BUDGET,
            RifeOptions {
                hold: true,
                internal_scale: 1,
                ..RifeOptions::default()
            },
        )?;
        r_stock.set_timestep_f32(t)?;
        for (i, ycc) in [&ycc0, &ycc1].iter().enumerate() {
            upload(
                &*owner,
                q,
                f,
                src_s.1,
                &to_quads(ycc, [3, h as usize, w as usize]),
            )?;
            let (gs, ss) = r_stock.push(i == 0);
            r_stock.run(q, f, gs, ss)?;
        }
        let stock_hold_pct = if let Some((hb, hl)) = r_stock.buffer("hold") {
            let hv = bytes_f32(&download(&*owner, q, f, hb, hl)?);
            let held = hv
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|c| c[2] > 0.34 || c[3] > 0.32)
                .count() as f32
                / (hv.len() / 4).max(1) as f32;
            held * 100.0
        } else {
            -1.0
        };
        let (ob, ol) = r_stock.output();
        let stock_ycc = from_quads(
            &download(&*owner, q, f, ob, ol)?,
            [3, h as usize, w as usize],
            false,
        );
        std::fs::write(
            dir.join("stock_ycc.f32"),
            stock_ycc
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<u8>>(),
        )?;
        std::fs::write(
            dir.join("meta.json"),
            serde_json::to_string_pretty(&json!({
                "size": [w, h],
                "canvas": [cw, ch],
                "t": t,
                "sigma_bg": sigma_bg,
                "h_cam": h_cam,
                "internal_scale": internal_scale,
                "hold_pct": hold_pct,
                "stock_hold_pct": stock_hold_pct,
            }))?,
        )?;
        println!(
            "dumped var_b.f32, var_a.f32, stock_ycc.f32 to {} (hold={hold_pct:.2}% stock_hold={stock_hold_pct:.2}%)",
            dir.display()
        );
        return Ok(0);
    }

    let mut all_ok = true;
    let mut report = serde_json::Map::new();

    // 1. TMU vs SSBO parity
    let parity_sizes: &[[u32; 2]] = if quick {
        &[[854, 480]]
    } else {
        &[[854, 480], [1280, 720], [1920, 1080]]
    };
    let mut parity_rows = Vec::new();
    for &[w, h] in parity_sizes {
        let ycc0 = synthetic_ycc(w, h, 0.0, 0.0, 0.0);
        let ycc1 = synthetic_ycc(w, h, 3.5, -1.5, 0.0);
        let shape = [3, h as usize, w as usize];
        let src = source_buffer(gpu, u64::from(w * h) * 16)?;
        let run_mode = |tmu: bool| -> Res<(Vec<f32>, f32)> {
            let mut r = Rife::new_with_options(
                owner.clone(),
                &manifest,
                &msha,
                [w, h],
                Some((src.1, u64::from(w * h) * 16)),
                NN_BUDGET,
                RifeOptions {
                    hold: true,
                    tmu_input: tmu,
                    internal_scale: 1,
                    ..RifeOptions::default()
                },
            )?;
            for (i, ycc) in [&ycc0, &ycc1].iter().enumerate() {
                upload(&*owner, q, f, src.1, &to_quads(ycc, shape))?;
                let (g, steps) = r.push(i == 0);
                r.run(q, f, g, steps)?;
            }
            let hold_pct = if let Some((hb, hl)) = r.buffer("hold") {
                let hv = bytes_f32(&download(&*owner, q, f, hb, hl)?);
                let held = hv
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|c| c[2] > 0.34 || c[3] > 0.32)
                    .count() as f32
                    / (hv.len() / 4).max(1) as f32;
                held * 100.0
            } else {
                0.0
            };
            let (ob, ol) = r.output();
            Ok((
                from_quads(&download(&*owner, q, f, ob, ol)?, shape, false),
                hold_pct,
            ))
        };
        let (ssbo, _) = run_mode(false)?;
        let (tmu, tmu_hold_pct) = run_mode(true)?;
        let (mean, max) = mean_max(&tmu, &ssbo);
        let (mean_lvl, max_lvl) = (mean * 255.0, max * 255.0);
        let pass = mean_lvl.is_finite() && mean_lvl <= 0.25 && tmu_hold_pct < 5.0;
        all_ok &= pass;
        println!(
            "{} parity {w}x{h}: mean_abs={mean_lvl:.4}/255 max_abs={max_lvl:.4}/255 hold={tmu_hold_pct:.2}% (gate <= 0.25, hold < 5%)",
            if pass { "pass" } else { "FAIL" }
        );
        parity_rows.push(json!({"size": [w, h], "mean_abs_lvl": mean_lvl, "max_abs_lvl": max_lvl, "tmu_hold_pct": tmu_hold_pct, "pass": pass}));
    }
    report.insert("parity".into(), Value::Array(parity_rows));

    // 2. 1080p warm timing + final_canvas timing (skipped in --quick)
    if !quick {
        let (w, h) = (1920u32, 1080u32);
        let y_bytes = encode_plane_u8(&vec![0.5; (w * h) as usize]);
        let uv_bytes = encode_plane_u8(&vec![0.5; (w / 2 * h / 2 * 2) as usize]);
        let y_img = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &y_bytes,
        )?;
        let uv_img = TestImg::create_uploaded(
            gpu,
            w / 2,
            h / 2,
            vk::Format::R8G8_UNORM,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &uv_bytes,
        )?;
        let mut r = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            [w, h],
            None,
            NN_BUDGET,
            RifeOptions {
                hold: true,
                fused_frame_in: true,
                tmu_input: true,
                canvas_only: true,
                internal_scale: 1,
                ..RifeOptions::default()
            },
        )?;
        r.set_frame_in(
            y_img.view,
            uv_img.view,
            [w, h],
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            false,
            [0, 0],
        )?;
        let (g0, s0) = r.push(true);
        r.run(q, f, g0, s0)?;
        r.confirm(g0);
        r.set_frame_in(
            y_img.view,
            uv_img.view,
            [w, h],
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            false,
            [0, 0],
        )?;
        let (g1, s1) = r.push(false);
        r.run(q, f, g1, s1)?;
        r.confirm(g1);
        let (inst_samples, _) = timed(gpu, 1, 20, 100, false, &mut |cb, queries| {
            unsafe {
                gpu.device
                    .cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, queries, 0);
                r.record_instant(g1, cb, 0.5)?;
                gpu.device.cmd_write_timestamp(
                    cb,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    queries,
                    1,
                );
            }
            Ok(())
        })?;
        let record_instant_ms = median(inst_samples.iter().map(|s| s[0]).collect());
        let ms = r.measure_steps(q, f, gpu.tick_mask.count_ones(), 20, 100)?;
        let names = r.step_names();
        let total_ms: f64 = ms.iter().sum();
        let block_steps_ms: f64 = names
            .iter()
            .zip(&ms)
            .filter(|(n, _)| n.starts_with("input") || n.starts_with("block"))
            .map(|(_, m)| *m)
            .sum();
        let no_coop = rpv_nn::coop_disabled();
        let timing_pass = no_coop || record_instant_ms <= 1.70;
        all_ok &= timing_pass;
        println!(
            "{} 1080p warm (coop={}): record_instant={record_instant_ms:.3} ms (gate <= 1.70 ms) steps_total={total_ms:.3} ms block0..4_steps={block_steps_ms:.3} ms alloc={} MiB",
            if timing_pass { "pass" } else { "FAIL" },
            !no_coop,
            r.allocated_bytes() >> 20
        );
        let mut fc_rows = Vec::new();
        for &[cw, ch] in &[[2560u32, 1440u32], [3840u32, 2160u32]] {
            for fp16 in [true, false] {
                let fmt = if fp16 {
                    vk::Format::R16G16B16A16_SFLOAT
                } else {
                    vk::Format::R32G32B32A32_SFLOAT
                };
                let bpp = if fp16 { 8 } else { 16 };
                let z = vec![0u8; (w * h * bpp) as usize];
                let c0 = TestImg::create_uploaded(
                    gpu,
                    w,
                    h,
                    fmt,
                    vk::ImageUsageFlags::SAMPLED,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    &z,
                )?;
                let c1 = TestImg::create_uploaded(
                    gpu,
                    w,
                    h,
                    fmt,
                    vk::ImageUsageFlags::SAMPLED,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    &z,
                )?;
                let dst = TestImg::create(
                    gpu,
                    cw,
                    ch,
                    fmt,
                    vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC,
                )?;
                dst.transition(vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL)?;
                let (samples, _) = timed(gpu, 1, 15, 40, false, &mut |cb, queries| {
                    unsafe {
                        gpu.device.cmd_write_timestamp(
                            cb,
                            vk::PipelineStageFlags::TOP_OF_PIPE,
                            queries,
                            0,
                        );
                        r.record_final_canvas(
                            g1,
                            cb,
                            &RifeCanvasTarget {
                                canvas0: c0.view,
                                canvas1: c1.view,
                                target: dst.view,
                                layout0: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                layout1: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                target_layout: vk::ImageLayout::GENERAL,
                                fp16,
                                canvas: [cw, ch],
                                origin: [0, 0],
                                output: [cw, ch],
                                black_nits: 0.0,
                                peak_nits: 1.0,
                                has_b: true,
                            },
                        )?;
                        gpu.device.cmd_write_timestamp(
                            cb,
                            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                            queries,
                            1,
                        );
                    }
                    Ok(())
                })?;
                let fc_ms = median(samples.iter().map(|s| s[0]).collect());
                println!(
                    "info final_canvas {cw}x{ch} {}: {fc_ms:.3} ms",
                    if fp16 { "fp16" } else { "fp32" }
                );
                fc_rows.push(json!({"canvas": [cw, ch], "fp16": fp16, "ms": fc_ms}));
            }
        }
        report.insert("timing_1080p".into(), json!({
            "coop": !no_coop, "record_instant_ms": record_instant_ms,
            "total_ms": total_ms, "block0_4_steps_ms": block_steps_ms,
            "allocated_bytes": r.allocated_bytes(), "pass": timing_pass,
            "steps": names.iter().zip(&ms).map(|(n, m)| json!({"name": n, "ms": m})).collect::<Vec<_>>(),
            "final_canvas": fc_rows,
        }));
    }

    // 3. 4K VRAM
    {
        let r4k = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            [3840, 2160],
            None,
            NN_BUDGET,
            RifeOptions {
                hold: true,
                fused_frame_in: true,
                tmu_input: true,
                canvas_only: true,
                internal_scale: 0,
                ..RifeOptions::default()
            },
        )?;
        let bytes = r4k.allocated_bytes();
        let mib = bytes as f64 / (1024.0 * 1024.0);
        let pass = r4k.internal_scale() == 2 && bytes <= 350 * 1024 * 1024;
        all_ok &= pass;
        println!(
            "{} 4K VRAM: scale={} allocated={mib:.1} MiB (gate <= 350 MiB)",
            if pass { "pass" } else { "FAIL" },
            r4k.internal_scale()
        );
        report.insert(
            "vram_4k".into(),
            json!({"internal_scale": r4k.internal_scale(), "allocated_bytes": bytes, "pass": pass}),
        );
    }

    // 4. Input formats + HDR via set_frame_in_ext
    {
        let (w, h) = (128u32, 128u32);
        let px = (w * h) as usize;
        let y_vals = vec![0.6f32; px];
        let u_vals = vec![0.45f32; px];
        let v_vals = vec![0.58f32; px];
        let uv_inter: Vec<f32> = u_vals[..px / 4]
            .iter()
            .zip(&v_vals[..px / 4])
            .flat_map(|(&u, &v)| [u, v])
            .collect();
        let uv422_p = vec![0.5f32; (w / 2 * h) as usize];
        let mut r = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            [w, h],
            None,
            NN_BUDGET,
            RifeOptions {
                hold: true,
                fused_frame_in: true,
                tmu_input: true,
                canvas_only: true,
                internal_scale: 1,
                ..RifeOptions::default()
            },
        )?;
        let cases: Vec<(&str, ChromaLayout, u8, bool, Transfer, u8)> = vec![
            (
                "nv12_8b",
                ChromaLayout::SemiPlanar420,
                8,
                true,
                Transfer::Sdr,
                2,
            ),
            (
                "p010_10b_hi",
                ChromaLayout::SemiPlanar420,
                10,
                true,
                Transfer::Sdr,
                2,
            ),
            (
                "i420_8b",
                ChromaLayout::Planar420,
                8,
                true,
                Transfer::Sdr,
                3,
            ),
            (
                "i420_10b_lo",
                ChromaLayout::Planar420,
                10,
                false,
                Transfer::Sdr,
                3,
            ),
            (
                "i420_12b_lo",
                ChromaLayout::Planar420,
                12,
                false,
                Transfer::Sdr,
                3,
            ),
            (
                "i422_8b",
                ChromaLayout::Planar422,
                8,
                true,
                Transfer::Sdr,
                3,
            ),
            (
                "i422_10b_lo",
                ChromaLayout::Planar422,
                10,
                false,
                Transfer::Sdr,
                3,
            ),
            (
                "i444_8b",
                ChromaLayout::Planar444,
                8,
                true,
                Transfer::Sdr,
                3,
            ),
            (
                "i444_10b_lo",
                ChromaLayout::Planar444,
                10,
                false,
                Transfer::Sdr,
                3,
            ),
            ("gbr_8b", ChromaLayout::Gbr, 8, true, Transfer::Sdr, 3),
            (
                "hdr_pq_10b_hi",
                ChromaLayout::SemiPlanar420,
                10,
                true,
                Transfer::Pq,
                2,
            ),
            (
                "hdr_hlg_10b_hi",
                ChromaLayout::SemiPlanar420,
                10,
                true,
                Transfer::Hlg,
                2,
            ),
        ];
        let mut fmt_rows = Vec::new();
        for (fmt_idx, (name, chroma, bd, hi, tr, pc)) in cases.into_iter().enumerate() {
            let (cw, ch) = match chroma {
                ChromaLayout::SemiPlanar420 | ChromaLayout::Planar420 => (w / 2, h / 2),
                ChromaLayout::Planar422 | ChromaLayout::SemiPlanar422 => (w / 2, h),
                _ => (w, h),
            };
            let is_16 = bd > 8;
            let fmt1 = if is_16 {
                vk::Format::R16_UNORM
            } else {
                vk::Format::R8_UNORM
            };
            let fmt2 = if is_16 {
                vk::Format::R16G16_UNORM
            } else {
                vk::Format::R8G8_UNORM
            };
            let enc1 = |vals: &[f32]| {
                if is_16 {
                    encode_plane_u16(vals, bd, hi)
                } else {
                    encode_plane_u8(vals)
                }
            };
            let p0 = TestImg::create_uploaded(
                gpu,
                w,
                h,
                fmt1,
                vk::ImageUsageFlags::SAMPLED,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                &enc1(&y_vals),
            )?;
            let p1 = if pc == 2 {
                TestImg::create_uploaded(
                    gpu,
                    cw,
                    ch,
                    fmt2,
                    vk::ImageUsageFlags::SAMPLED,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    &enc1(&uv_inter),
                )?
            } else {
                let slice = if matches!(chroma, ChromaLayout::Planar422) {
                    &uv422_p[..]
                } else {
                    &u_vals[..(cw * ch) as usize]
                };
                TestImg::create_uploaded(
                    gpu,
                    cw,
                    ch,
                    fmt1,
                    vk::ImageUsageFlags::SAMPLED,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    &enc1(slice),
                )?
            };
            let p2 = if pc == 3 {
                let slice = if matches!(chroma, ChromaLayout::Planar422) {
                    &uv422_p[..]
                } else {
                    &v_vals[..(cw * ch) as usize]
                };
                Some(TestImg::create_uploaded(
                    gpu,
                    cw,
                    ch,
                    fmt1,
                    vk::ImageUsageFlags::SAMPLED,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    &enc1(slice),
                )?)
            } else {
                None
            };
            let frame = RifeFrameIn {
                planes: [
                    p0.view,
                    p1.view,
                    p2.as_ref().map_or(vk::ImageView::null(), |x| x.view),
                ],
                plane_count: pc,
                extent: [w, h],
                layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                chroma,
                bit_depth: bd,
                high_aligned: hi,
                crop: [0, 0],
                transfer: tr,
                matrix: rpv_nn::ColorMatrix::Bt709,
                full_range: false,
            };
            r.set_frame_in_ext(&frame)?;
            let (g, _) = r.push(true);
            r.run(q, f, g, 0..1)?;
            let rgb_name = if fmt_idx % 2 == 0 { "rgb1" } else { "rgb0" };
            let (rb, rl) = r.buffer(rgb_name).ok_or("no rgb buffer")?;
            let vals = bytes_f32(&download(&*owner, q, f, rb, rl)?);
            let mean = vals
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| (c[0] + c[1] + c[2]) / 3.0)
                .sum::<f32>()
                / (px as f32);
            let finite = vals.iter().all(|x| x.is_finite());
            let pass = finite && mean > 0.05 && mean < 0.99;
            all_ok &= pass;
            println!(
                "{} format {name}: mean_rgb={mean:.3} finite={finite}",
                if pass { "pass" } else { "FAIL" }
            );
            fmt_rows.push(json!({"name": name, "mean_rgb": mean, "finite": finite, "pass": pass}));
        }
        report.insert("formats".into(), Value::Array(fmt_rows));
    }

    // 5. final_yuv zero-RGB-roundtrip
    {
        let (w, h) = (128u32, 128u32);
        let px = (w * h) as usize;
        let y0 = vec![0.5f32; px];
        let u0 = vec![0.45f32; px / 4];
        let v0 = vec![0.55f32; px / 4];
        let uv0: Vec<f32> = u0.iter().zip(&v0).flat_map(|(&u, &v)| [u, v]).collect();
        let mut r = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            [w, h],
            None,
            NN_BUDGET,
            RifeOptions {
                hold: true,
                fused_frame_in: true,
                fused_frame_out: true,
                tmu_input: true,
                canvas_only: false,
                internal_scale: 1,
                ..RifeOptions::default()
            },
        )?;
        let mut yuv_rows = Vec::new();
        for (name, chroma, bd, dst_ten) in [
            ("sp420_8b", ChromaLayout::SemiPlanar420, 8u8, false),
            ("sp420_10b", ChromaLayout::SemiPlanar420, 10u8, true),
            ("p420_8b", ChromaLayout::Planar420, 8u8, false),
        ] {
            let is_16 = bd > 8;
            let f1 = if is_16 {
                vk::Format::R16_UNORM
            } else {
                vk::Format::R8_UNORM
            };
            let f2 = if is_16 {
                vk::Format::R16G16_UNORM
            } else {
                vk::Format::R8G8_UNORM
            };
            let enc = |v: &[f32]| {
                if is_16 {
                    encode_plane_u16(v, bd, true)
                } else {
                    encode_plane_u8(v)
                }
            };
            let py = TestImg::create_uploaded(
                gpu,
                w,
                h,
                f1,
                vk::ImageUsageFlags::SAMPLED,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                &enc(&y0),
            )?;
            let (pc, pu, pv) = if chroma == ChromaLayout::SemiPlanar420 {
                (
                    2u8,
                    TestImg::create_uploaded(
                        gpu,
                        w / 2,
                        h / 2,
                        f2,
                        vk::ImageUsageFlags::SAMPLED,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        &enc(&uv0),
                    )?,
                    None,
                )
            } else {
                (
                    3u8,
                    TestImg::create_uploaded(
                        gpu,
                        w / 2,
                        h / 2,
                        f1,
                        vk::ImageUsageFlags::SAMPLED,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        &enc(&u0),
                    )?,
                    Some(TestImg::create_uploaded(
                        gpu,
                        w / 2,
                        h / 2,
                        f1,
                        vk::ImageUsageFlags::SAMPLED,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        &enc(&v0),
                    )?),
                )
            };
            let pv_view = pv.as_ref().map_or(vk::ImageView::null(), |x| x.view);
            let fin = RifeFrameIn {
                planes: [py.view, pu.view, pv_view],
                plane_count: pc,
                extent: [w, h],
                layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                chroma,
                bit_depth: bd,
                high_aligned: true,
                crop: [0, 0],
                transfer: Transfer::Sdr,
                matrix: rpv_nn::ColorMatrix::Bt709,
                full_range: false,
            };
            r.set_frame_in_ext(&fin)?;
            let (g0, s0) = r.push(true);
            r.run(q, f, g0, s0)?;
            r.confirm(g0);
            r.set_frame_in_ext(&fin)?;
            let (g1, _) = r.push(false);
            run_cb(gpu, |cb| {
                unsafe {
                    r.record_detect(g1, cb)?;
                }
                Ok(())
            })?;
            r.confirm(g1);
            run_cb(gpu, |cb| {
                unsafe {
                    r.record_finish_anchor(g1, cb)?;
                    r.record_final_yuv(
                        g1,
                        cb,
                        &RifeYuvTarget {
                            planes0: [py.view, pu.view, pv_view],
                            planes1: [py.view, pu.view, pv_view],
                            plane_count: pc,
                            extent: [w, h],
                            layout0: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            layout1: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            chroma,
                            src_bit_depth: bd,
                            src_high_aligned: true,
                            dst_ten,
                            crop: [0, 0],
                            has_b: true,
                        },
                    )?;
                }
                Ok(())
            })?;
            let (ob, ol) = r.output();
            let raw = download(&*owner, q, f, ob, ol)?;
            let (uv_off, expected_len) = rpv_nn::FrameOut::layout([w, h], dst_ten);
            let uv_off = uv_off as usize;
            let nonzero = raw[..uv_off].iter().any(|&b| b != 0);
            let mean_y = if dst_ten {
                raw[..uv_off]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| (u16::from_le_bytes(*c) >> 6) as f64 / 1020.0)
                    .sum::<f64>()
                    / px as f64
            } else {
                raw[..uv_off]
                    .iter()
                    .map(|&b| f64::from(b) / 255.0)
                    .sum::<f64>()
                    / px as f64
            };
            let pass = ol >= expected_len && nonzero && (mean_y - 0.5).abs() < 0.08;
            all_ok &= pass;
            println!(
                "{} final_yuv {name}: mean_y={mean_y:.3} len={ol}",
                if pass { "pass" } else { "FAIL" }
            );
            yuv_rows.push(json!({"name": name, "mean_y": mean_y, "len": ol, "pass": pass}));
        }
        report.insert("final_yuv".into(), Value::Array(yuv_rows));
    }

    // 6. Pan-aware bad_fit (hold_wgsl)
    {
        let (w, h) = (640u32, 384u32);
        let ycc0 = synthetic_ycc(w, h, 0.0, 0.0, 3.5);
        let ycc1 = synthetic_ycc(w, h, 4.0, 2.0, 3.5);
        let src = source_buffer(gpu, u64::from(w * h) * 16)?;
        let measure_hold = |sigma_bg: f32| -> Res<f32> {
            let mut r = Rife::new_with_options(
                owner.clone(),
                &manifest,
                &msha,
                [w, h],
                Some((src.1, u64::from(w * h) * 16)),
                NN_BUDGET,
                RifeOptions {
                    hold: true,
                    internal_scale: 1,
                    ..RifeOptions::default()
                },
            )?;
            r.set_pan_params(RifePanParams {
                h_cam: [0.0, 0.0, 4.0, 0.0, 0.0, 2.0],
                sigma_bg,
                var_b_grain: true,
            });
            for (i, ycc) in [&ycc0, &ycc1].iter().enumerate() {
                upload(
                    &*owner,
                    q,
                    f,
                    src.1,
                    &to_quads(ycc, [3, h as usize, w as usize]),
                )?;
                let (g, s) = r.push(i == 0);
                r.run(q, f, g, s)?;
            }
            let (hb, hl) = r.buffer("hold").ok_or("no hold buffer")?;
            let hv = bytes_f32(&download(&*owner, q, f, hb, hl)?);
            let held = hv
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|c| c[2] > 0.34 || c[3] > 0.32)
                .count() as f32
                / (hv.len() / 4).max(1) as f32;
            Ok(held)
        };
        let h_leg = measure_hold(0.0)?;
        let h_exp = measure_hold(10.0)?;
        let h_auto = measure_hold(-1.0)?;
        // Scene-cut protection: auto_sigma must never suppress a genuine inverted-frame cut.
        let ycc_clean = synthetic_ycc(w, h, 0.0, 0.0, 0.0);
        let ycc_cut: Vec<f32> = ycc_clean.iter().map(|&v| 1.0 - v).collect();
        let cut_auto = {
            let mut r = Rife::new_with_options(
                owner.clone(),
                &manifest,
                &msha,
                [w, h],
                Some((src.1, u64::from(w * h) * 16)),
                NN_BUDGET,
                RifeOptions {
                    hold: true,
                    internal_scale: 1,
                    ..RifeOptions::default()
                },
            )?;
            r.set_pan_params(RifePanParams {
                h_cam: [0.0; 6],
                sigma_bg: -1.0,
                var_b_grain: true,
            });
            for (i, ycc) in [&ycc_clean, &ycc_cut].iter().enumerate() {
                upload(
                    &*owner,
                    q,
                    f,
                    src.1,
                    &to_quads(ycc, [3, h as usize, w as usize]),
                )?;
                let (g, s) = r.push(i == 0);
                r.run(q, f, g, s)?;
            }
            let (hb, hl) = r.buffer("hold").ok_or("no hold buffer")?;
            let hv = bytes_f32(&download(&*owner, q, f, hb, hl)?);
            hv.as_chunks::<4>()
                .0
                .iter()
                .filter(|c| c[2] > 0.34 || c[3] > 0.32)
                .count() as f32
                / (hv.len() / 4).max(1) as f32
        };
        let pass = h_leg > 0.10 && h_exp < 0.01 && h_auto < 0.01 && cut_auto > 0.50;
        all_ok &= pass;
        println!(
            "{} bad_fit pan (noise_sigma=3.5, sigma_bg=10.0): legacy={:.2}% explicit={:.2}% auto={:.2}% cut_auto={:.2}% (gate: legacy > 10%, exp/auto < 1.00%, cut_auto > 50%)",
            if pass { "pass" } else { "FAIL" },
            h_leg * 100.0,
            h_exp * 100.0,
            h_auto * 100.0,
            cut_auto * 100.0
        );
        report.insert(
            "bad_fit".into(),
            json!({"legacy_pct": h_leg * 100.0, "explicit_pct": h_exp * 100.0, "auto_pct": h_auto * 100.0, "cut_auto_pct": cut_auto * 100.0, "pass": pass}),
        );
    }

    // 7. Reusable phases + letterbox black_nits
    {
        let (w, h) = (640u32, 384u32);
        let (cw, ch) = (768u32, 512u32);
        let (ox, oy) = (64u32, 64u32);
        let black_nits = 0.015f32;
        let ycc0 = synthetic_ycc(w, h, 0.0, 0.0, 0.0);
        let ycc1 = synthetic_ycc(w, h, 5.0, -2.0, 0.0);
        let c0 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &ycc_planar_to_rgba16f(&ycc0, w, h),
        )?;
        let c1 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &ycc_planar_to_rgba16f(&ycc1, w, h),
        )?;
        let dst = TestImg::create(
            gpu,
            cw,
            ch,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC,
        )?;
        dst.transition(vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL)?;
        let src = source_buffer(gpu, u64::from(w * h) * 16)?;
        let mut r = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            [w, h],
            Some((src.1, u64::from(w * h) * 16)),
            NN_BUDGET,
            RifeOptions {
                hold: true,
                tmu_input: true,
                canvas_only: true,
                internal_scale: 1,
                ..RifeOptions::default()
            },
        )?;
        upload(
            &*owner,
            q,
            f,
            src.1,
            &to_quads(&ycc0, [3, h as usize, w as usize]),
        )?;
        let (g0, s0) = r.push(true);
        r.run(q, f, g0, s0)?;
        r.confirm(g0);
        upload(
            &*owner,
            q,
            f,
            src.1,
            &to_quads(&ycc1, [3, h as usize, w as usize]),
        )?;
        let (g1, _) = r.push(false);
        run_cb(gpu, |cb| {
            unsafe { r.record_detect(g1, cb)? };
            Ok(())
        })?;
        r.confirm(g1);
        run_cb(gpu, |cb| {
            unsafe { r.record_finish_anchor(g1, cb)? };
            Ok(())
        })?;
        let (cfb, cfl) = r.coarse_flow_buffer().ok_or("no coarse_flow_buffer")?;
        let coarse = bytes_f32(&download(&*owner, q, f, cfb, cfl)?);
        let coarse_ok =
            coarse.iter().all(|x| x.is_finite()) && coarse.iter().any(|&x| x.abs() > 1e-3);
        let (fb, fl) = r.buffer("fit").ok_or("no fit")?;
        let (hb, hl) = r.buffer("hold").ok_or("no hold")?;
        let fit_before = download(&*owner, q, f, fb, fl)?;
        let hold_before = download(&*owner, q, f, hb, hl)?;
        for t in [1.0 / 7.0, 3.0 / 7.0, 5.0 / 7.0, 6.0 / 7.0] {
            run_cb(gpu, |cb| {
                unsafe {
                    r.record_instant(g1, cb, t)?;
                    r.record_final_canvas(
                        g1,
                        cb,
                        &RifeCanvasTarget {
                            canvas0: c0.view,
                            canvas1: c1.view,
                            target: dst.view,
                            layout0: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            layout1: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            target_layout: vk::ImageLayout::GENERAL,
                            fp16: true,
                            canvas: [cw, ch],
                            origin: [ox, oy],
                            output: [w, h],
                            black_nits,
                            peak_nits: 1.0,
                            has_b: true,
                        },
                    )?;
                }
                Ok(())
            })?;
        }
        let fit_after = download(&*owner, q, f, fb, fl)?;
        let hold_after = download(&*owner, q, f, hb, hl)?;
        let immutable = fit_before == fit_after && hold_before == hold_after;
        let out_bytes = dst.download(vk::ImageLayout::GENERAL, (cw * ch * 8) as usize)?;
        let out_px = out_bytes.as_chunks::<8>().0;
        let mut lb_err = 0.0f32;
        let mut inside_nz = false;
        for y in 0..ch {
            for x in 0..cw {
                let c = out_px[(y * cw + x) as usize];
                let rv = f16_to_f32(u16::from_le_bytes([c[0], c[1]]));
                let gv = f16_to_f32(u16::from_le_bytes([c[2], c[3]]));
                let bv = f16_to_f32(u16::from_le_bytes([c[4], c[5]]));
                if x < ox || y < oy || x >= ox + w || y >= oy + h {
                    lb_err = lb_err
                        .max((rv - black_nits).abs())
                        .max((gv - black_nits).abs())
                        .max((bv - black_nits).abs());
                } else if rv > 0.05 || gv > 0.05 || bv > 0.05 {
                    inside_nz = true;
                }
            }
        }
        // Linear scale-invariance check: 203.0 nits vs 1.0 nits
        let scale_nits = 203.0f32;
        let scale_rgba16f = |raw: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(raw.len());
            for px in raw.as_chunks::<8>().0 {
                for ch in 0..3 {
                    let v = f16_to_f32(u16::from_le_bytes([px[ch * 2], px[ch * 2 + 1]]));
                    out.extend_from_slice(&f32_to_f16(v * scale_nits).to_le_bytes());
                }
                out.extend_from_slice(&px[6..8]);
            }
            out
        };
        let c0_raw = ycc_planar_to_rgba16f(&ycc0, w, h);
        let c1_raw = ycc_planar_to_rgba16f(&ycc1, w, h);
        let c0_203 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &scale_rgba16f(&c0_raw),
        )?;
        let c1_203 = TestImg::create_uploaded(
            gpu,
            w,
            h,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::SAMPLED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            &scale_rgba16f(&c1_raw),
        )?;
        let dst_203 = TestImg::create(
            gpu,
            cw,
            ch,
            vk::Format::R16G16B16A16_SFLOAT,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC,
        )?;
        dst_203.transition(vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL)?;
        run_cb(gpu, |cb| {
            unsafe {
                r.record_final_canvas(
                    g1,
                    cb,
                    &RifeCanvasTarget {
                        canvas0: c0_203.view,
                        canvas1: c1_203.view,
                        target: dst_203.view,
                        layout0: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        layout1: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        target_layout: vk::ImageLayout::GENERAL,
                        fp16: true,
                        canvas: [cw, ch],
                        origin: [ox, oy],
                        output: [w, h],
                        black_nits: black_nits * scale_nits,
                        peak_nits: scale_nits,
                        has_b: true,
                    },
                )?;
            }
            Ok(())
        })?;
        let out_203_bytes = dst_203.download(vk::ImageLayout::GENERAL, (cw * ch * 8) as usize)?;
        let out_203_px = out_203_bytes.as_chunks::<8>().0;
        let mut scale_err = 0.0f32;
        for (a, b) in out_px.iter().zip(out_203_px.iter()) {
            for ch in 0..3 {
                let va = f16_to_f32(u16::from_le_bytes([a[ch * 2], a[ch * 2 + 1]]));
                let vb = f16_to_f32(u16::from_le_bytes([b[ch * 2], b[ch * 2 + 1]])) / scale_nits;
                scale_err = scale_err.max((va - vb).abs());
            }
        }
        let pass = coarse_ok
            && immutable
            && inside_nz
            && lb_err <= 1e-3
            && scale_err <= 2e-3
            && r.counters().pairs == 1;
        all_ok &= pass;
        println!(
            "{} phases+letterbox: coarse_ok={coarse_ok} immutable={immutable} inside_nz={inside_nz} lb_err={lb_err:.6} scale203_err={scale_err:.6} pairs={}",
            if pass { "pass" } else { "FAIL" },
            r.counters().pairs
        );
        report.insert(
            "phases".into(),
            json!({"coarse_ok": coarse_ok, "immutable": immutable, "inside_nz": inside_nz, "lb_err": lb_err, "scale203_err": scale_err, "pairs": r.counters().pairs, "pass": pass}),
        );
    }

    let findings = FINDINGS.load(Ordering::Relaxed);
    if gpu.debug.is_some() {
        println!("validation findings: {findings}");
        all_ok &= findings == 0;
    }
    report.insert("validation_findings".into(), json!(findings));
    report.insert("all_pass".into(), json!(all_ok));
    if let Ok(path) = option(args, "--report") {
        std::fs::write(path, serde_json::to_string_pretty(&Value::Object(report))?)?;
    }
    println!("{}", if all_ok { "all pass" } else { "FAILED" });
    Ok(i32::from(!all_ok))
}

/// `rife-detect-dump --manifest <rife426.json> --batch <batch.tsv>`: runs `Rife::record_detect`
/// (`extract_s8_flow`) on batches of packed RGB u8 frame pairs grouped by `(w, h)`, reusing the
/// prior frame's `head` features on contiguous pairs. Writes `[iw, ih, gw, gh]` + raw f32 cells.
fn rife_detect_dump(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    use std::collections::BTreeMap;
    let mpath = std::path::PathBuf::from(option(args, "--manifest")?);
    let bpath = std::path::PathBuf::from(option(args, "--batch")?);
    let manifest = std::fs::read(&mpath)?;
    let msha = sha256(&manifest);
    let batch_txt = std::fs::read_to_string(&bpath)?;

    struct Row {
        out: String,
        rgb0: String,
        rgb1: String,
    }
    let mut groups: BTreeMap<(u32, u32), Vec<Row>> = BTreeMap::new();
    for line in batch_txt.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            return Err(format!("bad batch line: {line}").into());
        }
        let w: u32 = cols[1].parse()?;
        let h: u32 = cols[2].parse()?;
        groups.entry((w, h)).or_default().push(Row {
            out: cols[0].to_owned(),
            rgb0: cols[3].to_owned(),
            rgb1: cols[4].to_owned(),
        });
    }

    let rgb_to_ycc_quads = |path: &str, w: u32, h: u32| -> Res<Vec<u8>> {
        let raw = std::fs::read(path)?;
        let n = (w as usize) * (h as usize);
        if raw.len() != n * 3 {
            return Err(format!(
                "rgb size mismatch for {path}: got {} expected {}",
                raw.len(),
                n * 3
            )
            .into());
        }
        let mut out = vec![0u8; n * 16];
        for i in 0..n {
            let r = f32::from(raw[i * 3]) * (1.0 / 255.0);
            let g = f32::from(raw[i * 3 + 1]) * (1.0 / 255.0);
            let b = f32::from(raw[i * 3 + 2]) * (1.0 / 255.0);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let cb = (b - y) * (1.0 / 1.8556);
            let cr = (r - y) * (1.0 / 1.5748);
            let q = [
                (16.0 + 219.0 * y) * (1.0 / 255.0),
                (128.0 + 224.0 * cb) * (1.0 / 255.0),
                (128.0 + 224.0 * cr) * (1.0 / 255.0),
                0.0f32,
            ];
            let dst = &mut out[i * 16..(i + 1) * 16];
            for (c, &v) in q.iter().enumerate() {
                dst[c * 4..(c + 1) * 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        Ok(out)
    };

    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let (q, f) = (gpu.queue, gpu.family);
    let mut total_pairs = 0usize;
    for ((w, h), rows) in groups {
        let src = source_buffer(gpu, u64::from(w * h) * 16)?;
        let mut r = Rife::new_with_options(
            owner.clone(),
            &mpath,
            &msha,
            [w, h],
            Some((src.1, u64::from(w * h) * 16)),
            NN_BUDGET,
            RifeOptions {
                hold: false,
                tmu_input: true,
                canvas_only: true,
                internal_scale: 1,
                ..RifeOptions::default()
            },
        )?;
        let [gw, gh] = r.coarse_flow_size();
        let (cfb, cfl) = r.coarse_flow_buffer().ok_or("no coarse_flow_buffer")?;
        let mut last_rgb1: Option<String> = None;
        for row in rows {
            if last_rgb1.as_deref() != Some(row.rgb0.as_str()) {
                let q0 = rgb_to_ycc_quads(&row.rgb0, w, h)?;
                upload(&*owner, q, f, src.1, &q0)?;
                let (g0, s0) = r.push(true);
                r.run(q, f, g0, s0)?;
                r.confirm(g0);
            }
            let q1 = rgb_to_ycc_quads(&row.rgb1, w, h)?;
            upload(&*owner, q, f, src.1, &q1)?;
            let (g1, _) = r.push(false);
            run_cb(gpu, |cb| {
                unsafe { r.record_detect(g1, cb)? };
                Ok(())
            })?;
            r.confirm(g1);
            last_rgb1 = Some(row.rgb1.clone());
            let raw = download(&*owner, q, f, cfb, cfl)?;
            if let Some(parent) = std::path::Path::new(&row.out).parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut blob = Vec::with_capacity(16 + raw.len());
            blob.extend_from_slice(&w.to_le_bytes());
            blob.extend_from_slice(&h.to_le_bytes());
            blob.extend_from_slice(&gw.to_le_bytes());
            blob.extend_from_slice(&gh.to_le_bytes());
            blob.extend_from_slice(&raw);
            std::fs::write(&row.out, &blob)?;
            total_pairs += 1;
        }
        drop(r);
        drop(src);
        eprintln!("rife-detect-dump: finished {w}x{h} (total={total_pairs})");
    }
    println!("rife-detect-dump: dumped {total_pairs} pairs");
    Ok(0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = (|| -> Res<i32> {
        let command = args
            .first()
            .ok_or("usage: rpv-nn-check ops|model|time ...")?;
        let gpu = open_gpu()?;
        match command.as_str() {
            "ops" => ops(&args, &gpu),
            "model" => model(&args, &gpu),
            "time" => time(&args, &gpu),
            "time-sample" => time_sample(&args, &gpu),
            "bundle" => bundle(&args, &gpu),
            "rife-equal" => rife_equal(&args, &gpu),
            "rife-pair" => rife_pair(&args, &gpu),
            "rife-canvas-check" => rife_canvas_check(&args, &gpu),
            "rife-detect-dump" => rife_detect_dump(&args, &gpu),
            other => Err(format!("unknown command {other}").into()),
        }
    })()
    .unwrap_or_else(|e| {
        eprintln!("error: {e}");
        2
    });
    // Any validation message fails the run, whichever command ran.
    let code = if code == 0 && FINDINGS.load(Ordering::Relaxed) > 0 {
        1
    } else {
        code
    };
    std::process::exit(code);
}

#[cfg(test)]
#[path = "rpv-nn-check/frame_tests.rs"]
mod frame_tests;
