//! Deterministic mutation fuzzing for the rasterizer.
//!
//! The seed is fixed and printed. The normal test runs for a few seconds; the 600-second run is
//! `RPV_FUZZ_SECS=600 cargo test -p rpv-assrender --test fuzz_raster -- --nocapture`. Every
//! iteration parses a mutated ASS script, builds a renderer and renders random instants, then
//! checks the per-frame memory and time ceilings.

use rpv_ass::parse_script;
use rpv_assrender::{FontSelector, Renderer};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

const SEED: u64 = 0x043a_55f0_1234_abcd;
const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;
const MAX_FRAME_MS: f64 = 10_000.0;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

const HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\nWrapStyle: 0\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,40,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

const FRAGMENTS: &[&str] = &[
    "hello world",
    r"{\an8}top",
    r"{\pos(10,10)}pos",
    r"{\move(0,0,300,200,0,1000)}move",
    r"{\kf100}ka{\k20}ra{\ko30}o{\kt50}ke",
    r"{\frz90\org(100,100)}rot",
    r"{\frx30\fry40\fscx200\fscy80}3d",
    r"{\fax0.5\fay-0.3}shear",
    r"{\bord8\shad6\blur5\be3}edges",
    r"{\clip(10,10,200,100)}clip",
    r"{\iclip(10,10,200,100)}iclip",
    r"{\clip(m 0 0 l 300 0 300 200 0 200)}vclip",
    r"{\p1}m 0 0 l 200 0 200 100 0 100{\p0}",
    r"{\p2}b 0 0 100 50 200 0 150 100",
    r"{\pbo30}m 0 0 l 100 0 100 50",
    r"{\fad(100,900)\fade(0,500,0,255,255,0)}fade",
    r"{\t(0,1000,\fs80\t(500,2000,\frz360))}anim",
    r"{\b1\i1\fs60\fsp10\1c&H00FF00&}styled",
    "line1\\Nline2\\nline3\\hword",
    "日本語の字幕とمرحبا and Ω",
];

const EFFECTS: &[&str] = &[
    "",
    "Banner;0;0;0",
    "Banner;10;1;50",
    "Scroll up;200;10;0",
    "Scroll down;10;200;5",
];

fn main_script(text: &str, effect: &str) -> String {
    format!("{HEADER}Dialogue: 0,0:00:00.00,0:00:10.00,Default,,0,0,0,{effect},{text}")
}

fn mutate(rng: &mut Rng, base: &str) -> String {
    let mut bytes = base.as_bytes().to_vec();
    // Random ASCII mutations keep the input valid UTF-8.
    for _ in 0..rng.below(32) + 1 {
        if bytes.is_empty() {
            break;
        }
        let at = rng.below(bytes.len());
        let choice = rng.below(6);
        bytes[at] = match choice {
            0 => b'\\',
            1 => b'{',
            2 => b'}',
            3 => b'0' + (rng.below(10) as u8),
            4 => b' ',
            _ => b'm',
        };
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    let extra = rng.below(4);
    for _ in 0..extra {
        let fragment = FRAGMENTS[rng.below(FRAGMENTS.len())];
        text.push_str(fragment);
    }
    text
}

#[test]
fn mutated_scripts_render_within_memory_and_time_limits() {
    let seconds: u64 = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.ass");
    let sample = fs::read_to_string(base).unwrap_or_default();
    let mut rng = Rng(SEED);
    let started = Instant::now();
    let mut iterations = 0u64;
    let mut max_ms = 0.0f64;
    let mut max_bytes = 0usize;
    while started.elapsed() < Duration::from_secs(seconds) {
        let text = if !sample.is_empty() && rng.below(2) == 0 {
            mutate(&mut rng, &sample)
        } else {
            let fragment = FRAGMENTS[rng.below(FRAGMENTS.len())];
            let effect = EFFECTS[rng.below(EFFECTS.len())];
            mutate(&mut rng, &main_script(fragment, effect))
        };
        let script = parse_script(&text);
        let mut renderer = Renderer::new(&script, FontSelector::new(&[], &script.fonts));
        let width = 64 + rng.below(1856) as u32;
        let height = 64 + rng.below(1016) as u32;
        renderer.set_frame_size(width.max(64), height.max(64), width, height);
        for _ in 0..4 {
            let time = rng.below(12_000) as i64;
            let frame_started = Instant::now();
            let frame = renderer.render(time);
            let elapsed = frame_started.elapsed().as_secs_f64() * 1000.0;
            let bytes: usize = frame
                .images
                .iter()
                .map(|image| image.stride as usize * image.h as usize)
                .sum();
            max_ms = max_ms.max(elapsed);
            max_bytes = max_bytes.max(bytes);
            assert!(
                elapsed <= MAX_FRAME_MS,
                "frame at {time} ms took {elapsed:.1} ms (seed {SEED})"
            );
            assert!(
                bytes <= MAX_FRAME_BYTES,
                "frame at {time} ms used {bytes} bytes (seed {SEED})"
            );
        }
        iterations += 1;
    }
    eprintln!(
        "fuzz: seed {SEED:#x}, {iterations} scripts, worst {max_ms:.1} ms/frame, max {max_bytes} bytes/frame, {seconds}s"
    );
}
