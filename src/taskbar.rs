//! Unified Windows 10/11 taskbar identity (`System.AppUserModel.ID`) and window icon branding.
//!
//! Ensures the Valkyr Launcher (`valkyr.exe`) and all child Google Android Emulator windows
//! (`qemu-system-x86_64.exe`) share the same `AppUserModelID` (`swiftxzs.Valkyr`) and Valkyr
//! icon so Windows groups them under **one single taskbar app icon**.

use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemAlloc};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, HICON, ICON_BIG, ICON_SMALL,
    IMAGE_ICON, IsWindowVisible, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, SMTO_ABORTIFHUNG,
    SendMessageTimeoutW, WM_SETICON,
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

/// Load Valkyr's embedded Win32 application icon (resource ID 1) once per process.
fn load_app_icons() -> (isize, isize) {
    static ICONS: OnceLock<(isize, isize)> = OnceLock::new();
    *ICONS.get_or_init(|| unsafe {
        let hmod = GetModuleHandleW(None).unwrap_or_default();
        // `winresource` embeds the app icon at resource ordinal #1 (`MAKEINTRESOURCEW(1)`).
        let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
        let big = LoadImageW(Some(hmod.into()), res_id, IMAGE_ICON, 32, 32, LR_SHARED)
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
        let small = LoadImageW(Some(hmod.into()), res_id, IMAGE_ICON, 16, 16, LR_SHARED)
            .map(|h| HICON(h.0).0 as isize)
            .unwrap_or(big);
        (big, small)
    })
}

/// Bind a top-level window (either Valkyr Launcher or a child Android Emulator HWND) to
/// Valkyr's unified `AppUserModelID` so Windows groups them under one single taskbar icon.
/// Set `override_icon = true` for child emulator windows so their caption/Alt-Tab icon also
/// displays Valkyr's crest (leave `false` for `valkyr.exe`'s own `winit` window).
pub fn apply_to_window(hwnd: HWND, override_icon: bool) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        // Ensure COM is initialized on the calling thread (safe no-op if already initialized).
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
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
            let (big, small) = load_app_icons();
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

/// Locate the visible top-level Android Emulator window for `console_port` (even when unfocused).
pub fn find_emulator_hwnd(console_port: u16) -> Option<HWND> {
    struct SearchCtx {
        port_suffix: String,
        self_pid: u32,
        found: isize,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == ctx.self_pid {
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
        self_pid: std::process::id(),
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
