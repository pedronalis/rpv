//! Reproducible anime-or-film measure of files (the real background scan, without a window, GPU
//! or personal cache): one JSON line per file with the verdict, the per-keyframe measures and
//! the scan time.
use std::{env, path::Path, sync::atomic::AtomicBool};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() < 2 {
        return Err("usage: content-measure INPUT...".into());
    }
    for a in &args[1..] {
        let line = match rpv::grain_scan::scan(Path::new(a), &AtomicBool::new(false)) {
            Ok(r) => serde_json::json!({
                "file": a,
                "content": format!("{:?}", r.content),
                "seconds": r.elapsed.as_secs_f64(),
                "frames": r.content_frames.iter().map(|f| [f.line, f.mid]).collect::<Vec<_>>(),
            }),
            Err(e) => serde_json::json!({"file": a, "error": e}),
        };
        println!("{line}");
    }
    Ok(())
}
