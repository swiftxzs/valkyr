//! Transparent, click-through Win32 in-game HUD overlay for Valkyr.
//!
//! Uses `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`
//! with a 32-bit premultiplied BGRA DIB + `UpdateLayeredWindow` so mouse clicks pass straight
//! through to Android with zero Vulkan GPU overhead. Toggle visibility live with `F10`.

use crate::keymapper::{InputMode, KeymapProfile, vk_to_name};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, DrawTextW, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_BOLD, FW_MEDIUM, GetDC, GetMonitorInfoW,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromRect, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    PM_REMOVE, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage,
    ULW_ALPHA, UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_core::PCWSTR;

#[derive(Clone)]
pub struct HudState {
    pub visible: bool,
    pub target_rect: RECT,
    pub mode: InputMode,
    pub cursor_lock: bool,
    pub profile: KeymapProfile,
    pub version: u64,
}

impl HudState {
    pub fn hidden(profile: KeymapProfile) -> Self {
        Self {
            visible: false,
            target_rect: RECT::default(),
            mode: InputMode::Joystick,
            cursor_lock: false,
            profile,
            version: 0,
        }
    }
}

pub fn spawn_hud_overlay(
    state: Arc<Mutex<HudState>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("valkyr-hud-overlay".into())
        .spawn(move || run_overlay_loop(state, stop))
        .expect("spawn hud overlay thread")
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn run_overlay_loop(state: Arc<Mutex<HudState>>, stop: Arc<AtomicBool>) {
    let class_name: Vec<u16> = "ValkyrHudOverlayClass\0".encode_utf16().collect();
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(overlay_wndproc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc);
    }

    let ex_style = WS_EX_LAYERED
        | WS_EX_TRANSPARENT
        | WS_EX_TOPMOST
        | WS_EX_TOOLWINDOW
        | WS_EX_NOACTIVATE;

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        )
    }) else {
        return;
    };

    let mut last_ver = u64::MAX;
    let mut is_shown = false;

    while !stop.load(Ordering::Acquire) {
        unsafe {
            let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let snap = state.lock().map(|g| g.clone()).ok();
        if let Some(st) = snap {
            let minimized = st.target_rect.left <= -16000
                || st.target_rect.top <= -16000
                || (st.target_rect.right - st.target_rect.left) < 100
                || (st.target_rect.bottom - st.target_rect.top) < 100;
            if !st.visible || minimized {
                if is_shown {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    is_shown = false;
                }
            } else if st.version != last_ver || !is_shown {
                last_ver = st.version;
                render_layered_hud(hwnd, &st);
                if !is_shown {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }
                    is_shown = true;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(33)); // ~30 Hz HUD update
    }

    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Premultiplied BGRA pixel helper (`alpha` in 0..=255).
#[inline]
fn premul_bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let af = a as u32;
    let pr = (r as u32 * af + 127) / 255;
    let pg = (g as u32 * af + 127) / 255;
    let pb = (b as u32 * af + 127) / 255;
    (af << 24) | (pr << 16) | (pg << 8) | pb
}

#[allow(clippy::too_many_arguments)]
fn blend_pixel(buf: &mut [u32], w: usize, h: usize, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if x < 0 || y < 0 || x as usize >= w || y as usize >= h || a == 0 {
        return;
    }
    let idx = y as usize * w + x as usize;
    if a == 255 {
        buf[idx] = premul_bgra(r, g, b, 255);
        return;
    }
    let dst = buf[idx];
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let sa = a as u32;
    let inv = 255 - sa;
    let sr = (r as u32 * sa + 127) / 255;
    let sg = (g as u32 * sa + 127) / 255;
    let sb = (b as u32 * sa + 127) / 255;

    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    buf[idx] = (oa << 24) | (or << 16) | (og << 8) | ob;
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_box(
    buf: &mut [u32],
    w: usize,
    h: usize,
    x0: i32,
    y0: i32,
    bw: i32,
    bh: i32,
    radius: i32,
    fill: (u8, u8, u8, u8),
    border: (u8, u8, u8, u8),
) {
    let x1 = x0 + bw - 1;
    let y1 = y0 + bh - 1;
    let r = radius.min(bw / 2).min(bh / 2).max(1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let cx = if x < x0 + r {
                x0 + r
            } else if x > x1 - r {
                x1 - r
            } else {
                x
            };
            let cy = if y < y0 + r {
                y0 + r
            } else if y > y1 - r {
                y1 - r
            } else {
                y
            };
            let dx = (x - cx) as f32;
            let dy = (y - cy) as f32;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r as f32 - 1.2 {
                blend_pixel(buf, w, h, x, y, fill.0, fill.1, fill.2, fill.3);
            } else if dist <= r as f32 {
                blend_pixel(buf, w, h, x, y, border.0, border.1, border.2, border.3);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_circle_ring(
    buf: &mut [u32],
    w: usize,
    h: usize,
    cx: i32,
    cy: i32,
    radius: i32,
    fill: (u8, u8, u8, u8),
    ring: (u8, u8, u8, u8),
) {
    let rf = radius as f32;
    for y in (cy - radius - 1)..=(cy + radius + 1) {
        for x in (cx - radius - 1)..=(cx + radius + 1) {
            let dx = (x - cx) as f32;
            let dy = (y - cy) as f32;
            let d = (dx * dx + dy * dy).sqrt();
            if d <= rf - 2.0 {
                blend_pixel(buf, w, h, x, y, fill.0, fill.1, fill.2, fill.3);
            } else if d <= rf {
                blend_pixel(buf, w, h, x, y, ring.0, ring.1, ring.2, ring.3);
            }
        }
    }
}

/// Fix GDI `DrawTextW` alpha channel (GDI sets alpha=0 on pixels it paints; restore full alpha
/// and preserve dark background opacity so antialiased glyphs never punch transparent holes).
fn fix_gdi_text_alpha(buf: &mut [u32], w: usize, h: usize, rc: RECT, min_alpha: u8) {
    let x0 = rc.left.max(0) as usize;
    let y0 = rc.top.max(0) as usize;
    let x1 = (rc.right.max(0) as usize).min(w);
    let y1 = (rc.bottom.max(0) as usize).min(h);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = &mut buf[y * w + x];
            let a = (*p >> 24) as u8;
            if (*p & 0x00FF_FFFF) != 0 && a < 220 {
                let r = ((*p >> 16) & 0xFF) as u8;
                let g = ((*p >> 8) & 0xFF) as u8;
                let b = (*p & 0xFF) as u8;
                let lum = r.max(g).max(b);
                if lum > 40 {
                    *p = premul_bgra(r, g, b, lum.max(220));
                } else if min_alpha > 0 {
                    *p = premul_bgra(11, 14, 20, min_alpha);
                }
            }
        }
    }
}

fn render_layered_hud(hwnd: HWND, st: &HudState) {
    let win_w = (st.target_rect.right - st.target_rect.left).clamp(320, 3840);
    let win_h = (st.target_rect.bottom - st.target_rect.top).clamp(240, 2160);

    let (mode_txt, accent_rgb) = match st.mode {
        InputMode::Joystick => ("VALKYR  ·  JOYSTICK", (16u8, 185u8, 129u8)),
        InputMode::External => ("VALKYR  ·  EXTERNAL KB", (56u8, 189u8, 248u8)),
        InputMode::Manual => ("VALKYR  ·  MANUAL", (156u8, 165u8, 183u8)),
    };
    let status_label = if st.mode == InputMode::Joystick && st.cursor_lock {
        format!("{mode_txt}  ·  AIM LOCK  [~ Unlock]  [F8 Mode]  [F10 HUD]")
    } else {
        format!("{mode_txt}  ·  [F8 Mode]  [F11 Rotate]  [F10 HUD]")
    };

    const BAR_H: i32 = 28;
    const BAR_GAP: i32 = 8;
    const BAR_BAND: i32 = BAR_H + BAR_GAP;

    let draw_keycaps = st.mode == InputMode::Joystick;
    let pill_w = if st.cursor_lock { 468 } else { 392 };

    // Query the monitor work area containing the emulator window so we always place the
    // status pill cleanly OUTSIDE the game display (and never off-screen or behind taskbar).
    let work = unsafe {
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let hmon = MonitorFromRect(&st.target_rect, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        }
    };

    let clamp_x = |x: i32| -> i32 {
        let max_x = (work.right - pill_w - 4).max(work.left + 4);
        x.clamp(work.left + 4, max_x)
    };
    let clamp_y = |y: i32| -> i32 {
        let max_y = (work.bottom - BAR_H - 4).max(work.top + 4);
        y.clamp(work.top + 4, max_y)
    };

    let centered_x = clamp_x(st.target_rect.left + (win_w - pill_w) / 2);

    // Placement priority — strictly OUTSIDE the game viewport:
    // 1. Above the emulator window
    // 2. Below the emulator window
    // 3. To the right of the emulator window (ideal for tall portrait games like Subway Surfers)
    // 4. To the left of the emulator window
    // 5. Fallback only if borderless fullscreen covers the entire monitor
    let (pill_sx, pill_sy) = if st.target_rect.top - BAR_BAND >= work.top {
        (centered_x, st.target_rect.top - BAR_BAND)
    } else if st.target_rect.bottom + BAR_BAND <= work.bottom {
        (centered_x, st.target_rect.bottom + BAR_GAP)
    } else if st.target_rect.right + BAR_GAP + pill_w <= work.right {
        (st.target_rect.right + BAR_GAP, clamp_y(st.target_rect.top + 10))
    } else if st.target_rect.left - BAR_GAP - pill_w >= work.left {
        (
            st.target_rect.left - BAR_GAP - pill_w,
            clamp_y(st.target_rect.top + 10),
        )
    } else {
        (centered_x, work.top + 2)
    };

    // When NOT in Joystick mode (External KB / Manual), size the overlay strictly to the
    // compact floating status pill OUTSIDE the emulator window so zero overlay pixels
    // ever touch the game display (preserves 100% Windows 11 Direct Flip!).
    let (dst_x, dst_y, width, height, pill_x, pill_y, game_offset_x, game_offset_y) =
        if !draw_keycaps {
            (pill_sx, pill_sy, pill_w, BAR_H, 0, 0, 0, 0)
        } else {
            let ux0 = st.target_rect.left.min(pill_sx);
            let uy0 = st.target_rect.top.min(pill_sy);
            let ux1 = st.target_rect.right.max(pill_sx + pill_w);
            let uy1 = st.target_rect.bottom.max(pill_sy + BAR_H);
            (
                ux0,
                uy0,
                (ux1 - ux0).clamp(pill_w, 4096),
                (uy1 - uy0).clamp(BAR_H, 2560),
                pill_sx - ux0,
                pill_sy - uy0,
                st.target_rect.left - ux0,
                st.target_rect.top - uy0,
            )
        };

    let w = width as usize;
    let h = height as usize;

    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return;
        };

        let old_bmp = SelectObject(mem_dc, hbmp.into());
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, w * h);
        pixels.fill(0);

        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let font_sm = CreateFontW(
            -13,
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            FONT_CHARSET(0),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            ANTIALIASED_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        );
        let font_xs = CreateFontW(
            -11,
            0,
            0,
            0,
            FW_MEDIUM.0 as i32,
            0,
            0,
            0,
            FONT_CHARSET(0),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            ANTIALIASED_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        );
        let old_font = SelectObject(mem_dc, font_sm.into());
        SetBkMode(mem_dc, TRANSPARENT);

        // --- 1. External Floating Status Pill (always OUTSIDE the game viewport!) ---
        draw_rounded_box(
            pixels,
            w,
            h,
            pill_x,
            pill_y,
            pill_w,
            BAR_H,
            12,
            (11, 14, 20, 225),
            (accent_rgb.0, accent_rgb.1, accent_rgb.2, 230),
        );
        let mut pill_rc = RECT {
            left: pill_x,
            top: pill_y,
            right: pill_x + pill_w,
            bottom: pill_y + BAR_H,
        };
        SetTextColor(
            mem_dc,
            COLORREF(
                (accent_rgb.0 as u32)
                    | ((accent_rgb.1 as u32) << 8)
                    | ((accent_rgb.2 as u32) << 16),
            ),
        );
        let mut wide: Vec<u16> = status_label.encode_utf16().collect();
        DrawTextW(
            mem_dc,
            &mut wide,
            &mut pill_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        fix_gdi_text_alpha(pixels, w, h, pill_rc, 225);

        // --- 2. Keycap & Joystick Overlays (only in Joystick mode) ---
        if draw_keycaps {
            let content_left = game_offset_x as f32;
            let content_top = game_offset_y as f32 + 32.0;
            let content_h = (win_h as f32 - 32.0).max(100.0);
            let content_w = win_w as f32;

            // WASD Joystick ring
            let jx = (content_left + st.profile.joystick.cx * content_w) as i32;
            let jy = (content_top + st.profile.joystick.cy * content_h) as i32;
            let jr = (st.profile.joystick.radius * content_w).clamp(24.0, 96.0) as i32;
            draw_circle_ring(
                pixels,
                w,
                h,
                jx,
                jy,
                jr,
                (16, 185, 129, 26),
                (16, 185, 129, 170),
            );
            let mut jrc = RECT {
                left: jx - 28,
                top: jy - 10,
                right: jx + 28,
                bottom: jy + 10,
            };
            SetTextColor(mem_dc, COLORREF(0x0081_B910)); // BGR emerald
            let mut jtxt: Vec<u16> = "WASD".encode_utf16().collect();
            DrawTextW(mem_dc, &mut jtxt, &mut jrc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            fix_gdi_text_alpha(pixels, w, h, jrc, 0);

            // Mouse-Look reticle
            if st.profile.mouse_look.enabled {
                let mx = (content_left + st.profile.mouse_look.cx * content_w) as i32;
                let my = (content_top + st.profile.mouse_look.cy * content_h) as i32;
                let col = if st.cursor_lock {
                    (245u8, 158u8, 11u8)
                } else {
                    (232u8, 166u8, 48u8)
                };
                draw_circle_ring(
                    pixels,
                    w,
                    h,
                    mx,
                    my,
                    16,
                    (col.0, col.1, col.2, if st.cursor_lock { 48 } else { 22 }),
                    (col.0, col.1, col.2, 195),
                );
            }

            // Hotkey badges
            let _ = SelectObject(mem_dc, font_xs.into());
            for tap in &st.profile.taps {
                let tx = (content_left + tap.x * content_w) as i32;
                let ty = (content_top + tap.y * content_h) as i32;
                let key_lbl = vk_to_name(tap.vk).unwrap_or_else(|| "?".into());
                let bw = ((key_lbl.len() as i32) * 7 + 16).clamp(28, 60);
                let bh = 22;
                let border = if tap.skill_shot {
                    (56, 189, 248, 210)
                } else {
                    (240, 242, 246, 160)
                };
                draw_rounded_box(
                    pixels,
                    w,
                    h,
                    tx - bw / 2,
                    ty - bh / 2,
                    bw,
                    bh,
                    5,
                    (12, 16, 23, 175),
                    border,
                );
                let mut trc = RECT {
                    left: tx - bw / 2,
                    top: ty - bh / 2,
                    right: tx + bw / 2,
                    bottom: ty + bh / 2,
                };
                SetTextColor(
                    mem_dc,
                    if tap.skill_shot {
                        COLORREF(0x00F8_BD38) // BGR cyan
                    } else {
                        COLORREF(0x00F6_F2F0) // BGR off-white
                    },
                );
                let mut ktxt: Vec<u16> = key_lbl.encode_utf16().collect();
                DrawTextW(mem_dc, &mut ktxt, &mut trc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                fix_gdi_text_alpha(pixels, w, h, trc, 175);
            }
        }

        let dst_pos = POINT { x: dst_x, y: dst_y };
        let src_pos = POINT { x: 0, y: 0 };
        let size = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        let _ = UpdateLayeredWindow(
            hwnd,
            Some(screen_dc),
            Some(&dst_pos),
            Some(&size),
            Some(mem_dc),
            Some(&src_pos),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        let _ = SelectObject(mem_dc, old_font);
        let _ = SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(font_sm.into());
        let _ = DeleteObject(font_xs.into());
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
}
