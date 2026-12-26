//! The 400 ms watch: full screen, a windowed game that is aiming, the Start menu, and smart hide's cover strip.
use crate::{lock, STOPPED};
use common::{class_of, pid_of, self_pid, send, FS_ACTIVE};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Mutex;
use std::time::Duration;
use windows::core::BOOL;
use windows::Win32::Foundation::{FALSE, HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClipCursor, GetCursorInfo, GetDesktopWindow, GetForegroundWindow, GetShellWindow,
    GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, CURSORINFO, GWL_STYLE,
};

/// Smart hide's strip: the screen rectangle to watch, whether it is on, and the last answer sent.
struct Cover {
    on: bool,
    rect: [i32; 4],
    last: Option<String>,
}

static COVER: Mutex<Cover> = Mutex::new(Cover { on: false, rect: [0; 4], last: None });

/// Answers "cover off", or "cover L T R B" (true, false, or null for bad numbers).
pub(crate) fn cover(arg: &str) -> String {
    if arg == "off" {
        lock(&COVER).on = false;
        return "true".into();
    }
    let parts: Vec<&str> = arg.split(' ').collect();
    if parts.len() != 4 {
        return "false".into();
    }
    let nums: Result<Vec<i32>, _> = parts.iter().map(|s| s.parse::<i32>()).collect();
    let Ok(n) = nums else { return "null".into() };
    let mut c = lock(&COVER);
    c.rect = [n[0], n[1], n[2], n[3]];
    c.last = None;
    c.on = true;
    "true".into()
}

/// The watch loop: one pass every 400 ms until stop().
pub(crate) fn main_loop() {
    let mut last: Option<String> = None;
    while !STOPPED.load(Relaxed) {
        crate::startmenu::check();
        // None: Gabay itself is in front, so the last answer stands.
        if let Some(now) = full_screen() {
            FS_ACTIVE.store(now.starts_with("fs 1"), Relaxed);
            if last.as_deref() != Some(now.as_str()) {
                send(&now);
                last = Some(now);
            }
        }
        let (on, rect) = {
            let c = lock(&COVER);
            (c.on, c.rect)
        };
        if on {
            let cv = cover_now(rect_of(rect));
            let mut c = lock(&COVER);
            if c.on && c.last.as_deref() != Some(cv) {
                send(cv);
                c.last = Some(cv.into());
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

fn rect_of(r: [i32; 4]) -> RECT {
    RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] }
}

/// "fs 0", "fs 0 1" (a windowed game is aiming), "fs 1 L T R B C" (C: the pointer is held), or None for Gabay.
fn full_screen() -> Option<String> {
    let r = full_screen_only();
    if r.as_deref() == Some("fs 0") && windowed_game_aiming() {
        return Some("fs 0 1".into());
    }
    r
}

fn full_screen_only() -> Option<String> {
    let off = || Some("fs 0".to_string());
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() || h == GetShellWindow() || h == GetDesktopWindow() || !IsWindowVisible(h).as_bool() {
            return off();
        }
        let pid = pid_of(h);
        if pid == self_pid() {
            return None;
        }
        // Start (or its search) over the game: the game isn't in front now.
        if crate::startmenu::is_start_pid(pid) {
            return off();
        }
        if matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return off();
        }
        // A window with a title bar is not full screen.
        if GetWindowLongW(h, GWL_STYLE) & 0x00C0_0000 == 0x00C0_0000 {
            return off();
        }
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_err() {
            return off();
        }
        let Some(mi) = monitor_info(h) else { return off() };
        let m = mi.rcMonitor;
        if r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom {
            let held = mouse_captured(&m);
            Some(format!("fs 1 {} {} {} {} {}", m.left, m.top, m.right, m.bottom, held as u8))
        } else {
            off()
        }
    }
}

/// The monitor the window is on, or None when Windows won't say.
fn monitor_info(h: HWND) -> Option<MONITORINFO> {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let ok = unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi) };
    ok.as_bool().then_some(mi)
}

/// The pointer is hidden (ShowCursor(false), or SetCursor(NULL) as most games do).
fn cursor_hidden() -> bool {
    let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    let got = unsafe { GetCursorInfo(&mut ci).is_ok() };
    got && (ci.flags.0 & 1 == 0 || ci.hCursor.0.is_null())
}

/// The pointer is locked to less than the monitor.
fn clip_narrower(m: &RECT) -> bool {
    let mut c = RECT::default();
    let got = unsafe { GetClipCursor(&mut c).is_ok() };
    got && c.right - c.left > 0 && (c.left > m.left || c.top > m.top || c.right < m.right || c.bottom < m.bottom)
}

/// A game holds the mouse: its pointer is hidden or locked. Its "pointer" then drifts to the screen edges
/// as the player looks around, which must not count as pointing at the notch.
fn mouse_captured(m: &RECT) -> bool {
    cursor_hidden() || clip_narrower(m)
}

/// A game in a regular window that is aiming: hidden and locked to its window.
fn windowed_game_aiming() -> bool {
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() || h == GetShellWindow() || h == GetDesktopWindow() || pid_of(h) == self_pid() {
            return false;
        }
        match monitor_info(h) {
            Some(mi) => cursor_hidden() && clip_narrower(&mi.rcMonitor),
            None => false,
        }
    }
}

/// Whether a window's frame touches the strip n (half-open edges, as the frame sits beside the strip).
pub(crate) fn touches(f: &RECT, n: &RECT) -> bool {
    !(f.right <= n.left || f.left >= n.right || f.bottom <= n.top || f.top >= n.bottom)
}

/// "cover 1" when a listed window of another app is under the strip, else "cover 0".
fn cover_now(n: RECT) -> &'static str {
    let mut hit = Hit { strip: n, hit: false };
    unsafe {
        let _ = EnumWindows(Some(cover_cb), LPARAM(&mut hit as *mut Hit as isize));
    }
    if hit.hit { "cover 1" } else { "cover 0" }
}

struct Hit {
    strip: RECT,
    hit: bool,
}

unsafe extern "system" fn cover_cb(h: HWND, l: LPARAM) -> BOOL {
    let hit = unsafe { &mut *(l.0 as *mut Hit) };
    if unsafe { IsIconic(h).as_bool() } || !crate::winenum::listable(h) {
        return TRUE;
    }
    if pid_of(h) == self_pid() {
        return TRUE;
    }
    // The visible frame, not the invisible resize border.
    let mut f = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut f as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() && unsafe { GetWindowRect(h, &mut f).is_err() } {
        return TRUE;
    }
    if !touches(&f, &hit.strip) {
        return TRUE;
    }
    hit.hit = true;
    FALSE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rt: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: rt, bottom: b }
    }

    #[test]
    fn strip_overlap() {
        let strip = r(100, 0, 200, 30);
        assert!(touches(&r(150, 0, 300, 100), &strip));
        // Touching an edge is not overlapping.
        assert!(!touches(&r(200, 0, 300, 100), &strip));
        assert!(!touches(&r(0, 30, 300, 100), &strip));
        assert!(!touches(&r(0, 0, 100, 30), &strip));
    }

    #[test]
    fn cover_args() {
        assert_eq!(cover("off"), "true");
        assert_eq!(cover("1 2 3"), "false");
        assert_eq!(cover("1 2 x 4"), "null");
        assert_eq!(cover("0 0 100 30"), "true");
        lock(&COVER).on = false;
    }
}
