<p align="center">
  <img src="docs/images/valkyr-logo.png" width="112" height="112" alt="Valkyr — Pure-Rust Windows Android Gaming Emulator" />
</p>

<h1 align="center">Valkyr — Pure-Rust Windows Android Gaming Emulator</h1>

<p align="center">
  <strong>Lightweight (~4 MB) native Rust Android gaming studio and WHPX hypervisor for Windows 11.</strong><br/>
  Android 12L–16 with Google Play Store + ARM64 (<code>libndk_translation</code>), RTX Vulkan 1.4 <code>gfxstream</code> 120 FPS rendering, 1-click Gaming Debloat, interactive 125 Hz multi-touch Keymap Studio, and a built-in pure-Rust WHPX SMP VMM.
</p>

<p align="center">
  <a href="https://github.com/swiftxzs/valkyr/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/swiftxzs/valkyr?color=10b981" /></a>
  <a href="https://github.com/swiftxzs/valkyr/releases"><img alt="Total downloads" src="https://img.shields.io/github/downloads/swiftxzs/valkyr/total?color=0f766e" /></a>
  <a href="https://github.com/swiftxzs/valkyr/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/swiftxzs/valkyr/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="#get-started"><img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-1674ca" /></a>
  <a href="#architecture"><img alt="Pure Rust WHPX + Vulkan" src="https://img.shields.io/badge/Rust-WHPX%20%2B%20Vulkan-087e82" /></a>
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

![Schematic showcase of Valkyr: WHPX + RTX Vulkan 1.4 120 FPS Android engine, interactive 125 Hz multi-touch Keymap Studio, and pure-Rust VirtIO-PCI SMP VMM](docs/images/valkyr-showcase.svg)

**Valkyr** is a single-binary (~4 MB) native Rust Windows Android emulator with **no Electron, no bundled browser, and zero telemetry**. It pairs a fast `egui` gaming studio launcher with two execution engines: an **RTX Vulkan 1.4 (`gfxstream`) 3D Gaming Mode** running official Google Play Store + ARM64 Android 12L–16 images over WHPX, and a **built-in pure-Rust WHPX SMP hypervisor** implementing ACPI 2.0+, IOAPIC, VirtIO-PCI Modern (`virtio-gpu`, `virtio-blk`, `virtio-vsock`, `virtio-input`, `virtio-console`), and a Direct3D 11 DXGI Flip-Model display frontend.

## What you can do

### Feature overview

| Area | Key Capabilities | Highlights |
| --- | --- | --- |
| **Android Instances & Switcher** | Switch between **Android 12L, 13, 14, 15, and 16** across **Google Play + ARM64** (`libndk_translation`) and clean zero-GMS **AOSP** images with live download progress bars directly from Google's official repository. | `Android 12L–16` · `ARM64 Games` |
| **Performance & 1-Click Debloat** | Tune `2–8` vCPUs, `2–8 GB` RAM, `720p / 900p / 1080p`, **60 / 120 FPS**, Landscape/Portrait, and **Quick-Boot Snapshots (~4s restart)**. Built-in **1-Click Gaming Debloat** disables ~30 non-essential Google/phone bloat packages & sets `0x` animations while keeping Play Store & ARM64 intact (reversible anytime). | `120 FPS Vulkan` · `Reversible Debloat` |
| **3-Mode Input & External KB** | Switch live (`F8` in-game or 1-click in Launcher) between **`Joystick`** (125 Hz 10-finger WASD + RMB FPS mouse-look + drag-and-drop Keymap Studio), **`External KB`** (connects your laptop keyboard directly as a physical USB/Bluetooth hardware keyboard via raw Linux `EV_KEY` scancodes with N-key rollover & auto-hides the soft IME for Minecraft/Roblox/Terraria/Termux), and **`Manual`** (direct touch & soft keyboard). | `Joystick / Manual / External KB` · `F8 Live Cycle` |
| **Built-in Pure-Rust WHPX VMM** | Zero-driver hardware virtualization via `WinHvPlatform.dll` + `WinHvEmulation.dll`, 4-vCPU SMP with in-kernel `XApic`, full `VirtIO-PCI Modern` device bus, `VirtioVsock` host TCP `127.0.0.1:5555` ↔ guest `adbd` bridge, and a Win32 + Direct3D 11 DXGI Flip-Model presenter. | `Zero Drivers` · `1,690 Guest FPS` |

## Screenshots

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/valkyr-instances.png" alt="Valkyr Instances & Performance tab" />
      <p align="center"><strong>Instances &amp; Performance</strong> — Version switcher, 120 FPS controls, Gaming Debloat</p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/valkyr-keymaps.png" alt="Valkyr Interactive Keymap Studio tab" />
      <p align="center"><strong>Keymap Studio</strong> — Drag-and-drop WASD, RMB Look &amp; hotkey canvas</p>
    </td>
  </tr>
</table>

<details>
<summary><strong>Hardware &amp; Engine diagnostics screenshot</strong></summary>

<p align="center">
  <img src="docs/images/valkyr-hardware.png" alt="Valkyr Hardware & Engine diagnostics tab" />
</p>

</details>

## Get started

### Requirements
- **Windows 11 / Windows 10 x64** with **Windows Hypervisor Platform (WHPX)** enabled (*Turn Windows features on or off → Windows Hypervisor Platform*)
- Vulkan-capable GPU (verified on **NVIDIA GeForce RTX 5070 Laptop GPU · Vulkan 1.4.357**)

### Quick start (GUI Studio)
1. Download [`valkyr.exe`](https://github.com/swiftxzs/valkyr/releases/latest) (or build from source with `cargo build --release`).
2. Double-click **`valkyr.exe`** to open **Valkyr · Android Gaming Studio**.
3. Click **Install 3D Runtime** (one-time) and **Download** on **Android 14 · Google Play + ARM64** (recommended) or **Android 12L** (ultra-light gaming).
4. Click **Launch Android** — once on the Home Screen, click **Optimize & Debloat** for lower idle RAM and smoother 120 FPS frame pacing.

### Build from source
```powershell
git clone https://github.com/swiftxzs/valkyr.git
cd valkyr
cargo build --release
.\target\release\valkyr.exe
```

<details>
<summary><strong>CLI flags, keymapper controls &amp; local storage</strong></summary>

```powershell
# Probe hardware (WHPX, XApic, DXGI GPU, Vulkan, ADB, GPU runtime, installed images)
.\valkyr.exe --probe

# List official Android 12L–16 images (Play Store + ARM64 and AOSP)
.\valkyr.exe --list-android

# Download Android 14 Play Store + ARM64 and install the RTX Vulkan 3D runtime
.\valkyr.exe --download-android 34 --playstore
.\valkyr.exe --install-gpu-runtime

# Launch Playable Gaming Mode directly (6 vCPUs, 4 GB RAM, 120 FPS, Quick-Boot, WASD + Mouse-Look)
.\valkyr.exe --android 34 --gaming --fps 120

# Optimize & debloat a running Android instance for gaming (reversible with --restore-bloat)
.\valkyr.exe --debloat
.\valkyr.exe --restore-bloat

# Launch in External Hardware Keyboard mode (for Minecraft, Roblox, Terraria, Termux):
.\valkyr.exe --android 34 --gaming --input-mode external

# Cold boot (skip snapshot) or pick keymap preset (fps | moba | action | custom .cfg path)
.\valkyr.exe --android 34 --gaming --cold-boot --keymap moba

# Install an APK directly via ADB
.\valkyr.exe --apk .\game.apk

# Boot real Android 14 on Valkyr's built-in pure-Rust WHPX SMP VMM (ADB on 127.0.0.1:5555)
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
| `F9` | Hot-reload `.cfg` profile live without restarting Android |

</details>

## Architecture

<details>
<summary><strong>Source layout &amp; module responsibilities</strong></summary>

| File | Responsibility |
| --- | --- |
| `src/launcher.rs` | Native Rust `egui`/`eframe` studio UI, Android 12L–16 & Play Store/AOSP switcher, download progress, direct-manipulation Keymap Studio, APK installer |
| `src/keymapper.rs` | 125 Hz 10-finger multi-touch evdev injector over Emulator Console TCP (single-line batched packets + non-blocking RX drain), `TapSlotPool`, dynamic orientation detection, `F8` pause & `F9` hot-reload |
| `src/adb.rs` | ADB discovery, APK installer, and batched 1-click Gaming Debloat & reversible Restore engine |
| `src/images.rs`, `src/android.rs` | Zero-dependency WinHTTP client for official Android 12–16 system images & WHPX `gfxstream` Vulkan runtime, AVD provisioning, Quick-Boot & VSync config |
| `src/whpx.rs` | `WinHvPlatform.dll` partition/vCPU lifecycle, 16-byte aligned register/exit buffers, in-kernel `XApic`, `WinHvEmulation.dll` RAII wrapper |
| `src/vmm.rs`, `src/pci.rs` | Multi-vCPU SMP (`StartupSuspend` APs), 250 Hz PIT IRQ0 + I/O pump, PCI Type-1 + 64-bit BAR0, VirtIO 1.1 capability chain, APIC EOI INTx re-assertion |
| `src/virtio/vsock.rs` | VirtIO-Vsock (`DeviceID = 19`, guest CID `3`, 512-packet RX cap), Android Ranchu `qemu_pipe` (`port 5000`/`5001`), host TCP `127.0.0.1:5555` ↔ guest `adbd` |
| `src/acpi.rs`, `src/irq.rs`, `src/boot.rs` | Spec-valid `RSDP`/`XSDT`/`FADT`/`MADT`/`DSDT` (`\_SB.PCI0` + `_PRT`), 24-pin `IOAPIC` + dual `8259A` PIC, Linux/Android GKI `bzImage` loader |
| `src/virtio/`, `src/gfxstream.rs` | Split virtqueues (scatter-gather + indirect), `virtio-blk`, `virtio-console`, `virtio-input`, `virtio-gpu` 2D/3D + shared framebuffer blit, DXGI/Vulkan probing |
| `src/display.rs` | Native Win32 dark-mode chrome + Direct3D 11 `DXGI_SWAP_EFFECT_FLIP_DISCARD` presenter |

</details>

### Verified Benchmarks (Windows 11 · Intel i7-14650HX · NVIDIA RTX 5070 Laptop GPU)
- **Play Store + ARM64 Gaming Mode:** Warm boot to `sys.boot_completed = 1` in **`22s`** (Quick-Boot snapshots for subsequent restarts), `6 vCPUs`, `4 GiB RAM`, **RTX 5070 Vulkan 1.4.357**, verified `ro.product.cpu.abilist = x86_64,arm64-v8a` & `libndk_translation.so`.
- **Pure-Rust WHPX VMM (`--android 34 --pure-rust`):** Official Android 14 GKI on 4-vCPU SMP + 8 VirtIO-PCI Modern devices + live `adb shell` over `VirtioVsock`.
- **WHPX 120-frame headless benchmark:** `120` frames (`960×540`) in **`71 ms`** (**`1,690.1 guest FPS`**).

## Documentation

| I want to… | Open |
| --- | --- |
| Download the latest `valkyr.exe` | [GitHub Releases](https://github.com/swiftxzs/valkyr/releases/latest) |
| Report a bug or request a game profile | [Issues](https://github.com/swiftxzs/valkyr/issues) |
| View CI builds & checks | [GitHub Actions](https://github.com/swiftxzs/valkyr/actions) |

## License

[MIT](LICENSE). Unofficial independent project — Android and Google Play are trademarks of Google LLC.
