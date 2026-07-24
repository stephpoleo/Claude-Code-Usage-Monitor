//! Statistics dashboard — a standalone popup window (not embedded in the
//! taskbar) that shows the KPIs derived from local Claude Code transcripts:
//! plan, time-to-reset, cost/ROI, burn rate, cost rate, per-model
//! distribution, and a GitHub-style activity heatmap.
//!
//! Labels here are intentionally English for now; the taskbar widget itself is
//! fully localized. The heavy data work lives in `usage_log.rs`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::native_interop::{self, Color};
use crate::usage_log;
use crate::window;

/// Monthly subscription price used as the ROI denominator (Claude Max base).
const MONTHLY_PRICE_USD: f64 = 100.0;

const TIMER_REFRESH: usize = 1;

const PANEL_W: i32 = 640;
const PANEL_H: i32 = 880;
const MARGIN: i32 = 26;

/// HWND (as isize) of the open panel, or None when closed.
static PANEL_HWND: Mutex<Option<isize>> = Mutex::new(None);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

const CLASS_NAME: &str = "ClaudeCodeUsageDashboard";

/// Open the dashboard, or bring it to the front if already open.
pub fn show() {
    if let Some(existing) = *PANEL_HWND.lock().unwrap() {
        let hwnd = HWND(existing as *mut _);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }

    unsafe {
        let hinstance = match GetModuleHandleW(PCWSTR::null()) {
            Ok(h) => h,
            Err(_) => return,
        };

        if !CLASS_REGISTERED.swap(true, Ordering::SeqCst) {
            let class_wide = native_interop::wide_str(CLASS_NAME);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: HINSTANCE(hinstance.0),
                hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR::from_raw(class_wide.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
        }

        let class_wide = native_interop::wide_str(CLASS_NAME);
        let title = native_interop::wide_str("Claude Usage Dashboard");
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class_wide.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            PANEL_W,
            PANEL_H,
            HWND::default(),
            HMENU::default(),
            HINSTANCE(hinstance.0),
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        *PANEL_HWND.lock().unwrap() = Some(hwnd.0 as isize);
        SetTimer(hwnd, TIMER_REFRESH, 5000, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint(hdc, hwnd);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            if wparam.0 == TIMER_REFRESH {
                let _ = InvalidateRect(hwnd, None, true);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_REFRESH);
            *PANEL_HWND.lock().unwrap() = None;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct Theme {
    bg: Color,
    text: Color,
    dim: Color,
    accent: Color,
    track: Color,
}

fn theme() -> Theme {
    if crate::theme::is_dark_mode() {
        Theme {
            bg: Color::from_hex("#1E1E1E"),
            text: Color::from_hex("#E6E6E6"),
            dim: Color::from_hex("#9A9A9A"),
            accent: Color::from_hex("#D97757"),
            track: Color::from_hex("#3A3A3A"),
        }
    } else {
        Theme {
            bg: Color::from_hex("#F5F5F3"),
            text: Color::from_hex("#202020"),
            dim: Color::from_hex("#707070"),
            accent: Color::from_hex("#D97757"),
            track: Color::from_hex("#DCDCDC"),
        }
    }
}

fn paint(hdc: HDC, hwnd: HWND) {
    let th = theme();
    let now = SystemTime::now();
    let stats = usage_log::compute_stats(now);
    let month_start = start_of_month(now);
    let cost_mtd = usage_log::cost_since(month_start);
    let usage = window::current_app_usage();

    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);

        // Background.
        let bg_brush = CreateSolidBrush(COLORREF(th.bg.to_colorref()));
        FillRect(hdc, &client, bg_brush);
        let _ = DeleteObject(bg_brush);

        SetBkMode(hdc, TRANSPARENT);

        let title_font = create_font(-28, FW_SEMIBOLD.0 as i32);
        let head_font = create_font(-18, FW_SEMIBOLD.0 as i32);
        let body_font = create_font(-16, FW_NORMAL.0 as i32);

        let x = MARGIN;
        let w = (client.right - client.left).max(PANEL_W) - 2 * MARGIN;
        let mut y = 18;

        // Title.
        select_and_draw(hdc, title_font, &th.text, x, &mut y, 40, "Usage Dashboard", DT_LEFT);

        // Plan.
        let plan = format!(
            "Plan: Claude Max — ${:.0}/mo{}",
            MONTHLY_PRICE_USD,
            configured_model()
                .map(|m| format!("  ·  {m}"))
                .unwrap_or_default()
        );
        select_and_draw(hdc, body_font, &th.dim, x, &mut y, 28, &plan, DT_LEFT);
        y += 8;

        // Time to reset.
        select_and_draw(hdc, head_font, &th.text, x, &mut y, 30, "Time to reset", DT_LEFT);
        let (session_reset, weekly_reset) = match usage.as_ref().and_then(|u| u.claude_code.as_ref())
        {
            Some(d) => (d.session.resets_at, d.weekly.resets_at),
            None => (None, None),
        };
        kv(
            hdc,
            body_font,
            &th,
            x,
            w,
            &mut y,
            "5h window",
            &fmt_remaining(session_reset, now),
        );
        kv(
            hdc,
            body_font,
            &th,
            x,
            w,
            &mut y,
            "7d window",
            &fmt_remaining(weekly_reset, now),
        );
        y += 10;

        // Rates.
        select_and_draw(hdc, head_font, &th.text, x, &mut y, 30, "Live rates (last hour)", DT_LEFT);
        kv(
            hdc,
            body_font,
            &th,
            x,
            w,
            &mut y,
            "Burn rate",
            &format!("{:.0} tok/min", stats.burn_rate_tokens_per_min),
        );
        kv(
            hdc,
            body_font,
            &th,
            x,
            w,
            &mut y,
            "Cost rate",
            &format!("${:.4}/min", stats.cost_rate_usd_per_min),
        );
        kv(
            hdc,
            body_font,
            &th,
            x,
            w,
            &mut y,
            "Cost (1h)",
            &format!("${:.2}", stats.cost_window),
        );
        y += 10;

        // ROI (month to date).
        select_and_draw(hdc, head_font, &th.text, x, &mut y, 30, "Value recovered (this month)", DT_LEFT);
        let roi = if MONTHLY_PRICE_USD > 0.0 {
            (cost_mtd / MONTHLY_PRICE_USD).min(9.99)
        } else {
            0.0
        };
        kv(
            hdc,
            body_font,
            &th,
            x,
            w,
            &mut y,
            "API-equivalent",
            &format!("${:.2} of ${:.0}  ({:.0}%)", cost_mtd, MONTHLY_PRICE_USD, roi * 100.0),
        );
        draw_bar(hdc, x, y, w, 14, roi.min(1.0), &th.accent, &th.track);
        y += 28;

        // Model distribution.
        select_and_draw(hdc, head_font, &th.text, x, &mut y, 30, "Model distribution (last hour)", DT_LEFT);
        if stats.model_distribution.is_empty() {
            select_and_draw(hdc, body_font, &th.dim, x, &mut y, 26, "No recent activity.", DT_LEFT);
        } else {
            for m in stats.model_distribution.iter().take(6) {
                let marker = if crate::pricing::price_for(&m.model).known {
                    ""
                } else {
                    "  (no pricing)"
                };
                let label = format!(
                    "{}  ·  {:.0}%  ·  ${:.2}{}",
                    short_model(&m.model),
                    m.share * 100.0,
                    m.cost,
                    marker
                );
                select_and_draw(hdc, body_font, &th.text, x, &mut y, 22, &label, DT_LEFT);
                draw_bar(hdc, x, y, w, 10, m.share, &th.accent, &th.track);
                y += 20;
            }
        }
        y += 12;

        // Activity heatmap.
        select_and_draw(hdc, head_font, &th.text, x, &mut y, 30, "Activity", DT_LEFT);
        draw_heatmap(hdc, x, y, w, now, &th);

        // Deselect our fonts (select a stock font) before deleting them.
        SelectObject(hdc, GetStockObject(SYSTEM_FONT));
        let _ = DeleteObject(title_font);
        let _ = DeleteObject(head_font);
        let _ = DeleteObject(body_font);
    }
}

/// Draw a "label ......... value" row (label left, value right).
#[allow(clippy::too_many_arguments)]
fn kv(hdc: HDC, font: HFONT, th: &Theme, x: i32, w: i32, y: &mut i32, label: &str, value: &str) {
    unsafe {
        select_object_font(hdc, HGDIOBJ(font.0));
        draw_text(hdc, &th.dim, x, *y, w, 24, label, DT_LEFT);
        draw_text(hdc, &th.text, x, *y, w, 24, value, DT_RIGHT);
    }
    *y += 24;
}

/// Select `font`, draw `text` in a row of `height`, advance `*y`.
#[allow(clippy::too_many_arguments)]
fn select_and_draw(
    hdc: HDC,
    font: HFONT,
    color: &Color,
    x: i32,
    y: &mut i32,
    height: i32,
    text: &str,
    flags: DRAW_TEXT_FORMAT,
) {
    unsafe {
        select_object_font(hdc, HGDIOBJ(font.0));
        draw_text(hdc, color, x, *y, PANEL_W - 2 * MARGIN, height, text, flags);
    }
    *y += height;
}

unsafe fn draw_text(
    hdc: HDC,
    color: &Color,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    text: &str,
    flags: DRAW_TEXT_FORMAT,
) {
    SetTextColor(hdc, COLORREF(color.to_colorref()));
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    DrawTextW(hdc, &mut wide, &mut rect, flags | DT_VCENTER | DT_SINGLELINE);
}

unsafe fn select_object_font(hdc: HDC, obj: HGDIOBJ) {
    if !obj.0.is_null() {
        SelectObject(hdc, obj);
    }
}

fn draw_bar(hdc: HDC, x: i32, y: i32, w: i32, h: i32, fill: f64, accent: &Color, track: &Color) {
    unsafe {
        let track_rect = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        let track_brush = CreateSolidBrush(COLORREF(track.to_colorref()));
        FillRect(hdc, &track_rect, track_brush);
        let _ = DeleteObject(track_brush);

        let filled = (w as f64 * fill.clamp(0.0, 1.0)).round() as i32;
        if filled > 0 {
            let fill_rect = RECT {
                left: x,
                top: y,
                right: x + filled,
                bottom: y + h,
            };
            let fill_brush = CreateSolidBrush(COLORREF(accent.to_colorref()));
            FillRect(hdc, &fill_rect, fill_brush);
            let _ = DeleteObject(fill_brush);
        }
    }
}

fn draw_heatmap(hdc: HDC, x: i32, y: i32, avail_w: i32, now: SystemTime, th: &Theme) {
    let cell = 13;
    let gap = 3;
    // Show as many weeks as fit the available width, capped at ~1 year.
    let weeks = (((avail_w + gap) / (cell + gap)).max(1)).min(53);

    let now_secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let today = now_secs / 86400;
    let today_wd = weekday(today);
    // Sunday of the leftmost column.
    let grid_start = today - today_wd - (weeks as i64 - 1) * 7;

    // Build a day-number -> count map from the pre-aggregated cache.
    let mut counts: std::collections::HashMap<i64, u64> = std::collections::HashMap::new();
    let mut max_count = 1u64;
    for day in usage_log::daily_activity() {
        if let Some((yy, mm, dd)) = parse_ymd(&day.date) {
            let dn = ymd_to_days(yy, mm, dd);
            counts.insert(dn, day.message_count);
            max_count = max_count.max(day.message_count);
        }
    }

    unsafe {
        for dn in grid_start..=today {
            let col = ((dn - grid_start) / 7) as i32;
            let row = weekday(dn) as i32;
            let count = counts.get(&dn).copied().unwrap_or(0);
            let color = heatmap_color(count, max_count, th);
            let cx = x + col * (cell + gap);
            let cy = y + row * (cell + gap);
            let rect = RECT {
                left: cx,
                top: cy,
                right: cx + cell,
                bottom: cy + cell,
            };
            let brush = CreateSolidBrush(COLORREF(color.to_colorref()));
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush);
        }
    }
}

fn heatmap_color(count: u64, max: u64, th: &Theme) -> Color {
    if count == 0 {
        return th.track;
    }
    // Four intensity buckets interpolating track -> accent.
    let ratio = (count as f64 / max as f64).clamp(0.05, 1.0);
    let t = 0.3 + 0.7 * ratio;
    lerp(&th.track, &th.accent, t)
}

fn lerp(a: &Color, b: &Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::new(
        (a.r as f64 + (b.r as f64 - a.r as f64) * t).round() as u8,
        (a.g as f64 + (b.g as f64 - a.g as f64) * t).round() as u8,
        (a.b as f64 + (b.b as f64 - a.b as f64) * t).round() as u8,
    )
}

fn create_font(height: i32, weight: i32) -> HFONT {
    let name = native_interop::wide_str("Segoe UI");
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_TT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR::from_raw(name.as_ptr()),
        )
    }
}

/// Read the configured default model from `~/.claude/settings.json`.
fn configured_model() -> Option<String> {
    #[derive(serde::Deserialize)]
    struct S {
        model: Option<String>,
    }
    let path = dirs::home_dir()?.join(".claude").join("settings.json");
    let content = std::fs::read_to_string(path).ok()?;
    let s: S = serde_json::from_str(&content).ok()?;
    s.model
}

fn short_model(model: &str) -> String {
    model.trim_start_matches("claude-").to_string()
}

fn fmt_remaining(reset: Option<SystemTime>, now: SystemTime) -> String {
    let Some(reset) = reset else {
        return "—".to_string();
    };
    let secs = match reset.duration_since(now) {
        Ok(d) => d.as_secs(),
        Err(_) => return "now".to_string(),
    };
    if secs >= 86400 {
        format!("{}d {}h", secs / 86400, (secs % 86400) / 3600)
    } else if secs >= 3600 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{}s", secs)
    }
}

fn start_of_month(now: SystemTime) -> SystemTime {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, _) = days_to_ymd(secs / 86400);
    let start_days = ymd_to_days(y, m, 1);
    UNIX_EPOCH + Duration::from_secs((start_days.max(0) as u64) * 86400)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 => 31,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        3 => 31,
        4 => 30,
        5 => 31,
        6 => 30,
        7 => 31,
        8 => 31,
        9 => 30,
        10 => 31,
        11 => 30,
        _ => 31,
    }
}

/// Days since the Unix epoch for a civil date.
fn ymd_to_days(y: i64, m: i64, d: i64) -> i64 {
    let mut days = 0i64;
    for yy in 1970..y {
        days += if is_leap(yy) { 366 } else { 365 };
    }
    for mm in 1..m {
        days += days_in_month(y, mm);
    }
    days + (d - 1)
}

fn days_to_ymd(mut days: i64) -> (i64, i64, i64) {
    let mut y = 1970;
    loop {
        let dy = if is_leap(y) { 366 } else { 365 };
        if days >= dy {
            days -= dy;
            y += 1;
        } else {
            break;
        }
    }
    let mut m = 1;
    loop {
        let dm = days_in_month(y, m);
        if days >= dm {
            days -= dm;
            m += 1;
        } else {
            break;
        }
    }
    (y, m, days + 1)
}

/// Weekday with Sunday = 0 (1970-01-01 was a Thursday).
fn weekday(day_number: i64) -> i64 {
    ((day_number + 4) % 7 + 7) % 7
}

fn parse_ymd(s: &str) -> Option<(i64, i64, i64)> {
    let mut it = s.split('-');
    let y = it.next()?.parse().ok()?;
    let m = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    Some((y, m, d))
}
