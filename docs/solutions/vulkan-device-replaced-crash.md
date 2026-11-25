# A replaced Vulkan device must be gone before the new one draws

Symptom: after a panel setting that rebuilds the GPU (contour upscale, image quality, deband, network), the
player died ~12 s later with SIGSEGV at address 0 inside libnvidia-glcore, under `vkAcquireNextImageKHR` or
`vkQueuePresentKHR`.

Cause: something outside `Gpu` (the motion engine in `interp.rs`) still held the old
`Arc<DeviceContext>`. Its `Drop` destroys the device and the VkInstance; on NVIDIA that late instance
teardown breaks the window-system state the new swapchain uses.

Rule: before `self.gpu = None` in a rebuild, release every holder of the old context (`close_media`,
`interp.release()`). A new holder of `DeviceContext` must be released there too.

Repro: `target/dobro/merged/repro-edge.py` in the isolated Hyprland (clicks the contour row 6 times).
