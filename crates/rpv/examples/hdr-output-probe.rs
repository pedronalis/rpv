//! Read-only Wayland output descriptions. Never requests a wl_surface or uses Vulkan.
#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let observer = rpv::hdr_wayland::Observer::start();
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(2) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let snapshot = observer.snapshot();
    let report = serde_json::json!({"schema":1,"route":"read-only-wayland-output-descriptions","connected":snapshot.connected,"color_management":snapshot.color_management,"surface_created":false,"vulkan_used":false,"physical_hdr_verified":false,"outputs":snapshot.outputs.iter().map(|v|serde_json::json!({"id":v.key.id,"revision":v.key.revision,"ready":v.ready,"primaries":v.primaries,"transfer":v.transfer,"peak_nits":v.peak_nits})).collect::<Vec<_>>()});
    use std::io::Write;
    let path = std::env::args_os()
        .nth(1)
        .ok_or("new report path required")?;
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?
        .write_all(serde_json::to_string_pretty(&report)?.as_bytes())?;
    println!(
        "output query: connected={} protocol={} descriptions={}; HDR surface unverified",
        snapshot.connected,
        snapshot.color_management,
        snapshot.outputs.len()
    );
    Ok(())
}
#[cfg(not(unix))]
fn main() {
    eprintln!("Wayland output query is unavailable on this platform");
}
