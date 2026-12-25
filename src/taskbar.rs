//! Unified Windows 10/11 taskbar identity (`System.AppUserModel.ID`), process-verified emulator
//! window discovery, and automatic monitor work-area fitting so the side toolbar never clips.

use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, RECT, S_FALSE, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemAlloc, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON, IsWindowVisible, LR_DEFAULTSIZE, LR_SHARED,
    LoadImageW, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW,
    SetWindowPos, WM_SETICON,
};
use windows_core::{BOOL, GUID, PCWSTR, PWSTR};

/// Shared Windows AppUserModelID used by `valkyr.exe`, the WiX Start Menu shortcut,
/// and every child Android Emulator top-level window.
pub const VALKYR_AUMID: &str = "swiftxzs.Valkyr";

// System.AppUserModel.* PROPERTYKEY GUID (`{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}`)
const AUMID_FMTID: GUID = GUID::from_u128(0x9F4C_2855_9F79_4B39_A8D0_E1D4_2DE1_D5F3);
const PKEY_AUMID_RELAUNCH_COMMAND: PROPERTYKEY = PROPERTYKEY {
    fmtid: AUMID_FMTID,
    pid: 2,
};
const PKEY_AUMID_RELAUNCH_ICON: PROPERTYKEY = PROPERTYKEY {
    fmtid: AUMID_FMTID,
    pid: 3,
};
const PKEY_AUMID_RELAUNCH_DISPLAY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: AUMID_FMTID,
    pid: 4,
};
const PKEY_AUMID_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: AUMID_FMTID,
    pid: 5,
};

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// RAII guard balancing `CoInitializeEx` (calls `CoUninitialize` iff `S_OK` or `S_FALSE`).
struct ComInitGuard(bool);

impl ComInitGuard {
    fn acquire() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Allocate a COM-owned `VT_LPWSTR` `PROPVARIANT` via `CoTaskMemAlloc`, pass it to
/// `IPropertyStore::SetValue`, and release it cleanly via `PropVariantClear`.
unsafe fn set_prop_string(store: &IPropertyStore, key: &PROPERTYKEY, val: &str) {
    let wide = wide_z(val);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    let mem = unsafe { CoTaskMemAlloc(byte_len) } as *mut u16;
    if mem.is_null() {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len());
    }
    let mut pv = PROPVARIANT::default();
    pv.Anonymous = PROPVARIANT_0 {
        Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
            vt: VT_LPWSTR,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: PROPVARIANT_0_0_0 {
                pwszVal: PWSTR(mem),
            },
        }),
    };
    let _ = unsafe { store.SetValue(key, &pv) };
    let _ = unsafe { PropVariantClear(&mut pv) };
}

/// Set `swiftxzs.Valkyr` as the explicit process AppUserModelID at startup (must be called
/// before creating any top-level window).
pub fn init_process_aumid() {
    let w = wide_z(VALKYR_AUMID);
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(PCWSTR(w.as_ptr()));
    }
}

/// Verify that `pid` belongs to a genuine Android Emulator backend process (prevents title-spoofed
/// browsers, terminals, or editors from being mistaken for an emulator window).
pub fn is_emulator_process(pid: u32) -> bool {
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return false;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let exe_name = path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        matches!(
            exe_name.as_str(),
            "qemu-system-x86_64.exe"
                | "qemu-system-x86_64-headless.exe"
                | "emulator.exe"
                | "crosvm.exe"
        )
    }
}

/// Load DPI-scaled Valkyr application icons (resource ID 1) for `hwnd`'s monitor DPI.
fn load_app_icons_for_hwnd(hwnd: HWND) -> (isize, isize) {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let dpi = if dpi == 0 { 96 } else { dpi };
        let big_px = ((32 * dpi + 48) / 96).clamp(16, 128) as i32;
        let small_px = ((16 * dpi + 48) / 96).clamp(16, 64) as i32;

        let hmod = GetModuleHandleW(None).unwrap_or_default();
        // `winresource` embeds the app icon at resource ordinal #1 (`MAKEINTRESOURCEW(1)`).
        let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
        let big = LoadImageW(Some(hmod.into()), res_id, IMAGE_ICON, big_px, big_px, LR_SHARED)
            .or_else(|_| {
                LoadImageW(
                    Some(hmod.into()),
                    res_id,
                    IMAGE_ICON,
                    0,
                    0,
                    LR_DEFAULTSIZE | LR_SHARED,
                )
            })
            .map(|h| HICON(h.0).0 as isize)
            .unwrap_or(0);
        let small = LoadImageW(
            Some(hmod.into()),
            res_id,
            IMAGE_ICON,
            small_px,
            small_px,
            LR_SHARED,
        )
        .map(|h| HICON(h.0).0 as isize)
        .unwrap_or(big);
        (big, small)
    }
}

/// Bind a top-level window (either Valkyr Launcher or a child Android Emulator HWND) to
/// Valkyr's unified `AppUserModelID` so Windows groups them under one single taskbar icon.
/// Set `override_icon = true` for child emulator windows so their caption/Alt-Tab icon also
/// displays Valkyr's crest (leave `false` for `valkyr.exe`'s own `winit` window).
pub fn apply_to_window(hwnd: HWND, override_icon: bool) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let _com = ComInitGuard::acquire();
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) else {
            return false;
        };

        set_prop_string(&store, &PKEY_AUMID_ID, VALKYR_AUMID);
        set_prop_string(&store, &PKEY_AUMID_RELAUNCH_DISPLAY_NAME, "Valkyr");

        if let Ok(exe) = std::env::current_exe() {
            let exe_str = exe.to_string_lossy();
            set_prop_string(&store, &PKEY_AUMID_RELAUNCH_COMMAND, &format!("\"{exe_str}\""));
            set_prop_string(&store, &PKEY_AUMID_RELAUNCH_ICON, &format!("{exe_str},0"));
        }

        let committed = store.Commit().is_ok();

        if override_icon {
            let (big, small) = load_app_icons_for_hwnd(hwnd);
            if big != 0 {
                let _ = SendMessageTimeoutW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_BIG as usize),
                    LPARAM(big),
                    SMTO_ABORTIFHUNG,
                    200,
                    None,
                );
            }
            if small != 0 {
                let _ = SendMessageTimeoutW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_SMALL as usize),
                    LPARAM(small),
                    SMTO_ABORTIFHUNG,
                    200,
                    None,
                );
            }
        }
        committed
    }
}

/// Shift a newly opened emulator window cleanly inside the monitor work area (leaving room for
/// Google's ~56 px right-side toolbar so the `–` / `×` controls never clip off the right edge).
pub fn fit_emulator_window_in_work_area(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w < 200 || h < 200 {
            return;
        }
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return;
        }
        let work = mi.rcWork;
        let dpi = GetDpiForWindow(hwnd);
        let dpi_scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let toolbar_margin = (64.0 * dpi_scale).round() as i32;

        let max_x = (work.right - w - toolbar_margin).max(work.left);
        let max_y = (work.bottom - h).max(work.top);
        let new_x = rc.left.clamp(work.left, max_x);
        let new_y = rc.top.clamp(work.top, max_y);
        if new_x != rc.left || new_y != rc.top {
            let _ = SetWindowPos(
                hwnd,
                None,
                new_x,
                new_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// Locate the visible, unowned top-level Android Emulator window for `console_port`
/// (verified by process executable name so browsers/editors are never matched).
pub fn find_emulator_hwnd(console_port: u16) -> Option<HWND> {
    struct SearchCtx {
        port_suffix: String,
        found: isize,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        // Skip owned tool windows (e.g. Qt floating side toolbar / dialogs).
        if unsafe { GetWindow(hwnd, GW_OWNER) }
            .map(|h| !h.0.is_null())
            .unwrap_or(false)
        {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if !is_emulator_process(pid) {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len]);
            if title.contains("Android Emulator") && title.contains(&ctx.port_suffix) {
                ctx.found = hwnd.0 as isize;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut ctx = SearchCtx {
        port_suffix: format!(":{console_port}"),
        found: 0,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }
    if ctx.found != 0 {
        Some(HWND(ctx.found as *mut std::ffi::c_void))
    } else {
        None
    }
}
