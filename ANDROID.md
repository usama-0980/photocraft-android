# PhotoCraft for Android

This fork integrates [`storytold/photocraft`](https://github.com/storytold/photocraft) (`v0.23.1`) with the Android runtime, Storage Access Framework (SAF), and build tooling from [`MostafaXS1/artcraft-android`](https://github.com/MostafaXS1/artcraft-android), tailored specifically for phones, foldables, and stylus tablets.

## Android Optimizations

- **Multi-touch & Stylus Input (`vendor/winit`, `crates/tablet`, `apps/photocraft-android`)**
  - Simultaneous two-finger pinch-to-zoom, pan, and canvas twist rotation (`ROTATE_DEADZONE_RAD = 0.12`).
  - Two-finger tap to **Undo** and three-finger tap to **Redo**.
  - Full S-Pen / USI stylus telemetry (`Pressure`, `Tilt`, `Orientation`, `Distance`), barrel button detection, eraser support, and 500 ms palm rejection while sketching.
- **Mobile-Adaptive UI (`crates/ui-egui`)**
  - Auto-applied compact mobile workspace (`mobile_workspace()`) with iconic collapsible dock panels and comfortable touch targets (`32x32` interactive size, expanded button padding).
  - Mobile top-bar quick actions (`Undo`, `Redo`, `Panels` hide/show toggle) plus touch modifier toggles (`⇧`, `⌃`, `⌥`) that automatically hide when a hardware keyboard is attached.
- **Memory & GPU Budgets (`crates/engine-core`, `crates/raster`, `crates/ui-egui`)**
  - Reads Android `/proc/meminfo` directly instead of failing closed on unreadable Android cgroups.
  - Android GPU canvas limits (`F16_BUDGET_PX = 24M`, `128 MiB` floor budget, `8192` texture / `256 MiB` buffer clamp) plus Adreno Vulkan swapchain latency & `VK_ANDROID_external_memory_android_hardware_buffer` patches.
  - Dedicated `[profile.android-release]` with thin LTO and size optimization for cold format crates.
- **Native Android Integration (`apps/photocraft-android`)**
  - Android Storage Access Framework (`content://` open/save/export), intent filters (`ACTION_VIEW` / `ACTION_SEND`), soft keyboard IME bridge (`ArtCraftIme`), and single-prompt storage permission handling.

## Building an APK

Requirements: Android NDK 27+, Java 21, Rust toolchain (`aarch64-linux-android`), `cargo-ndk`, Python 3 + `pillow`.

```bash
bash android/build.sh release
```

The signed APK is written to `output/photocraft-android-<version>.apk`.

## GitHub Actions CI

Every push to `main` or `v*` tag runs [`.github/workflows/build-android.yml`](.github/workflows/build-android.yml):
1. Runs host unit tests and Clippy checks on the Android-adapted crates.
2. Builds `arm64-v8a` native libraries and packages the signed APK as a downloadable workflow artifact (`photocraft-android-arm64-apk`).
