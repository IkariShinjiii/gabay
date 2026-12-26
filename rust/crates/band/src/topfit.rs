//! Windows already open when the band arrives (TopFit in nativeSource.ts): they move below the band, and back up when it goes.
//! Windows fit new and maximized windows below an app bar, but one already snapped or placed at the top stays put, under the band.
use crate::geom::{self, Rect};
use std::ffi::c_void;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTONULL};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, IsZoomed, SetWindowPos, GWL_EXSTYLE, GWL_STYLE, GW_OWNER, SET_WINDOW_POS_FLAGS,
};

/// No z-order change, no activation, and asynchronous so a hung app can't hold the band up; owner order kept.
const SWP_FLAGS: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(0x0004 | 0x0010 | 0x0200 | 0x4000);

pub fn from_win(r: RECT) -> Rect {
    Rect { l: r.left, t: r.top, r: r.right, b: r.bottom }
}

pub fn to_win(r: Rect) -> RECT {
    RECT { left: r.l, top: r.t, right: r.r, bottom: r.b }
}

/// The band now takes the monitor's top down to band_bottom: windows whose top is under it start below it.
pub fn down(hmon: HMONITOR, mon: Rect, band_bottom: i32, skip1: u32, skip2: u32) -> usize {
    windows_of(hmon, skip1, skip2).into_iter().filter(|&h| down_one(h, mon, band_bottom)).count()
}

/// A window that just appeared or came back from minimized: the same, for that window alone.
pub fn arrived(h: HWND, hmon: HMONITOR, mon: Rect, band_bottom: i32, skip1: u32, skip2: u32) -> bool {
    eligible(h, hmon, skip1, skip2) && down_one(h, mon, band_bottom)
}

/// The band that ended at band_bottom has gone: windows that start exactly there go back up to the usable top.
pub fn up(hmon: HMONITOR, band_bottom: i32, work_top: i32, skip1: u32, skip2: u32) -> usize {
    if work_top >= band_bottom {
        return 0; // the space hasn't come back (yet)
    }
    let mut n = 0;
    for h in windows_of(hmon, skip1, skip2) {
        let (win, frame) = rects(h);
        if !geom::is_up_candidate(frame, band_bottom) {
            continue;
        }
        top_to(h, win, frame, work_top);
        n += 1;
    }
    n
}

/// An app window on the monitor: visible, not minimized, unowned, a title bar or sizing border, not cloaked.
fn eligible(h: HWND, hmon: HMONITOR, skip1: u32, skip2: u32) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return false;
        }
    }
    // owned windows are dialogs: they go with their owner
    if matches!(unsafe { GetWindow(h, GW_OWNER) }, Ok(owner) if !owner.0.is_null()) {
        return false;
    }
    let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
    let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
    if !geom::style_ok(style, ex) {
        return false;
    }
    let mut cloaked = 0i32;
    let cloak = unsafe {
        DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut i32 as *mut c_void, 4)
    };
    if cloak.is_ok() && cloaked != 0 {
        return false; // on another desktop
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if !geom::pid_ok(pid, skip1, skip2) {
        return false;
    }
    // MONITOR_DEFAULTTONULL: mostly on another screen
    if unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONULL) } != hmon {
        return false;
    }
    geom::class_ok(&class_of(h))
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

struct Scan {
    hmon: HMONITOR,
    skip1: u32,
    skip2: u32,
    found: Vec<HWND>,
}

unsafe extern "system" fn scan_proc(h: HWND, l: LPARAM) -> BOOL {
    let scan = unsafe { &mut *(l.0 as *mut Scan) };
    if eligible(h, scan.hmon, scan.skip1, scan.skip2) {
        scan.found.push(h);
    }
    BOOL(1)
}

/// The eligible windows on the monitor, listed before any of them moves.
fn windows_of(hmon: HMONITOR, skip1: u32, skip2: u32) -> Vec<HWND> {
    let mut scan = Scan { hmon, skip1, skip2, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(scan_proc), LPARAM(&mut scan as *mut Scan as isize));
    }
    scan.found
}

/// The window's full rect, and its visible frame (without the invisible resize borders).
fn rects(h: HWND) -> (Rect, Rect) {
    let mut win = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut win);
    }
    let mut frame = RECT::default();
    let got = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if got.is_err() {
        frame = win;
    }
    (from_win(win), from_win(frame))
}

/// One window: if its top is under the band (and it isn't full screen or mostly inside the band), it starts below it.
fn down_one(h: HWND, mon: Rect, band_bottom: i32) -> bool {
    let (win, frame) = rects(h);
    let zoomed = unsafe { IsZoomed(h) }.as_bool();
    if !geom::should_fit_below(frame, mon, band_bottom, zoomed) {
        return false;
    }
    top_to(h, win, frame, band_bottom);
    true
}

fn top_to(h: HWND, win: Rect, frame: Rect, y: i32) {
    let (x, top, w, height) = geom::top_moved(win, frame.t, y);
    unsafe {
        let _ = SetWindowPos(h, None, x, top, w, height, SWP_FLAGS);
    }
}
