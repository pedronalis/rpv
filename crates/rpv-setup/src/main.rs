//! rpv's own installer: the approved window, drawn by the program, over the Inno setup it carries
//! and runs silently. `--frames <dir> [--scale s]` writes the mock's still states, on any system.

#![cfg_attr(windows, windows_subsystem = "windows")]

// The frame dump uses only part of what the window needs.
#[cfg_attr(not(windows), allow(dead_code))]
mod conf;
mod paint;
#[cfg_attr(not(windows), allow(dead_code))]
mod scene;
mod text;
#[cfg(windows)]
mod win;

use paint::Painter;
use scene::{Lang, Scene, State};
use std::path::Path;
use std::time::Instant;
use text::Fonts;

/// The stills the mock was approved with: name, state, language, progress, default player, menu.
const STILLS: [(&str, State, Lang, f32, bool, bool); 11] = [
    ("rpv-welcome", State::Welcome, Lang::Pt, 0.0, true, false),
    ("rpv-menu", State::Welcome, Lang::Pt, 0.0, true, true),
    ("rpv-en", State::Welcome, Lang::En, 0.0, true, false),
    ("rpv-ja", State::Welcome, Lang::Ja, 0.0, true, false),
    ("rpv-zh", State::Welcome, Lang::Zh, 0.0, true, false),
    ("rpv-off", State::Welcome, Lang::Pt, 0.0, false, false),
    (
        "rpv-installing",
        State::Installing,
        Lang::Pt,
        0.55,
        true,
        false,
    ),
    ("rpv-done", State::Done, Lang::Pt, 1.0, true, false),
    ("rpv-done-ja", State::Done, Lang::Ja, 1.0, true, false),
    ("rpv-error", State::Error, Lang::Pt, 0.0, true, false),
    ("rpv-error-ja", State::Error, Lang::Ja, 0.0, true, false),
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--frames") {
        let Some(dir) = args.get(i + 1) else {
            eprintln!("usage: rpv-setup --frames <dir> [--scale s]");
            std::process::exit(2);
        };
        let scale = args
            .iter()
            .position(|a| a == "--scale")
            .and_then(|j| args.get(j + 1)?.parse::<f32>().ok())
            .filter(|s| (0.5..=4.0).contains(s))
            .unwrap_or(2.0);
        if let Err(e) = frames(Path::new(dir), scale) {
            eprintln!("rpv-setup: {e}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(windows)]
    {
        let mut update = win::UpdateMode::default();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--update" => update.enabled = true,
                "--wait-pid" => {
                    update.enabled = true;
                    if let Some(pid) = args.get(i + 1).and_then(|s| s.parse::<u32>().ok()) {
                        update.wait_pid = Some(pid);
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        win::run(update);
    }
    #[cfg(not(windows))]
    {
        eprintln!("usage: rpv-setup --frames <dir> [--scale s]");
        std::process::exit(2);
    }
}

/// Each still as the mock's frozen view draws it: 5 s into its state, 0.9 s after the page opened.
fn frames(dir: &Path, scale: f32) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut fonts = Fonts::new();
    let mut painter = Painter::new(scale);
    let mut out = vec![0u8; painter.width * painter.height * 4];
    for (name, state, lang, progress, as_default, menu) in STILLS {
        let mut scene = Scene::new(lang, 0.0);
        (scene.state, scene.progress, scene.target) = (state, progress, progress);
        (scene.as_default, scene.menu_open) = (as_default, menu);
        let mut now = 0.0;
        let mut frame = None;
        while now <= 0.9 {
            scene.since = now - 5.0;
            frame = Some(scene.frame(now, &mut fonts, scale));
            now += 1.0 / 60.0;
        }
        let frame = frame.expect("at least one frame");
        // Where a test can click, CSS px.
        for (r, hit) in &frame.hits {
            println!(
                "{name} hit {hit:?} at {:.0},{:.0}",
                r[0] + r[2] / 2.0,
                r[1] + r[3] / 2.0
            );
        }
        let first = Instant::now();
        painter.render(&frame.ops, &fonts, frame.opacity, &mut out);
        let first = first.elapsed();
        write_pam(
            &dir.join(format!("{name}.pam")),
            painter.width,
            painter.height,
            &out,
        )?;
        let mut times = Vec::new();
        for _ in 0..15 {
            let start = Instant::now();
            let frame = scene.frame(now, &mut fonts, scale);
            painter.render(&frame.ops, &fonts, frame.opacity, &mut out);
            times.push(start.elapsed());
            now += 1.0 / 60.0;
        }
        times.sort();
        println!(
            "{name}: first {:.1} ms, median {:.1} ms, worst {:.1} ms",
            first.as_secs_f64() * 1e3,
            times[times.len() / 2].as_secs_f64() * 1e3,
            times[times.len() - 1].as_secs_f64() * 1e3,
        );
    }
    Ok(())
}

/// Premultiplied BGRA to a straight-alpha RGBA PAM.
fn write_pam(path: &Path, width: usize, height: usize, bgra: &[u8]) -> std::io::Result<()> {
    let mut data = format!(
        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    )
    .into_bytes();
    data.reserve(bgra.len());
    for p in bgra.as_chunks::<4>().0 {
        let a = p[3];
        let un = |v: u8| {
            if a == 0 {
                0
            } else {
                ((u32::from(v) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
            }
        };
        data.extend_from_slice(&[un(p[2]), un(p[1]), un(p[0]), a]);
    }
    std::fs::write(path, data)
}
