//! Native Win32 + Direct3D 11 DXGI Flip-Model (`DXGI_SWAP_EFFECT_FLIP_DISCARD`)
//! interactive Android emulator frontend:
//! - Dark DWM chrome + native top Android/ADB/Image toolbar + bottom telemetry strip
//! - Dedicated child HWND for tear-free D3D11 DXGI Flip-Model presentation
//! - Full mouse-to-multitouch & keyboard-to-evdev + COM1 serial RX forwarding
//! - Live GPU (RTX/DXGI + Vulkan), FPS, VM exits, IRQ HUD, screenshot capture,
//!   ADB quick-connect, VSync toggle, orientation toggle, and one-click Android 14/15 download

use crate::adb;
use crate::gfxstream::{HostGpuCapabilities, probe_host_gpu};
use crate::images;
use crate::virtio::input::{
    KEY_APPSELECT, KEY_BACK, KEY_HOME, KEY_POWER, KEY_VOLUMEDOWN, KEY_VOLUMEUP, SharedInput,
    win32_vk_to_linux_key,
};
use crate::vmm::{SharedFramebuffer, VmControl, VmTelemetry};
use std::fs::{self, File};
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject, FW_SEMIBOLD,
    HBRUSH, HFONT, OUT_DEFAULT_PRECIS, SetBkColor, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW,
    DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HMENU, IDC_ARROW, LoadCursorW, MSG, MoveWindow, PM_REMOVE, PeekMessageW,
    PostQuitMessage, RegisterClassW, SW_SHOW, SendMessageW, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TranslateMessage, UnregisterClassW, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_DESTROY, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETFONT, WM_SIZE, WNDCLASSW, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows_core::{Interface, PCWSTR};

const TOOLBAR_H: i32 = 38;
const STATUS_H: i32 = 26;

// Toolbar button command IDs.
const CMD_BACK: usize = 1001;
const CMD_HOME: usize = 1002;
const CMD_RECENTS: usize = 1003;
const CMD_POWER: usize = 1004;
const CMD_VOL_DOWN: usize = 1005;
const CMD_VOL_UP: usize = 1006;
const CMD_ROTATE: usize = 1007;
const CMD_VSYNC: usize = 1008;
const CMD_SHOT: usize = 1009;
const CMD_ADB: usize = 1010;
const CMD_ANDROID14: usize = 1011;

struct WindowState {
    fb: Arc<SharedFramebuffer>,
    input: Arc<SharedInput>,
    viewport_hwnd: HWND,
    status_hwnd: HWND,
    vsync_btn: HWND,
    bar_brush: HBRUSH,
    vsync: bool,
    portrait: bool,
    mouse_down: bool,
    closed: bool,
    notice: Arc<Mutex<String>>,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_notice(notice: &Arc<Mutex<String>>, text: impl Into<String>) {
    if let Ok(mut g) = notice.lock() {
        *g = text.into();
    }
}

fn save_bmp_screenshot(fb: &SharedFramebuffer) -> Result<String, String> {
    let dir = images::images_root_dir()
        .parent()
        .map(|p| p.join("screenshots"))
        .unwrap_or_else(|| std::path::PathBuf::from("screenshots"));
    fs::create_dir_all(&dir).map_err(|e| format!("mkdir failed: {e}"))?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("valkyr-{ts}.bmp"));

    let w = fb.width;
    let h = fb.height;
    let pixel_bytes = w * h * 4;
    let file_size = 54 + pixel_bytes;

    let mut hdr = [0u8; 54];
    hdr[0..2].copy_from_slice(b"BM");
    hdr[2..6].copy_from_slice(&file_size.to_le_bytes());
    hdr[10..14].copy_from_slice(&54u32.to_le_bytes());
    hdr[14..18].copy_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
    hdr[18..22].copy_from_slice(&(w as i32).to_le_bytes());
    hdr[22..26].copy_from_slice(&(-(h as i32)).to_le_bytes()); // top-down BGRA
    hdr[26..28].copy_from_slice(&1u16.to_le_bytes());
    hdr[28..30].copy_from_slice(&32u16.to_le_bytes());
    hdr[34..38].copy_from_slice(&pixel_bytes.to_le_bytes());

    let pixels = fb.pixels_copy();
    let mut f = File::create(&path).map_err(|e| format!("create bmp failed: {e}"))?;
    f.write_all(&hdr).map_err(|e| format!("write hdr: {e}"))?;
    f.write_all(&pixels)
        .map_err(|e| format!("write pixels: {e}"))?;
    Ok(path.display().to_string())
}

fn layout_children(hwnd: HWND, state: &WindowState) {
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);
    let avail_h = (ch - TOOLBAR_H - STATUS_H).max(1);

    let (aspect_w, aspect_h) = if state.portrait {
        (state.fb.height as f32, state.fb.width as f32)
    } else {
        (state.fb.width as f32, state.fb.height as f32)
    };

    let target_aspect = (aspect_w / aspect_h.max(1.0)).max(0.1);
    let avail_aspect = (cw as f32) / (avail_h as f32);
    let (vw, vh) = if avail_aspect > target_aspect {
        let vh = avail_h;
        let vw = ((vh as f32) * target_aspect).round() as i32;
        (vw.clamp(1, cw), vh)
    } else {
        let vw = cw;
        let vh = ((vw as f32) / target_aspect).round() as i32;
        (vw, vh.clamp(1, avail_h))
    };
    let vx = (cw - vw) / 2;
    let vy = TOOLBAR_H + (avail_h - vh) / 2;

    unsafe {
        let _ = MoveWindow(state.viewport_hwnd, vx, vy, vw, vh, true);
        let _ = MoveWindow(state.status_hwnd, 0, ch - STATUS_H, cw, STATUS_H, true);
    }
}

unsafe extern "system" fn viewport_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
    if !ptr.is_null() {
        let state = unsafe { &mut *ptr };
        match msg {
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let mut rc = RECT::default();
                if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                    let cw = (rc.right - rc.left).max(1) as f32;
                    let ch = (rc.bottom - rc.top).max(1) as f32;
                    let gx = ((x / cw) * state.fb.width as f32)
                        .clamp(0.0, (state.fb.width - 1) as f32) as u16;
                    let gy = ((y / ch) * state.fb.height as f32)
                        .clamp(0.0, (state.fb.height - 1) as f32) as u16;
                    match msg {
                        WM_LBUTTONDOWN => {
                            unsafe {
                                let _ = SetFocus(Some(hwnd));
                                SetCapture(hwnd);
                            }
                            let changed = !state.mouse_down;
                            state.mouse_down = true;
                            state.input.push_touch(gx, gy, true, changed);
                        }
                        WM_LBUTTONUP => {
                            let _ = unsafe { ReleaseCapture() };
                            let changed = state.mouse_down;
                            state.mouse_down = false;
                            state.input.push_touch(gx, gy, false, changed);
                        }
                        _ => {
                            if state.mouse_down {
                                state.input.push_touch(gx, gy, true, false);
                            } else {
                                state.input.set_cursor(gx, gy);
                            }
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                if state.mouse_down {
                    state.mouse_down = false;
                    let packed = state.input.packed_cursor();
                    let gx = (packed & 0xFFFF) as u16;
                    let gy = ((packed >> 16) & 0xFFFF) as u16;
                    state.input.push_touch(gx, gy, false, true);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if let Some(code) = win32_vk_to_linux_key(wparam.0 as u32) {
                    state.input.push_key(code, true);
                }
                return LRESULT(0);
            }
            WM_KEYUP => {
                if let Some(code) = win32_vk_to_linux_key(wparam.0 as u32) {
                    state.input.push_key(code, false);
                }
                return LRESULT(0);
            }
            WM_CHAR => {
                let ch = wparam.0 as u32;
                if (0x08..=0x7E).contains(&ch) || ch == 0x0D {
                    state.input.push_serial_byte(ch as u8);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
    if !ptr.is_null() {
        let state = unsafe { &mut *ptr };
        match msg {
            WM_SIZE => {
                layout_children(hwnd, state);
                return LRESULT(0);
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, COLORREF(0x00E6E9EF));
                    SetBkColor(hdc, COLORREF(0x001D1816));
                }
                return LRESULT(state.bar_brush.0 as isize);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    CMD_BACK => {
                        state.input.tap_key(KEY_BACK);
                        set_notice(&state.notice, "Sent Android BACK");
                    }
                    CMD_HOME => {
                        state.input.tap_key(KEY_HOME);
                        set_notice(&state.notice, "Sent Android HOME");
                    }
                    CMD_RECENTS => {
                        state.input.tap_key(KEY_APPSELECT);
                        set_notice(&state.notice, "Sent Android RECENTS");
                    }
                    CMD_POWER => {
                        state.input.tap_key(KEY_POWER);
                        set_notice(&state.notice, "Sent POWER key");
                    }
                    CMD_VOL_DOWN => {
                        state.input.tap_key(KEY_VOLUMEDOWN);
                        set_notice(&state.notice, "Volume -");
                    }
                    CMD_VOL_UP => {
                        state.input.tap_key(KEY_VOLUMEUP);
                        set_notice(&state.notice, "Volume +");
                    }
                    CMD_ROTATE => {
                        state.portrait = !state.portrait;
                        layout_children(hwnd, state);
                        set_notice(
                            &state.notice,
                            if state.portrait {
                                "Orientation: Portrait"
                            } else {
                                "Orientation: Landscape"
                            },
                        );
                    }
                    CMD_VSYNC => {
                        state.vsync = !state.vsync;
                        let lbl = to_wide(if state.vsync { "VSync: ON" } else { "VSync: OFF" });
                        unsafe {
                            let _ = SetWindowTextW(state.vsync_btn, PCWSTR(lbl.as_ptr()));
                        }
                        set_notice(
                            &state.notice,
                            if state.vsync {
                                "VSync enabled (tear-free)"
                            } else {
                                "VSync unlocked (ALLOW_TEARING)"
                            },
                        );
                    }
                    CMD_SHOT => match save_bmp_screenshot(&state.fb) {
                        Ok(p) => set_notice(&state.notice, format!("Saved {p}")),
                        Err(e) => set_notice(&state.notice, format!("Shot failed: {e}")),
                    },
                    CMD_ADB => {
                        let notice = state.notice.clone();
                        set_notice(&notice, "Probing ADB 127.0.0.1:5555...");
                        std::thread::spawn(move || {
                            if let Some(adb_exe) = adb::find_adb() {
                                let _ = std::process::Command::new(&adb_exe)
                                    .args(["connect", "127.0.0.1:5555"])
                                    .output();
                                match std::process::Command::new(&adb_exe)
                                    .arg("devices")
                                    .output()
                                {
                                    Ok(out) => {
                                        let txt = String::from_utf8_lossy(&out.stdout);
                                        let count = txt
                                            .lines()
                                            .skip(1)
                                            .filter(|l| l.contains('\t'))
                                            .count();
                                        set_notice(
                                            &notice,
                                            format!("ADB ready ({count} device(s))"),
                                        );
                                    }
                                    Err(e) => set_notice(&notice, format!("ADB error: {e}")),
                                }
                            } else {
                                set_notice(&notice, "adb.exe not found");
                            }
                        });
                    }
                    CMD_ANDROID14 => {
                        let notice = state.notice.clone();
                        if images::find_installed_image(34).is_some() {
                            set_notice(
                                &notice,
                                "Android 14 x86_64 installed! Launch with: valkyr --android 34",
                            );
                        } else {
                            set_notice(&notice, "Downloading official Android 14 x86_64...");
                            std::thread::spawn(move || {
                                match images::download_and_extract(34, images::ImageFlavor::PlayStore) {
                                    Ok(_) => set_notice(&notice, "Android 14 Play Store + ARM64 ready!"),
                                    Err(e) => set_notice(&notice, format!("Download error: {e}")),
                                }
                            });
                        }
                    }
                    _ => {}
                }
                let _ = unsafe { SetFocus(Some(state.viewport_hwnd)) };
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if let Some(code) = win32_vk_to_linux_key(wparam.0 as u32) {
                    state.input.push_key(code, true);
                }
                return LRESULT(0);
            }
            WM_KEYUP => {
                if let Some(code) = win32_vk_to_linux_key(wparam.0 as u32) {
                    state.input.push_key(code, false);
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                state.closed = true;
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            WM_DESTROY => {
                state.closed = true;
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_toolbar_button(
    parent: HWND,
    hinstance: HINSTANCE,
    font: HFONT,
    x: i32,
    w: i32,
    id: usize,
    label: &str,
) -> HWND {
    let cls = to_wide("BUTTON");
    let txt = to_wide(label);
    let btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(txt.as_ptr()),
            WS_CHILD | WS_VISIBLE | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            x,
            6,
            w,
            TOOLBAR_H - 12,
            Some(parent),
            Some(HMENU(id as *mut _)),
            Some(hinstance),
            None,
        )
    }
    .unwrap_or_default();
    unsafe {
        SendMessageW(btn, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    }
    btn
}

/// Run the native Win32 + Direct3D 11 DXGI Flip-Model interactive studio window
/// until closed or `telemetry.stop_requested` becomes true.
pub fn run_window(
    fb: Arc<SharedFramebuffer>,
    input: Arc<SharedInput>,
    telemetry: Arc<VmTelemetry>,
    vm_ctrl: VmControl,
    mode_label: &str,
) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let gpu_caps: HostGpuCapabilities = probe_host_gpu();
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map_err(|e| format!("GetModuleHandleW failed: {e}"))?
        .into();

    // RAII cleanup for GDI brushes/font and registered window classes on every exit path.
    struct GdiClassCleanup {
        hinstance: HINSTANCE,
        main_class: Vec<u16>,
        vp_class: Vec<u16>,
        dark_brush: HBRUSH,
        bar_brush: HBRUSH,
        ui_font: HFONT,
        hwnd: HWND,
        viewport_hwnd: HWND,
        telemetry: Arc<VmTelemetry>,
        vm_ctrl: VmControl,
    }
    impl Drop for GdiClassCleanup {
        fn drop(&mut self) {
            self.telemetry.stop_requested.store(true, Ordering::Release);
            self.vm_ctrl.cancel_all();
            unsafe {
                if !self.viewport_hwnd.0.is_null() {
                    SetWindowLongPtrW(self.viewport_hwnd, GWLP_USERDATA, 0);
                }
                if !self.hwnd.0.is_null() {
                    SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(self.hwnd);
                }
                let _ = UnregisterClassW(PCWSTR(self.vp_class.as_ptr()), Some(self.hinstance));
                let _ = UnregisterClassW(PCWSTR(self.main_class.as_ptr()), Some(self.hinstance));
                if !self.ui_font.0.is_null() {
                    let _ = DeleteObject(self.ui_font.into());
                }
                if !self.dark_brush.0.is_null() {
                    let _ = DeleteObject(self.dark_brush.into());
                }
                if !self.bar_brush.0.is_null() {
                    let _ = DeleteObject(self.bar_brush.into());
                }
            }
        }
    }

    let dark_brush = unsafe { CreateSolidBrush(COLORREF(0x00120F0D)) };
    let bar_brush = unsafe { CreateSolidBrush(COLORREF(0x001D1816)) };

    let main_class = to_wide("ValkyrStudioWindow");
    let vp_class = to_wide("ValkyrDxgiViewport");
    let title = to_wide(&format!("Valkyr · {mode_label}"));

    let wc_main = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(main_wnd_proc),
        hInstance: hinstance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        hbrBackground: dark_brush,
        lpszClassName: PCWSTR(main_class.as_ptr()),
        ..Default::default()
    };
    let wc_vp = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(viewport_wnd_proc),
        hInstance: hinstance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        hbrBackground: dark_brush,
        lpszClassName: PCWSTR(vp_class.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc_main);
        RegisterClassW(&wc_vp);
    }

    let notice = Arc::new(Mutex::new(
        if images::find_installed_image(34).is_some() {
            "A14 ready".to_string()
        } else {
            "Ready".to_string()
        },
    ));

    // Declare `state` BEFORE `cleanup` so `cleanup` drops FIRST (clearing GWLP_USERDATA &
    // destroying windows) before `state` is freed — preventing any UAF on early `?` returns!
    let mut state = Box::new(WindowState {
        fb: fb.clone(),
        input,
        viewport_hwnd: HWND::default(),
        status_hwnd: HWND::default(),
        vsync_btn: HWND::default(),
        bar_brush,
        vsync: true,
        portrait: false,
        mouse_down: false,
        closed: false,
        notice: notice.clone(),
    });

    let mut cleanup = GdiClassCleanup {
        hinstance,
        main_class: main_class.clone(),
        vp_class: vp_class.clone(),
        dark_brush,
        bar_brush,
        ui_font: HFONT::default(),
        hwnd: HWND::default(),
        viewport_hwnd: HWND::default(),
        telemetry: telemetry.clone(),
        vm_ctrl: vm_ctrl.clone(),
    };

    let mut rect = RECT {
        left: 0,
        top: 0,
        right: fb.width.max(820) as i32,
        bottom: (fb.height as i32) + TOOLBAR_H + STATUS_H,
    };
    unsafe {
        let _ = AdjustWindowRectEx(&mut rect, WS_OVERLAPPEDWINDOW, false, WS_EX_APPWINDOW);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            PCWSTR(main_class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed: {e}"))?;
    cleanup.hwnd = hwnd;

    // Enable native Windows 11 dark title bar.
    let dark_mode: u32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_mode as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }

    let font_face = to_wide("Segoe UI");
    let ui_font = unsafe {
        CreateFontW(
            -13,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            Default::default(),
            Default::default(),
            DEFAULT_PITCH.0 as u32,
            PCWSTR(font_face.as_ptr()),
        )
    };
    cleanup.ui_font = ui_font;

    // Build top native Android + emulator control strip.
    let mut x = 8;
    let specs: &[(usize, &str, i32)] = &[
        (CMD_BACK, "Back", 54),
        (CMD_HOME, "Home", 56),
        (CMD_RECENTS, "Recents", 68),
        (CMD_POWER, "Power", 58),
        (CMD_VOL_DOWN, "Vol-", 46),
        (CMD_VOL_UP, "Vol+", 46),
        (CMD_ROTATE, "Rotate", 60),
        (CMD_VSYNC, "VSync: ON", 78),
        (CMD_SHOT, "Shot", 50),
        (CMD_ADB, "ADB", 46),
        (CMD_ANDROID14, "Android 14", 86),
    ];
    let mut vsync_btn = HWND::default();
    for &(id, lbl, w) in specs {
        let btn = create_toolbar_button(hwnd, hinstance, ui_font, x, w, id, lbl);
        if id == CMD_VSYNC {
            vsync_btn = btn;
        }
        x += w + 6;
    }

    // Dedicated child HWND for tear-free D3D11 DXGI Flip-Model presentation.
    let viewport_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(vp_class.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            0,
            TOOLBAR_H,
            fb.width as i32,
            fb.height as i32,
            Some(hwnd),
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(viewport) failed: {e}"))?;
    cleanup.viewport_hwnd = viewport_hwnd;

    // Bottom status/telemetry strip.
    let static_cls = to_wide("STATIC");
    let init_status = to_wide("  Starting WHPX + Direct3D 11 DXGI Flip-Model...");
    let status_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(static_cls.as_ptr()),
            PCWSTR(init_status.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0x0200), // SS_LEFT | SS_CENTERIMAGE
            0,
            TOOLBAR_H + fb.height as i32,
            fb.width as i32,
            STATUS_H,
            Some(hwnd),
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(status) failed: {e}"))?;
    unsafe {
        SendMessageW(
            status_hwnd,
            WM_SETFONT,
            Some(WPARAM(ui_font.0 as usize)),
            Some(LPARAM(1)),
        );
    }

    state.viewport_hwnd = viewport_hwnd;
    state.status_hwnd = status_hwnd;
    state.vsync_btn = vsync_btn;

    let state_ptr = (&mut *state as *mut WindowState) as isize;
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr);
        SetWindowLongPtrW(viewport_hwnd, GWLP_USERDATA, state_ptr);
        layout_children(hwnd, &state);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(viewport_hwnd));
    }

    // Create D3D11 hardware device + DXGI Flip-Model swapchain bound to viewport child HWND.
    let (mut _keep_device, mut context, mut swapchain, mut upload_tex, mut allow_tearing) =
        create_d3d11_flip_chain(viewport_hwnd, fb.width, fb.height)?;
    let mut backbuffer: ID3D11Texture2D = unsafe { swapchain.GetBuffer(0) }
        .map_err(|e| format!("GetBuffer(0) failed: {e}"))?;

    let gpu_short = match gpu_caps.vulkan_version {
        Some((maj, min, _)) => format!("{} · Vk {maj}.{min}", gpu_caps.adapter_name),
        None => gpu_caps.adapter_name.clone(),
    };
    let adb_label = if adb::find_adb().is_some() {
        "ADB ready"
    } else {
        "No ADB"
    };

    let mut msg = MSG::default();
    let mut last_presented = u64::MAX;
    let mut last_hud = Instant::now();
    let mut fps_frames = 0u64;
    let mut staging: Vec<u8> = Vec::with_capacity(fb.pixel_bytes());

    while !state.closed && !telemetry.stop_requested.load(Ordering::Acquire) {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == 0x0012 {
                    state.closed = true;
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if state.closed {
            break;
        }

        let cur_frame = telemetry.frames.load(Ordering::Acquire);
        if cur_frame != last_presented {
            fb.copy_pixels_into(&mut staging);
            let hr = unsafe {
                context.UpdateSubresource(
                    &upload_tex,
                    0,
                    None,
                    staging.as_ptr().cast(),
                    fb.width * 4,
                    0,
                );
                context.CopyResource(&backbuffer, &upload_tex);
                if state.vsync {
                    swapchain.Present(1, DXGI_PRESENT(0))
                } else if allow_tearing {
                    swapchain.Present(0, DXGI_PRESENT_ALLOW_TEARING)
                } else {
                    swapchain.Present(0, DXGI_PRESENT(0))
                }
            };
            if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
                set_notice(&notice, "GPU reset — recreating D3D11 swapchain...");
                match create_d3d11_flip_chain(viewport_hwnd, fb.width, fb.height)
                    .and_then(|(d, c, s, t, tear)| {
                        let bb: ID3D11Texture2D = unsafe { s.GetBuffer(0) }
                            .map_err(|e| format!("GetBuffer(0) failed: {e}"))?;
                        Ok((d, c, s, t, tear, bb))
                    }) {
                    Ok((d, c, s, t, tear, bb)) => {
                        _keep_device = d;
                        context = c;
                        swapchain = s;
                        upload_tex = t;
                        allow_tearing = tear;
                        backbuffer = bb;
                        set_notice(&notice, "D3D11 swapchain recovered");
                    }
                    Err(e) => {
                        set_notice(&notice, format!("D3D11 lost: {e}"));
                        break;
                    }
                }
            }
            last_presented = cur_frame;
            fps_frames += 1;
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }

        if last_hud.elapsed() >= Duration::from_millis(400) {
            let secs = last_hud.elapsed().as_secs_f64().max(0.001);
            let fps = fps_frames as f64 / secs;
            let exits = telemetry.vm_exits.load(Ordering::Relaxed);
            let irqs = telemetry.irqs_injected.load(Ordering::Relaxed);
            let note = notice
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "Ready".into());

            let status = format!(
                "  {gpu_short}  |  {:.1} FPS  |  Exits: {exits}  |  IRQs: {irqs}  |  {adb_label}  |  {note}",
                fps
            );
            let wide_status = to_wide(&status);
            unsafe {
                let _ = SetWindowTextW(status_hwnd, PCWSTR(wide_status.as_ptr()));
            }
            fps_frames = 0;
            last_hud = Instant::now();
        }
    }

    drop(cleanup);
    Ok(())
}

fn create_d3d11_flip_chain(
    hwnd: HWND,
    width: u32,
    height: u32,
) -> Result<
    (
        ID3D11Device,
        ID3D11DeviceContext,
        IDXGISwapChain1,
        ID3D11Texture2D,
        bool,
    ),
    String,
> {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
    }
    let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
    let context = context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;

    let dxgi_device: IDXGIDevice = device
        .cast()
        .map_err(|e| format!("cast IDXGIDevice failed: {e}"))?;
    let adapter = unsafe { dxgi_device.GetAdapter() }
        .map_err(|e| format!("GetAdapter failed: {e}"))?;
    let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }
        .map_err(|e| format!("GetParent(IDXGIFactory2) failed: {e}"))?;

    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32,
    };

    let (swapchain, allow_tearing) =
        match unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None) } {
            Ok(sc) => (sc, true),
            Err(_) => {
                let mut fallback = desc;
                fallback.Flags = DXGI_SWAP_CHAIN_FLAG(0).0 as u32;
                let sc =
                    unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &fallback, None, None) }
                        .map_err(|e| format!("CreateSwapChainForHwnd failed: {e}"))?;
                (sc, false)
            }
        };

    let tex_desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&tex_desc, None, Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D failed: {e}"))?;
    }
    let upload_tex = tex.ok_or_else(|| "CreateTexture2D returned null texture".to_string())?;
    Ok((device, context, swapchain, upload_tex, allow_tearing))
}
