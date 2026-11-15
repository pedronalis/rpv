//! Proof tool of the `rpv-nn` GPU executor. Run only through the main checkout's screen guard:
//!   phase3-screen-guard.py env nice -n 19 <bin> ops --precision fp32 --vectors <dir> --report <json>
//!   rpv-nn-check model <file.rpvnn> --input <f32> --expect <f32> --size <W>x<H>
//!   rpv-nn-check time <file.rpvnn> --size <W>x<H>
//! `RPV_NN_VALIDATE=1` loads the Vulkan validation layer with synchronization validation; any warning or
//! error it reports makes the run exit non-zero.
use ash::vk::{self, TaggedStructure as _};
use rpv_image_vk::production::DeviceOwner;
use rpv_nn::{Error, Model, NN_BUDGET, Plan, Precision, sha256};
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
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    queue: vk::Queue,
    family: u32,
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
    fn check(&self) -> rpv_image_vk::Result<()> {
        Ok(())
    }
}
impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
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
        let device = instance.create_device(
            physical,
            &vk::DeviceCreateInfo::default().queue_create_infos(&[
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(family as u32)
                    .queue_priorities(&[1.0]),
            ]),
            None,
        )?;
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

/// Largest absolute and relative error; the relative one skips values under 1e-3, where the absolute
/// bound of the gate dominates. `Err` carries the first value outside `1e-4 * |want| + 1e-5`.
fn compare(got: &[f32], want: &[f32]) -> (f64, f64, bool) {
    let (mut abs, mut rel, mut ok) = (0.0f64, 0.0f64, got.len() == want.len());
    for (g, w) in got.iter().zip(want) {
        let e = f64::from((g - w).abs());
        // NaN fails the gate.
        ok &= e <= 1e-4 * f64::from(w.abs()) + 1e-5;
        // `f64::max` drops a NaN; keep it so the report shows it.
        abs = if e.is_nan() || abs.is_nan() {
            f64::NAN
        } else {
            abs.max(e)
        };
        if w.abs() >= 1e-3 {
            let r = e / f64::from(w.abs());
            rel = if r.is_nan() || rel.is_nan() {
                f64::NAN
            } else {
                rel.max(r)
            };
        }
    }
    (abs, rel, ok)
}

/// A figure for the JSON report: a NaN is written as the string "NaN" (JSON has no NaN).
fn figure(x: f64) -> Value {
    if x.is_nan() { json!("NaN") } else { json!(x) }
}

fn ops(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    if option(args, "--precision")? != "fp32" {
        return Err("only fp32".into());
    }
    let dir = std::path::PathBuf::from(option(args, "--vectors")?);
    let index: Value = serde_json::from_slice(&std::fs::read(dir.join("index.json"))?)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let mut all_ok = true;
    let mut rows = Vec::new();
    let mut figures = Vec::new();
    let vectors = index["vectors"].as_array().ok_or("index: vectors")?;
    for (n, v) in vectors.iter().enumerate() {
        let name = v["name"].as_str().ok_or("name")?;
        let row = (|| -> Res<(f64, f64, bool)> {
            let bytes = std::fs::read(dir.join(v["model"].as_str().ok_or("model")?))?;
            let model = Model::parse(&bytes, &hex32(v["model_sha256"].as_str().ok_or("sha")?)?)?;
            let shape: Vec<u32> = serde_json::from_value(v["input_shape"].clone())?;
            let mut plan = Plan::new(
                owner.clone(),
                &model,
                [shape[3], shape[2]],
                Precision::Fp32,
                NN_BUDGET,
            )?;
            let out_shape: Vec<u32> = serde_json::from_value(v["output_shape"].clone())?;
            if plan.output_size() != [out_shape[1], out_shape[2], out_shape[3]] {
                return Err(
                    format!("output size {:?} != {out_shape:?}", plan.output_size()).into(),
                );
            }
            let input = floats(&dir.join(v["input"].as_str().ok_or("input")?))?;
            let want = floats(&dir.join(v["output"].as_str().ok_or("output")?))?;
            // Every other vector goes in two submissions at the middle step.
            let got = plan.run_once(gpu.queue, gpu.family, &input, n % 2 == 1)?;
            Ok(compare(&got, &want))
        })();
        let (abs, rel, ok) = row.unwrap_or_else(|e| {
            eprintln!("{name}: {e}");
            (f64::NAN, f64::NAN, false)
        });
        println!(
            "{} {name}: max abs {abs:.3e}, max rel {rel:.3e}",
            if ok { "pass" } else { "FAIL" }
        );
        all_ok &= ok;
        figures.push((abs, rel));
        rows.push(
            json!({"name": name, "split_submission": n % 2 == 1, "max_abs_error": figure(abs),
            "max_rel_error": figure(rel), "pass": ok}),
        );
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

    // Budgets on a network vector: 1 MiB trips the activation check in `Model::plan`; one byte under the real
    // allocation total (the sum of the buffers' `VkMemoryRequirements`) is above every activation total and so
    // trips only the allocation check, which the error's `needed` tells apart.
    let net = vectors
        .iter()
        .find(|v| v["kind"] == "network")
        .ok_or("no network vector")?;
    let bytes = std::fs::read(dir.join(net["model"].as_str().ok_or("model")?))?;
    let model = Model::parse(&bytes, &hex32(net["model_sha256"].as_str().ok_or("sha")?)?)?;
    let budget_refused = matches!(
        Plan::new(
            owner.clone(),
            &model,
            [1920, 1080],
            Precision::Fp32,
            1 << 20
        ),
        Err(Error::TooLarge { .. })
    );
    println!(
        "{} budget of 1 MiB refused",
        if budget_refused { "pass" } else { "FAIL" }
    );
    all_ok &= budget_refused;
    let allocated = Plan::new(
        owner.clone(),
        &model,
        [1920, 1080],
        Precision::Fp32,
        NN_BUDGET,
    )
    .map(|p| p.allocated_bytes());
    let allocation_refused = match &allocated {
        Ok(total) => matches!(
            Plan::new(owner.clone(), &model, [1920, 1080], Precision::Fp32, total - 1),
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

    let self_test = Plan::self_test(owner.clone(), gpu.queue, gpu.family);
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
    let worst = |pick: fn(&(f64, f64)) -> f64| {
        figures.iter().map(pick).fold(0.0, |a: f64, x| {
            if a.is_nan() || x.is_nan() {
                f64::NAN
            } else {
                a.max(x)
            }
        })
    };
    let (worst_abs, worst_rel) = (worst(|f| f.0), worst(|f| f.1));
    std::fs::write(
        option(args, "--report")?,
        serde_json::to_string_pretty(&json!({
            "precision": "fp32",
            "gate": "|got - want| <= 1e-4 * |want| + 1e-5 per value",
            "relative_error_note": "values with |want| < 1e-3 are skipped for the relative figure",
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
    let want = floats(option(args, "--expect")?.as_ref())?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let mut plan = Plan::new(
        owner,
        &Model::parse(&bytes, &sha256(&bytes))?,
        [w, h],
        Precision::Fp32,
        NN_BUDGET,
    )?;
    let got = plan.run_once(gpu.queue, gpu.family, &input, false)?;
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

fn time(args: &[String], gpu: &Arc<Gpu>) -> Res<i32> {
    const WARMUP: usize = 20;
    const RUNS: usize = 100;
    if !gpu.timestamps {
        return Err("the queue has no timestamps".into());
    }
    let bytes = std::fs::read(&args[1])?;
    let [w, h] = size_arg(option(args, "--size")?)?;
    let owner: Arc<dyn DeviceOwner> = gpu.clone();
    let model = Model::parse(&bytes, &sha256(&bytes))?;
    let mut plan = Plan::new(owner, &model, [w, h], Precision::Fp32, NN_BUDGET)?;
    let n = plan.steps();
    // Real-looking input once; later runs reuse whatever the buffers hold.
    let channels = model_input_channels(&bytes);
    let input: Vec<f32> = (0..(channels * w * h) as usize)
        .map(|i| ((i * 2654435761) % 1000) as f32 / 1000.0)
        .collect();
    plan.run_once(gpu.queue, gpu.family, &input, false)?;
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
        plan.record(cb, 0..n, Some((queries, 0)))?;
        d.end_command_buffer(cb)?;
        let mut ticks = vec![0u64; n + 1];
        let mut samples: Vec<Vec<f64>> = Vec::new();
        for run in 0..WARMUP + RUNS {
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
            if run >= WARMUP {
                samples.push(
                    ticks
                        .windows(2)
                        .map(|t| (t[1].wrapping_sub(t[0]) & gpu.tick_mask) as f64 * gpu.ms_per_tick)
                        .collect(),
                );
            }
        }
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        d.destroy_query_pool(queries, None);

        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let total = median(samples.iter().map(|s| s.iter().sum()).collect());
        let mut per_step: Vec<(usize, f64)> = (0..n)
            .map(|i| (i, median(samples.iter().map(|s| s[i]).collect())))
            .collect();
        per_step.sort_by(|a, b| b.1.total_cmp(&a.1));
        let labels = step_labels(&bytes);
        println!(
            "{w}x{h}: median {total:.3} ms per frame over {RUNS} runs ({n} steps, {} MiB allocated)",
            plan.allocated_bytes() >> 20
        );
        for (i, ms) in per_step.iter().take(3) {
            println!(
                "  step {i} ({}): {ms:.3} ms",
                labels.get(*i).map_or("?", String::as_str)
            );
        }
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
