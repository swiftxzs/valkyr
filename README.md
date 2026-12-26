<p align="center">
  <img src="docs/images/valkyr-logo.png" width="112" height="112" alt="Valkyr — Native Windows Android Emulator Frontend" />
</p>

<h1 align="center">Valkyr — Native Windows Android Emulator Frontend</h1>

<p align="center">
  <strong>Lightweight (~4 MB) native Rust Windows frontend for Google's official Android Emulator (WHPX + Hardware Vulkan).</strong><br/>
  Multi-instance Android 11–16 (Google Play + ARM64 or Clean No-Play-Store <code>userdebug</code>), <strong>1-Click Magisk Root / Unroot</strong>, <strong>built-in Auto-Updater &amp; resumable downloads</strong>, 60–240 FPS Vulkan rendering, live Portrait/Landscape rotation, Phone Model Spoofer, 1-click Gaming Debloat, External Keyboard connector, and interactive Keymap Studio.
</p>

<p align="center">
  <a href="https://github.com/swiftxzs/valkyr/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/swiftxzs/valkyr?color=10b981" /></a>
  <a href="https://github.com/swiftxzs/valkyr/releases"><img alt="Total downloads" src="https://img.shields.io/github/downloads/swiftxzs/valkyr/total?color=0f766e" /></a>
  <a href="https://github.com/swiftxzs/valkyr/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/swiftxzs/valkyr/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="#get-started"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-1674ca" /></a>
  <a href="#architecture"><img alt="Rust + Google WHPX/Vulkan" src="https://img.shields.io/badge/Rust-WHPX%20%2B%20Vulkan-087e82" /></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-365469" /></a>
</p>

<p align="center">
  <a href="https://github.com/swiftxzs/valkyr/releases/latest"><strong>Download for Windows</strong></a> &nbsp;·&nbsp;
  <a href="#what-you-can-do">Features</a> &nbsp;·&nbsp;
  <a href="#screenshots">Screenshots</a> &nbsp;·&nbsp;
  <a href="#get-started">Get started</a> &nbsp;·&nbsp;
  <a href="#architecture">Architecture</a> &nbsp;·&nbsp;
  <a href="#documentation">Docs</a>
</p>

<p align="center">
  <img src="docs/images/valkyr-demo.gif" alt="Live animated walkthrough of Valkyr — Native Windows Android Emulator Frontend: Android 11–16 instances, toggleable Console, Keymap Studio (FPS & MOBA), Hardware & Engine diagnostics, and About auto-updater" />
</p>

**Valkyr** is a single-binary (~4 MB) native Rust Windows frontend for Android emulation with **no Electron, no bundled browser, and zero telemetry**. It pairs a fast `egui` launcher and input/rooting toolkit with **Google's official Android Emulator (`WHPX` + `gfxstream` Vulkan 1.4)** running unmodified Android 11–16 Google Play Store + ARM64 (or Clean `google_apis` `userdebug`) images — automatically forcing NVIDIA/discrete High-Performance GPU selection, P-core process priority, stripped idle peripherals, 1024 MB ART heap, and 60/120/165/240 Hz fixed performance mode (plus an optional experimental `--pure-rust` WHPX VMM).

## What you can do

### Feature overview

| Area | Key Capabilities | Highlights |
| --- | --- | --- |
| **Multi-Instance Manager & Storage Cleanup** | Add **1 or more independent Android instances** (`+ New Instance`) across **Android 11–16** in **Google Play + ARM64** or **Clean · No Play Store + ARM64 (`google_apis` `userdebug` with `adb root`)**, each with its own name, isolated AVD storage, CPU/RAM/Resolution/FPS/Input/Phone settings, Launch/Stop/Clone/Delete controls, stall-proof HTTP `Range` auto-resuming downloads, and **1-click Remove Image** to reclaim disk space from unused downloaded Android images. | `Multi-Instance` · `Clean ROM` |
| **1-Click Magisk Root & Spoofer** | Built-in **1-click Magisk (`v31.1`) Root & lossless Unroot** for Android 11–16: automatically downloads official `Magisk.apk`, backs up `ramdisk.img.orig`, patches `ramdisk.img` (preserving Play Store, `libndk_translation`, and AVB `system.img`), installs Magisk Manager, and unlocks **`resetprop`** system-wide spoofing for flagship gaming phones (**ROG Phone 8 Pro**, **S24 Ultra**, **RedMagic 9 Pro**, **OnePlus 12**, **Pixel 8 Pro**). | `Magisk v31.1` · `1-Click Unroot` |
| **Performance, Rotation & Hidden Console** | Tune `2–8` vCPUs, `2–8 GB` RAM, **`720p–4K`** (with auto DPI scaling), **60 / 120 / 165 / 240 FPS**, live **Portrait / Landscape rotation (`F11`)**, and **Quick-Boot (~4s)**. Forces Windows High-Performance discrete GPU + P-core priority + Android Sustained Max Performance + 1-click reversible Gaming Debloat. Launches with **zero popup terminal/CMD window** while streaming emulator logs to a **live toggleable Console drawer** in the footer, grouping launcher &amp; Android windows under one unified taskbar icon. | `Up to 4K · 240 FPS` · `Unified Taskbar Icon` |
| **3-Mode Input, FPS Lock, MOBA & Runner** | Switch live (`F8` or 1-click) between **`Joystick`** (`FPS`, `MOBA`, `Action`, and **`Runner`** flick-swipes for Subway Surfers), **`External KB`** (physical USB/BT hardware keyboard via Linux `EV_KEY`), and **`Manual`**. Includes **True FPS Cursor-Lock + Left-Click Fire (`~`)**, **MOBA Skill-Shot Aiming**, **click-through HUD (`F10`)**, and full **Keymap Studio** rebinding. | `FPS / MOBA / Runner` · `External KB` |
| **Auto-Updater, About & Zero Bloat** | Built-in **GitHub Releases auto-updater** (checks on startup or on demand from the **About** tab, shows app version &amp; release notes, downloads and upgrades per-user MSI or portable `.exe` in-place with zero UAC prompt), `~2.4 MB` WiX 5 `.msi` installer, `windows_subsystem = "windows"` zero-console launch, and zero telemetry. | `Auto-Updater` · `~2.4 MB MSI` |

## Screenshots

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/valkyr-instances.png" alt="Valkyr Android Instances tab" />
      <p align="center"><strong>Instances</strong> — Android 11–16 switcher, 1-click Magisk root, compute &amp; input controls</p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/valkyr-keymaps.png" alt="Valkyr Interactive Keymap Studio tab" />
      <p align="center"><strong>Keymap Studio</strong> — Direct-manipulation 16:9 touch canvas with FPS, MOBA &amp; Runner presets</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/valkyr-hardware.png" alt="Valkyr Hardware & Engine diagnostics tab" />
      <p align="center"><strong>Hardware &amp; Engine</strong> — Live WHPX, XApic, Vulkan 1.4, and ADB diagnostics</p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/valkyr-about.png" alt="Valkyr About & Auto-Updater tab" />
      <p align="center"><strong>About &amp; Updates</strong> — Version info, install path, and built-in GitHub Releases auto-updater</p>
    </td>
  </tr>
</table>

## Get started

### Requirements
- **Windows 11 / Windows 10 x64** with **Windows Hypervisor Platform (WHPX)** enabled (*Turn Windows features on or off → Windows Hypervisor Platform*)
- Vulkan-capable GPU (verified on **NVIDIA GeForce RTX 5070 Laptop GPU · Vulkan 1.4.357**)

### Quick start (Windows Installer or Portable)
1. Download **[`Valkyr-0.5.5.msi`](https://github.com/swiftxzs/valkyr/releases/latest)** (~2.4 MB per-user Windows installer — no UAC needed, adds Start Menu & Desktop shortcuts + `PATH`) or grab the portable [`valkyr.exe`](https://github.com/swiftxzs/valkyr/releases/latest).
2. Open **Valkyr** from the Start Menu or Desktop shortcut (zero console window flash).
3. Click **Install 3D Runtime** (one-time) and **Download** on **Android 14 · Google Play + ARM64** (recommended) or **Android 11 / 12L** (lowest RAM + 32-bit ARM support).
4. Click **Launch Android** — use **Gaming Debloat** for smoother frame pacing, **Root (Magisk)** for 1-click Magisk v31.1 root + Zygisk + `resetprop` spoofing, or click **Console** in the footer to toggle live emulator logs.

### Build from source (EXE + MSI)
```powershell
git clone https://github.com/swiftxzs/valkyr.git
cd valkyr
cargo build --release
.\target\release\valkyr.exe

# Optional: build the WiX 5 Windows .msi installer into dist\Valkyr-<version>.msi
.\installer\build.ps1
```

<details>
<summary><strong>CLI flags, keymapper controls &amp; local storage</strong></summary>

```powershell
# Probe hardware (WHPX, XApic, DXGI GPU, Vulkan, ADB, GPU runtime, installed images)
.\valkyr.exe --probe

# List official Android 11–16 Google Play + ARM64 images
.\valkyr.exe --list-android

# Download or remove Android 14 (Google Play + ARM64, or add --clean for No Play Store + ARM64 userdebug)
.\valkyr.exe --download-android 34
.\valkyr.exe --download-android 34 --clean
.\valkyr.exe --remove-android 34 --clean
.\valkyr.exe --install-gpu-runtime

# Launch Playable Gaming Mode directly (6 vCPUs, 4 GB RAM, 120 FPS, Quick-Boot, WASD + Mouse-Look)
.\valkyr.exe --android 34 --gaming --fps 120
.\valkyr.exe --android 34 --clean --gaming --fps 120

# Optimize & debloat a running Android instance for gaming (reversible with --restore-bloat)
.\valkyr.exe --debloat
.\valkyr.exe --restore-bloat

# 1-click Magisk v31.1 root / lossless unroot for Android 11–16
.\valkyr.exe --root-magisk 34
.\valkyr.exe --unroot 34

# Launch with Phone Model Spoofer + External Hardware Keyboard mode:
.\valkyr.exe --android 34 --gaming --device rog8 --input-mode external

# Cold boot (skip snapshot) or pick keymap preset (fps | moba | action | custom .cfg path)
.\valkyr.exe --android 34 --gaming --cold-boot --keymap moba

# Install an APK directly via ADB
.\valkyr.exe --apk .\game.apk

# Experimental: boot Android 14 on Valkyr's built-in Rust WHPX SMP VMM (ADB on 127.0.0.1:5555)
.\valkyr.exe --android 34 --pure-rust --vcpus 4

# Built-in WHPX + Direct3D 11 DXGI Flip-Model hardware benchmark window
.\valkyr.exe --demo-window
```

**Keymapper Controls** (saved in `%LOCALAPPDATA%\Valkyr\keymaps\`):
| Input | Action |
| --- | --- |
| `W A S D` | Smooth 8-way virtual joystick (finger slot 0) |
| `Hold Right-Click + Move` | 360° FPS camera look with auto-recenter (finger slot 1) |
| `Space`, `Q`, `E`, `R`, `F`, `C`, `1`–`3`, `Tab`, `M` | Dynamic slot-pooled multi-touch hotkeys (slots 2–9) |
| `F8` | Live cycle input mode: **Joystick → External KB → Manual** (releases all active fingers/keys) |
| `~` (Backtick) | Toggle **True FPS Cursor-Lock** (continuous mouse aim + **Left-Click = Fire**, **Right-Click = Aim**, `Esc` unlocks) |
| `F9` | Hot-reload `.cfg` profile live without restarting Android *(Save Profile also reloads live automatically)* |
| `F10` | Toggle transparent click-through **In-Game HUD Overlay** *(leave Off for max Direct Flip FPS)* |
| `F11` | Live rotate running Android between **Portrait** and **Landscape** |

</details>

## Architecture

<details>
<summary><strong>Source layout &amp; module responsibilities</strong></summary>

| File | Responsibility |
| --- | --- |
| `src/launcher.rs` | Native Rust `egui`/`eframe` emulator UI, Android 11–16 Play Store + ARM64 switcher, resumable download progress, direct-manipulation Keymap Studio, About &amp; auto-updater UI, APK installer |
| `src/updater.rs` | Zero-dependency GitHub Releases auto-updater (semver check, release notes, MSI `/passive` &amp; portable `.exe` in-place self-upgrade) |
| `src/overlay.rs` | Transparent click-through Win32 `WS_EX_LAYERED \| WS_EX_TRANSPARENT` per-pixel alpha in-game HUD (`F10` toggle) |
| `src/keymapper.rs` | 125 Hz 10-finger multi-touch + FPS Cursor-Lock (`~`, LMB Fire, RMB Aim) + MOBA directional skill-shot aiming + External Keyboard Connector (`EV_KEY`) + PID-isolated focus |
| `src/magisk.rs` | 1-click official Magisk `v31.1` `ramdisk.img` patcher (online via ADB or offline via WSL), stock `ramdisk.img.orig` backup/Unroot, auto Magisk Manager APK install & `resetprop` spoofing |
| `src/adb.rs` | ADB discovery, APK installer, post-boot performance & `resetprop` hook, and batched 1-click Gaming Debloat & reversible Restore engine |
| `src/images.rs`, `src/android.rs` | Zero-dependency WinHTTP client for official Android 11–16 Google Play + ARM64 images & WHPX `gfxstream` Vulkan runtime, AVD provisioning, Quick-Boot & VSync config |
| `src/whpx.rs` | `WinHvPlatform.dll` partition/vCPU lifecycle, 16-byte aligned register/exit buffers, in-kernel `XApic`, `WinHvEmulation.dll` RAII wrapper |
| `src/vmm.rs`, `src/pci.rs` | Multi-vCPU SMP (`StartupSuspend` APs), 250 Hz PIT IRQ0 + I/O pump, PCI Type-1 + 64-bit BAR0, VirtIO 1.1 capability chain, APIC EOI INTx re-assertion |
| `src/virtio/vsock.rs` | VirtIO-Vsock (`DeviceID = 19`, guest CID `3`, 512-packet RX cap), Android Ranchu `qemu_pipe` (`port 5000`/`5001`), host TCP `127.0.0.1:5555` ↔ guest `adbd` |
| `src/acpi.rs`, `src/irq.rs`, `src/boot.rs` | Spec-valid `RSDP`/`XSDT`/`FADT`/`MADT`/`DSDT` (`\_SB.PCI0` + `_PRT`), 24-pin `IOAPIC` + dual `8259A` PIC, Linux/Android GKI `bzImage` loader |
| `src/virtio/`, `src/gfxstream.rs` | Split virtqueues (scatter-gather + indirect), `virtio-blk`, `virtio-console`, `virtio-input`, `virtio-gpu` 2D/3D + shared framebuffer blit, DXGI/Vulkan probing |
| `installer/` | WiX 5 Windows `.msi` definition (`valkyr.wxs`) and build script (`build.ps1`) |
| `src/display.rs` | Native Win32 dark-mode chrome + Direct3D 11 `DXGI_SWAP_EFFECT_FLIP_DISCARD` presenter |

</details>

### Verified Setup (Windows 11 · Intel i7-14650HX · NVIDIA RTX 5070 Laptop GPU)
- **Google Android Emulator (`WHPX` + Vulkan 1.4 `gfxstream`):** Warm boot to `sys.boot_completed = 1` in **`22s`** (Quick-Boot snapshots for ~4s restarts), forced NVIDIA RTX 5070 High-Performance GPU + Flip-Model (`UserGpuPreferences`), P-core priority, `1024 MB` ART heap, `60 / 120 / 165 / 240 FPS`, verified `ro.product.cpu.abilist = x86_64,arm64-v8a` & `libndk_translation.so`.
- **Single-binary footprint:** `~4.0 MB` portable `valkyr.exe`, `~2.4 MB` per-user WiX 5 `.msi` installer, zero Electron/WebView bloat, zero background daemons.

## Documentation

| I want to… | Open |
| --- | --- |
| Download the latest `.msi` installer or portable `.exe` | [GitHub Releases](https://github.com/swiftxzs/valkyr/releases/latest) |
| Read the product brief &amp; design system tokens | [PRODUCT.md](PRODUCT.md) · [DESIGN.md](DESIGN.md) |
| Report a bug or request a game profile | [Issues](https://github.com/swiftxzs/valkyr/issues) |
| View CI builds & checks | [GitHub Actions](https://github.com/swiftxzs/valkyr/actions) |

## License

[MIT](LICENSE). Unofficial independent project — Android and Google Play are trademarks of Google LLC.
