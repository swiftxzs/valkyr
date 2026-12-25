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
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, ULW_ALPHA,
    UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_core::PCWSTR;

#[derive(Clone)]
pub struct HudState {
    pub visible: bool,
    /// Outer emulator window rect (for placing the floating status pill cleanly outside).
    pub target_rect: RECT,
    /// Exact client-area screen rect of the Android viewport (excludes DWM border & titlebar).
    pub client_rect: RECT,
    /// Monitor DPI of the emulator window (96 = 100%, 144 = 150%, 192 = 200%).
    pub dpi: u32,
    pub mode: InputMode,
    pub cursor_lock: bool,
    pub profile: KeymapProfile,
    /// Content version (incremented on mode/profile/cursor_lock/size/dpi change, NOT pure moves).
    pub content_version: u64,
    /// Position version (incremented whenever window moves or content changes).
    pub version: u64,
}

impl HudState {
    pub fn hidden(profile: KeymapProfile) -> Self {
        Self {
            visible: false,
            target_rect: RECT::default(),
            client_rect: RECT::default(),
            dpi: 96,
            mode: InputMode::Joystick,
            cursor_lock: false,
            profile,
            content_version: 0,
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

struct HudLayout {
    dst_x: i32,
    dst_y: i32,
    width: i32,
    height: i32,
    pill_x: i32,
    pill_y: i32,
    pill_w: i32,
    bar_h: i32,
    client_offset_x: i32,
    client_offset_y: i32,
    client_w: i32,
    client_h: i32,
    dpi_scale: f32,
    draw_keycaps: bool,
}

fn compute_layout(st: &HudState) -> HudLayout {
    let dpi_scale = (st.dpi.max(96) as f32 / 96.0).clamp(1.0, 3.0);
    let win_w = (st.target_rect.right - st.target_rect.left).clamp(320, 7680);
    let bar_h = (28.0 * dpi_scale).round() as i32;
    let bar_gap = (8.0 * dpi_scale).round() as i32;
    let bar_band = bar_h + bar_gap;

    let draw_keycaps = st.mode == InputMode::Joystick;
    let base_pill_w = if st.cursor_lock { 468.0 } else { 392.0 };
    let pill_w = (base_pill_w * dpi_scale).round() as i32;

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
        let max_y = (work.bottom - bar_h - 4).max(work.top + 4);
        y.clamp(work.top + 4, max_y)
    };

    let centered_x = clamp_x(st.target_rect.left + (win_w - pill_w) / 2);

    // Placement priority — strictly OUTSIDE the game viewport:
    let (pill_sx, pill_sy) = if st.target_rect.top - bar_band >= work.top {
        (centered_x, st.target_rect.top - bar_band)
    } else if st.target_rect.bottom + bar_band <= work.bottom {
        (centered_x, st.target_rect.bottom + bar_gap)
    } else if st.target_rect.right + bar_gap + pill_w <= work.right {
        (st.target_rect.right + bar_gap, clamp_y(st.target_rect.top + 10))
    } else if st.target_rect.left - bar_gap - pill_w >= work.left {
        (
            st.target_rect.left - bar_gap - pill_w,
            clamp_y(st.target_rect.top + 10),
        )
    } else {
        (centered_x, work.top + 2)
    };

    let client = if (st.client_rect.right - st.client_rect.left) >= 100
        && (st.client_rect.bottom - st.client_rect.top) >= 100
    {
        st.client_rect
    } else {
        let title_h = (32.0 * dpi_scale).round() as i32;
        RECT {
            left: st.target_rect.left,
            top: st.target_rect.top + title_h,
            right: st.target_rect.right,
            bottom: st.target_rect.bottom,
        }
    };
    let client_w = (client.right - client.left).max(100);
    let client_h = (client.bottom - client.top).max(100);

    if !draw_keycaps {
        HudLayout {
            dst_x: pill_sx,
            dst_y: pill_sy,
            width: pill_w,
            height: bar_h,
            pill_x: 0,
            pill_y: 0,
            pill_w,
            bar_h,
            client_offset_x: 0,
            client_offset_y: 0,
            client_w,
            client_h,
            dpi_scale,
            draw_keycaps,
        }
    } else {
        let ux0 = client.left.min(pill_sx);
        let uy0 = client.top.min(pill_sy);
        let ux1 = client.right.max(pill_sx + pill_w);
        let uy1 = client.bottom.max(pill_sy + bar_h);
        HudLayout {
            dst_x: ux0,
            dst_y: uy0,
            width: (ux1 - ux0).clamp(pill_w, 7680),
            height: (uy1 - uy0).clamp(bar_h, 4320),
            pill_x: pill_sx - ux0,
            pill_y: pill_sy - uy0,
            pill_w,
            bar_h,
            client_offset_x: client.left - ux0,
            client_offset_y: client.top - uy0,
            client_w,
            client_h,
            dpi_scale,
            draw_keycaps,
        }
    }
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
    let mut last_content_ver = u64::MAX;
    let mut last_dims: (i32, i32, i32, i32) = (0, 0, 0, 0); // (w, h, pill_x, pill_y)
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
                let layout = compute_layout(&st);
                let cur_dims = (layout.width, layout.height, layout.pill_x, layout.pill_y);
                let need_full_redraw =
                    !is_shown || st.content_version != last_content_ver || cur_dims != last_dims;
                if need_full_redraw {
                    render_layered_hud(hwnd, &st, &layout);
                    last_content_ver = st.content_version;
                    last_dims = cur_dims;
                } else {
                    // Fast zero-allocation move when only `(dst_x, dst_y)` shifted!
                    let dst_pos = POINT {
                        x: layout.dst_x,
                        y: layout.dst_y,
                    };
                    unsafe {
                        let _ = UpdateLayeredWindow(
                            hwnd,
                            None,
                            Some(&dst_pos),
                            None,
                            None,
                            None,
                            COLORREF(0),
                            None,
                            ULW_ALPHA,
                        );
                    }
                }
                last_ver = st.version;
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

/// Fix GDI `DrawTextW` alpha channel so every painted glyph pixel satisfies premultiplied
/// `AC_SRC_ALPHA` invariants (`R,G,B <= A`) with zero additive fringe artifacts in DWM.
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
                } else {
                    // Never leave non-zero RGB with alpha == 0 on transparent backgrounds!
                    *p = 0;
                }
            }
        }
    }
}

fn render_layered_hud(hwnd: HWND, st: &HudState, layout: &HudLayout) {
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

    let width = layout.width;
    let height = layout.height;
    let w = width as usize;
    let h = height as usize;
    let s = layout.dpi_scale;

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
            -(13.0 * s).round() as i32,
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
            -(11.0 * s).round() as i32,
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
            layout.pill_x,
            layout.pill_y,
            layout.pill_w,
            layout.bar_h,
            (12.0 * s).round() as i32,
            (11, 14, 20, 225),
            (accent_rgb.0, accent_rgb.1, accent_rgb.2, 230),
        );
        let mut pill_rc = RECT {
            left: layout.pill_x,
            top: layout.pill_y,
            right: layout.pill_x + layout.pill_w,
            bottom: layout.pill_y + layout.bar_h,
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

        // --- 2. Keycap & Joystick Overlays (only in Joystick mode, aligned to exact client rect) ---
        if layout.draw_keycaps {
            let content_left = layout.client_offset_x as f32;
            let content_top = layout.client_offset_y as f32;
            let content_w = layout.client_w as f32;
            let content_h = layout.client_h as f32;

            // WASD Joystick ring (true proportional radius without artificial 96px cap)
            let jx = (content_left + st.profile.joystick.cx * content_w) as i32;
            let jy = (content_top + st.profile.joystick.cy * content_h) as i32;
            let jr = (st.profile.joystick.radius * content_w)
                .clamp(24.0 * s, (content_w.min(content_h) * 0.35).max(32.0 * s))
                as i32;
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
            let jhalf_w = (30.0 * s).round() as i32;
            let jhalf_h = (11.0 * s).round() as i32;
            let mut jrc = RECT {
                left: jx - jhalf_w,
                top: jy - jhalf_h,
                right: jx + jhalf_w,
                bottom: jy + jhalf_h,
            };
            SetTextColor(mem_dc, COLORREF(0x0081_B910)); // BGR emerald
            let mut jtxt: Vec<u16> = "WASD".encode_utf16().collect();
            DrawTextW(
                mem_dc,
                &mut jtxt,
                &mut jrc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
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
                    (16.0 * s).round() as i32,
                    (col.0, col.1, col.2, if st.cursor_lock { 48 } else { 22 }),
                    (col.0, col.1, col.2, 195),
                );
            }

            // Hotkey badges (HiDPI scaled)
            let _ = SelectObject(mem_dc, font_xs.into());
            let bh = (22.0 * s).round() as i32;
            let brad = (5.0 * s).round() as i32;
            for tap in &st.profile.taps {
                let tx = (content_left + tap.x * content_w) as i32;
                let ty = (content_top + tap.y * content_h) as i32;
                let key_lbl = vk_to_name(tap.vk).unwrap_or_else(|| "?".into());
                let bw = (((key_lbl.len() as f32) * 7.0 + 16.0) * s)
                    .clamp(28.0 * s, 68.0 * s) as i32;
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
                    brad,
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
                DrawTextW(
                    mem_dc,
                    &mut ktxt,
                    &mut trc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                fix_gdi_text_alpha(pixels, w, h, trc, 175);
            }
        }

        let dst_pos = POINT {
            x: layout.dst_x,
            y: layout.dst_y,
        };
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
