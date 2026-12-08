## Summary

Describe the problem solved or improvement introduced.

## Checklist

- [ ] Tests pass locally (`cargo test --locked -p rpv-text -p rpv-setup -p rpv --lib`) without new warnings.
- [ ] If touching packaging, release metadata, or `site/`, `python3 scripts/check-release-metadata.py` passes.
- [ ] Any UI text changes update all four languages (`pt`, `en`, `zh`, `ja`).
- [ ] All code, WGSL shaders, and model weights are original / in-house (no third-party restoration code, shaders, models, or FFmpeg linkage added).
- [ ] I agree with the contribution grant in [CONTRIBUTING.md](../CONTRIBUTING.md).
