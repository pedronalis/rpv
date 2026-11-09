//! Guarded, read-only report of physical memory heaps/types.
use rpv_image_vk::{Context, Permit, production::DeviceOwner};
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = Context::new(Permit::from_env()?)?;
    ctx.check()?;
    let memory = ctx.memory();
    let types=memory.memory_types[..memory.memory_type_count as usize].iter().enumerate().map(|(index,t)|serde_json::json!({"index":index,"heap":t.heap_index,"flags":format!("{:?}",t.property_flags),"flags_raw":t.property_flags.as_raw()})).collect::<Vec<_>>();
    let heaps=memory.memory_heaps[..memory.memory_heap_count as usize].iter().enumerate().map(|(index,h)|serde_json::json!({"index":index,"bytes":h.size,"flags":format!("{:?}",h.flags)})).collect::<Vec<_>>();
    ctx.check()?;
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(
            std::env::args_os()
                .nth(1)
                .ok_or("new report path required")?,
        )?
        .write_all(
            serde_json::to_string_pretty(
                &serde_json::json!({"heaps":heaps,"types":types,"device":ctx.capabilities()?}),
            )?
            .as_bytes(),
        )?;
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("memory probe: {error}");
        std::process::exit(1);
    }
}
