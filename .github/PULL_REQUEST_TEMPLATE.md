## Summary

Describe the problem solved or improvement introduced.

## Checklist

- [ ] Clean-clone tests pass locally (`cargo test --locked -p rpv-test-data -p rpv-text -p rpv-setup`, plus the self-contained `rpv` subset in `.github/workflows/ci.yml`), without new warnings.
- [ ] If touching media/playback/demux/decoder code, `cargo run --locked -p rpv-test-data` and `cargo test --locked -p rpv-text -p rpv-setup -p rpv --lib` pass locally.
- [ ] If touching packaging, release metadata, or `site/`, `python3 scripts/check-release-metadata.py` passes.
- [ ] Any UI text changes update all four languages (`pt`, `en`, `zh`, `ja`).
- [ ] All code, WGSL shaders, and model weights are original / in-house (no third-party restoration code, shaders, models, or FFmpeg linkage added).
- [ ] I agree with the contribution grant in [CONTRIBUTING.md](../CONTRIBUTING.md).
