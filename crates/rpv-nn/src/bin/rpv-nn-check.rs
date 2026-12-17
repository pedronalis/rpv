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
    CamFlow, Error, Model, NN_BUDGET, Plan, Precision, Rife, SampleProbe, download, sha256, upload,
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

/// `rife-pair --manifest <json> --input0 <f32> --input1 <f32> --size WxH [--dump <f32>] [--dump-maps <f32>]
/// [--report <json>] [--runs W:R]`: pushes the two restored pictures (`(3, h, w)` floats) into one runner, runs
/// the pair, writes the invented picture (`(3, h, w)` floats), with `--dump-maps` the fit and hold passes'
/// outputs (`(16, ph / 8, pw / 8)` then `(2, ph / 32, pw / 32)` floats) and, with `--report`, the per-step medians of `W` warm-up and `R`
/// measured runs of every step (cache in use: one colour pass and one head per pair).
/// `RPV_RIFE_HOLD=0` in the environment runs it without the hold pass (the hold map is then written as zeros).
fn rife_pair(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let manifest = std::path::PathBuf::from(option(args, "--manifest")?);
    let [w, h] = size_arg(option(args, "--size")?)?;
    let bytes = std::fs::read(&manifest)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let (q, f) = (gpu.queue, gpu.family);
    let fused = args.iter().any(|a| a == "--fused");
    let src = if fused {
        None
    } else {
        Some(source_buffer(gpu, u64::from(w * h) * 16)?)
    };
    let mut r = if fused {
        Rife::new_with_options(
            owner.clone(),
            &manifest,
            &sha256(&bytes),
            [w, h],
            None,
            NN_BUDGET,
            rpv_nn::RifeOptions {
                hold: std::env::var_os("RPV_RIFE_HOLD").as_deref()
                    != Some(std::ffi::OsStr::new("0")),
                keep_block4_feat: false,
                fused_frame_in: true,
                fused_frame_out: true,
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
    let shape = [3, h as usize, w as usize];
    if !r.hold()
        && let Some((buffer, len)) = r.buffer("hold")
    {
        let ones: Vec<u8> = std::iter::repeat_n(1f32.to_le_bytes(), len as usize / 4)
            .flatten()
            .collect();
        upload(&*owner, q, f, buffer, &ones)?;
    }
    if let Some(src_buf) = src.as_ref() {
        for (i, input) in ["--input0", "--input1"].iter().enumerate() {
            let picture = floats(std::path::Path::new(option(args, input)?))?;
            if picture.len() != 3 * (w * h) as usize {
                return Err(format!("{input}: {} floats, not 3 x {h} x {w}", picture.len()).into());
            }
            upload(&*owner, q, f, src_buf.1, &to_quads(&picture, shape))?;
            let (g, steps) = r.push(i == 0);
            r.run(q, f, g, steps)?;
        }
    } else {
        let _ = r.push(true);
    }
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
        let (pw, ph) = (w.div_ceil(64) as usize * 64, h.div_ceil(64) as usize * 64);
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
        let report = json!({
            "device": gpu.name,
            "size": [w, h],
            "warmup": warmup,
            "runs": runs,
            "counters": format!("{:?}", r.counters()),
            "total_ms": ms.iter().sum::<f64>(),
            "steps": names.iter().zip(&ms).map(|(n, m)| json!({"name": n, "ms": m})).collect::<Vec<_>>(),
        });
        std::fs::write(path, serde_json::to_string_pretty(&report)?)?;
        println!(
            "{} steps, {:.3} ms per pair",
            ms.len(),
            ms.iter().sum::<f64>()
        );
    }
    println!("counters {:?}", r.counters());
    Ok(0)
}

/// `camflow-equal --bundle <dir> --vectors <dir> [--precision int8|fp32]`: verifies GPU `CamFlow`
/// outputs (`flow_half`, `m_logit`, `r_logit`) against the deterministic Python reference vectors.
fn camflow_equal(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let bdir = std::path::PathBuf::from(option(args, "--bundle")?);
    let vdir = std::path::PathBuf::from(option(args, "--vectors")?);
    let prec_opt = option(args, "--precision").ok().map(|s| match s {
        "fp32" => Ok(Precision::Fp32),
        "int8" => Ok(Precision::Int8),
        _ => Err(format!("invalid --precision {s}")),
    });
    let prec = match prec_opt {
        Some(Ok(p)) => Some(p),
        Some(Err(e)) => return Err(e.into()),
        None => None,
    };
    let index: Value = serde_json::from_slice(&std::fs::read(vdir.join("index.json"))?)?;
    let map = index.as_object().ok_or("vectors index must be an object")?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let (q, f) = (gpu.queue, gpu.family);
    let mut all_ok = true;
    for (cname, meta) in map {
        let w = meta["w"].as_u64().ok_or("missing w")? as u32;
        let h = meta["h"].as_u64().ok_or("missing h")? as u32;
        let has_prev = meta["has_prev"].as_bool().unwrap_or(false);
        let cdir = vdir.join(cname);
        let y0 = floats(&cdir.join("ycc0.f32"))?;
        let y1 = floats(&cdir.join("ycc1.f32"))?;
        let pf = if has_prev {
            Some(floats(&cdir.join("prev_flow.f32"))?)
        } else {
            None
        };
        let want_fl = floats(&cdir.join("flow_half.f32"))?;
        let want_m = floats(&cdir.join("m_logit.f32"))?;
        let want_r = floats(&cdir.join("r_logit.f32"))?;
        let mut runner = CamFlow::from_dir(owner.clone(), &bdir, [w, h], NN_BUDGET, prec)?;
        let out = runner.run_ycc_bufs(q, f, &y0, &y1, pf.as_deref())?;
        let (fl_m, fl_x) = mean_max(&out.flow_half, &want_fl);
        let (m_m, m_x) = mean_max(&out.m_logit, &want_m);
        let (r_m, r_x) = mean_max(&out.r_logit, &want_r);
        let int8_active = out.precision == Precision::Int8;
        let (fl_mean_lim, fl_max_lim, m_mean_lim, r_mean_lim) = if int8_active {
            (0.06, 0.40, 0.05, 0.10)
        } else {
            (0.25, 2.0, 0.25, 0.25)
        };
        let pass = fl_m <= fl_mean_lim
            && m_m <= m_mean_lim
            && r_m <= r_mean_lim
            && fl_x <= fl_max_lim
            && (!int8_active || out.generic_steps == 0);
        all_ok &= pass;
        println!(
            "{cname}\tprec={:?}\tgeneric={}\tflow=({fl_m:.3e},{fl_x:.3e})\tm=({m_m:.3e},{m_x:.3e})\tr=({r_m:.3e},{r_x:.3e})\t{}",
            out.precision,
            out.generic_steps,
            if pass { "pass" } else { "FAIL" }
        );
    }
    let findings = FINDINGS.load(Ordering::Relaxed);
    if gpu.debug.is_some() {
        println!("validation findings: {findings}");
        all_ok &= findings == 0;
    }
    Ok(i32::from(!all_ok))
}

/// `camflow-time [--bundle <dir>] [--size WxH] [--runs W:R]`: hot incremental CamFlow pair timing.
fn camflow_time(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    let [w, h] = match option(args, "--size") {
        Ok(s) => {
            let (ws, hs) = s.split_once('x').ok_or("size must be WxH")?;
            [ws.parse()?, hs.parse()?]
        }
        Err(_) => [1920, 1080],
    };
    let (warmup, runs) = match option(args, "--runs") {
        Ok(_) => runs_arg(args, Precision::Int8)?,
        Err(_) => (50, 200),
    };
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let mut runner = match option(args, "--bundle") {
        Ok(b) => CamFlow::from_dir(owner, &std::path::PathBuf::from(b), [w, h], NN_BUDGET, None)?,
        Err(_) => CamFlow::new(owner, [w, h], NN_BUDGET)?,
    };
    let rep = runner.measure_pair_breakdown(
        gpu.queue,
        gpu.family,
        gpu.tick_mask.count_ones(),
        warmup,
        runs,
    )?;
    println!(
        "CamFlow {w}x{h} (scale={}, prec={:?}, generic={}, allocated={} MiB): hot incremental median={:.3} ms, after 2s idle={:.3} ms ({warmup}:{runs} runs)",
        runner.cam_scale(),
        runner.precision(),
        runner.generic_steps(),
        runner.allocated_bytes() >> 20,
        rep.hot_median_ms,
        rep.after_idle_ms,
    );
    for (name, ms) in &rep.stages {
        println!("  {name:<20} {ms:.3} ms");
    }
    let findings = FINDINGS.load(Ordering::Relaxed);
    if gpu.debug.is_some() {
        println!("validation findings: {findings}");
        if findings != 0 {
            return Ok(1);
        }
    }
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
            "camflow-equal" => camflow_equal(&args, &gpu),
            "camflow-time" => camflow_time(&args, &gpu),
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
