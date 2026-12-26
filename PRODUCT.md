# Valkyr — Product Context

## Purpose
Valkyr is a lightweight (~4 MB) native Windows Android emulator frontend built in Rust, powered by **Google's official Android Emulator (`WHPX` + `Vulkan 1.4`)** with zero Electron, zero ads, and zero telemetry. It lets Windows users create, download, configure, root (Magisk), debloat, keymap, clean up storage for, and launch official Android 11–16 (Google Play or Clean `google_apis` + ARM64) instances in one native desktop window.

## Surface Mode
**Operate** — users open Valkyr to launch, tune, root, update, or keymap Android instances quickly and reliably. Clarity, immediate status visibility, familiar desktop controls, and zero-friction recovery always outrank decorative styling.

## Platform
`windows-native` (Rust `eframe` / `egui` + Win32 DWM dark chrome + Direct3D 11 / Vulkan).

## Users
1. **PC Mobile Gamer (High-FPS Player)** — wants 120–240 FPS Vulkan rendering, ROG/S24U device spoofing, 1-click Gaming Debloat, and fast WASD/mouse-look/skill-shot keymap editing without bloatware or ad launchers.
2. **Android Power User / Tinkerer** — switches across Android 11–16 (including 32-bit ARM on Android 11–13), runs 1-click Magisk root/unroot, drops `.apk` files directly onto the window, inspects ADB/emulator logs when needed, and expects resumable downloads and seamless in-place updates.

## Primary Actions
- **Instances**: Select Android 11–16 → Download (auto-resuming) or Launch Android → tune compute/display/input settings → run Gaming Debloat, Portrait/Landscape rotation, or 1-click Magisk Root.
- **Keymap Studio**: Visually position WASD, Mouse-Look, and tap/skill-shot bindings on a 16:9 touch canvas, rebind keys inline, and hot-reload live.
- **Hardware & Engine**: Verify WHPX, XApic, GPU/Vulkan 1.4, Google Android Emulator runtime, and ADB status.
- **About & Updates**: Inspect installed version, check GitHub Releases automatically or on demand, read release notes, and self-update cleanly.

## Brand Commitments
- Single-binary speed, zero telemetry, zero ads, zero surprise console windows.
- Honest hardware telemetry (real DXGI GPU, Vulkan version, WHPX/XApic probes, real MiB/s transfer speeds).
- Reversible actions wherever possible (1-click Unroot, reversible Gaming Debloat, resumable `.part` downloads).
