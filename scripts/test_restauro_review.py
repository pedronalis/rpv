#!/usr/bin/env python3
"""Behavioral regressions for the restoration review, with the normal guardians."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
MAIN = Path('/home/pedro/dev/active/rpv')


def cpu(*command):
    key = hashlib.sha256(os.fsencode(ROOT.resolve())).hexdigest()[:16]
    environment = dict(os.environ, CARGO_TARGET_DIR=str(ROOT / 'target/cpu-proof-builds' / key))
    return subprocess.run(
        [sys.executable, 'scripts/cpu-proof-guard.py', '--heavy', '--', *command],
        cwd=ROOT,
        env=environment,
    ).returncode


def seek():
    # Compile the renderer's actual host-side block against real Key/State/Ramp.
    # This isolates the seek calculation from WSI, fences and window creation.
    source = (ROOT / 'crates/rpv/src/gpu_quality.rs').read_text()
    start = source.index('        let source_ns = self', source.index('fn draw_quality('))
    end = source.index('        let replace = self', start)
    block = source[start:end]
    harness = r'''
use rpv::{image_quality::{self, Key}, playback::Frame};
use rpv_image::restore::{grain, level::{Codec, Quantizer, State}};
use rpv_core::{ColorInfo, PixelFormat, VideoFrame, VideoFrameParts};
use std::collections::BTreeMap;
struct Quality { last_source_ns: Option<i64> }
struct Gpu {
    metadata: BTreeMap<u64, (i64,)>, present_id: u64, quality: Option<Quality>,
    video_pts: Option<i64>, quality_options: image_quality::Options,
    quality_grain_model: Option<grain::Model>, quality_grain_ramp: grain::Ramp,
    quality_grain_level: State,
}
impl Gpu {
    fn apply(&mut self, key: &mut Key) {
BLOCK
    }
}
fn main() {
    let mut model = grain::empty();
    model.num_y_points = 2;
    model.point_y_value[..2].copy_from_slice(&[0, 255]);
    model.point_y_scaling[..2].copy_from_slice(&[24, 24]);
    let mut gpu = Gpu {
        metadata: BTreeMap::new(), present_id: 0,
        quality: Some(Quality { last_source_ns: None }), video_pts: None,
        quality_options: image_quality::Options { grain: true, ..Default::default() },
        quality_grain_model: Some(model), quality_grain_ramp: Default::default(),
        quality_grain_level: Default::default(),
    };
    let frame = Frame::Cpu(VideoFrame::new(VideoFrameParts {
        pts: 0, width: 16, height: 16, format: PixelFormat::Yuv420p,
        color: ColorInfo { matrix: 1, primaries: 1, transfer: 1, full_range: false },
        planes: vec![],
    }));
    let mut key = image_quality::request_with(&frame, [16, 16], 0, gpu.quality_options).unwrap();
    for picture in 1..=50 {
        key.picture = picture;
        key.metadata.quantizer = Some(Quantizer::h26x(Codec::Hevc, 40));
        let now = picture as i64 * 41_667;
        gpu.metadata.insert(1, (now,));
        gpu.apply(&mut key);
        gpu.quality.as_mut().unwrap().last_source_ns = Some(now * 1000);
        gpu.video_pts = Some(now);
    }
    assert!(!key.grain.is_empty(), "fixture must have completed its grain ramp");
    // A normal next frame must retain the EMA, while a seek must reset it.
    key.picture += 1;
    key.metadata.quantizer = Some(Quantizer::h26x(Codec::Hevc, 23));
    gpu.metadata.insert(1, (2_125_017,));
    gpu.apply(&mut key);
    assert!(!key.grain.is_empty(), "continuous playback lost smoothing");
    gpu.quality.as_mut().unwrap().last_source_ns = Some(2_125_017_000);
    key.picture += 1;
    gpu.video_pts = None;
    gpu.metadata.insert(1, (12_125_017,));
    gpu.apply(&mut key);
    assert_eq!(gpu.quality_grain_level.strength(), 0.0, "seek retained the previous compression EMA");
    assert!(key.grain.is_empty(), "seek synthesized grain for a preserved QP23 frame");
    println!("seek: continuous EMA preserved; seek resets compression and residual grain");
}
'''.replace('BLOCK', block)
    examples = ROOT / 'crates/rpv/examples'
    examples.mkdir(exist_ok=True)
    with tempfile.NamedTemporaryFile(prefix='review_seek_', suffix='.rs', dir=examples) as example:
        Path(example.name).write_text(harness)
        return cpu('cargo', 'run', '--release', '-p', 'rpv', '--example', Path(example.name).stem)


def deband():
    result = cpu('cargo', 'build', '--release', '-p', 'rpv-image-vk', '--bin', 'rpv-image-production-check')
    if result:
        return result
    key = hashlib.sha256(os.fsencode(ROOT.resolve())).hexdigest()[:16]
    target = ROOT / 'target/cpu-proof-builds' / key
    binary = target / 'release/rpv-image-production-check'
    with tempfile.TemporaryDirectory(prefix='review-deband-') as folder:
        report = Path(folder) / 'result.json'
        result = subprocess.run([
            sys.executable, str(MAIN / 'scripts/phase7-offscreen-guard.py'), '--',
            str(binary), 'deband', str(report),
        ], cwd=ROOT)
        if result.returncode:
            return result.returncode
        data = json.loads(report.read_text())
        assert data['different'] == 0, data
        assert len(data['cases']) == 3, data
        print('deband: all three real production comparisons passed')
    return 0


if __name__ == '__main__':
    raise SystemExit({'seek': seek, 'deband': deband}[sys.argv[1]]())
