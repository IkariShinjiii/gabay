//! Focus, paste-on-click, close and minimize for one window, and the clipboard checks that paste relies on.
use crate::keys::key;
use crate::winenum::listable;
use common::{pid_of, self_pid};
use std::thread::sleep;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, KEYEVENTF_KEYUP};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, PostMessageW, SetForegroundWindow, SetWindowLongW, ShowWindow, ShowWindowAsync,
    GWL_EXSTYLE, GW_HWNDNEXT, SW_MINIMIZE, SW_RESTORE, WM_CLOSE,
};

const WS_EX_TOOLWINDOW: i32 = 0x80;
const WS_EX_APPWINDOW: i32 = 0x0004_0000;

/// Brings a window to the front. Windows only lets the foreground app hand focus over, so Gabay (which is
/// in front when this runs) joins the input queue of the current foreground thread for the call. If that is
/// refused and alt_tap is set, a synthetic Alt tap lifts the lock; paste never uses that.
pub(crate) fn focus(h: HWND, alt_tap: bool, own: bool) -> bool {
    unsafe {
        if !IsWindow(Some(h)).as_bool() || (!own && !listable(h)) {
            return false;
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let mut dummy = 0u32;
        let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut dummy));
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let mut ok = SetForegroundWindow(h).as_bool();
        let _ = BringWindowToTop(h);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        if alt_tap && (!ok || GetForegroundWindow() != h) {
            key(0x12, 0); // Alt down
            key(0x12, KEYEVENTF_KEYUP.0);
            ok = SetForegroundWindow(h).as_bool();
        }
        ok
    }
}

/// Focus for one of Gabay's own windows (its pid is checked by the caller).
pub(crate) fn own_focus(h: HWND) -> bool {
    let mut pid = 0u32;
    unsafe {
        IsWindow(Some(h)).as_bool()
            && GetWindowThreadProcessId(h, Some(&mut pid)) != 0
            && pid == self_pid()
            && focus(h, true, true)
    }
}

/// Gabay's own overlay windows get the tool-window style, so Alt+Tab doesn't list them. Gabay's own windows only.
pub(crate) fn toolwin(h: HWND) -> bool {
    unsafe {
        let mut pid = 0u32;
        if h.0.is_null() || !IsWindow(Some(h)).as_bool() || GetWindowThreadProcessId(h, Some(&mut pid)) == 0 {
            return false;
        }
        if pid != self_pid() {
            return false;
        }
        let ex = GetWindowLongW(h, GWL_EXSTYLE);
        if (ex & WS_EX_TOOLWINDOW) == 0 {
            // Skipping the taskbar only drops its button; WS_EX_APPWINDOW would bring it back.
            SetWindowLongW(h, GWL_EXSTYLE, (ex | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW);
        }
        true
    }
}

/// Asks a listed window to close, as its close button would.
pub(crate) fn close(h: HWND) -> bool {
    unsafe {
        IsWindow(Some(h)).as_bool()
            && listable(h)
            && PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok()
    }
}

/// Minimizes a listed window.
pub(crate) fn minimize(h: HWND) -> bool {
    unsafe { IsWindow(Some(h)).as_bool() && listable(h) && ShowWindowAsync(h, SW_MINIMIZE).as_bool() }
}

/// Shift, Ctrl, Alt or Win is down (either side).
pub(crate) fn modifier_held() -> bool {
    [0x10, 0x11, 0x12, 0x5B, 0x5C]
        .iter()
        .any(|&vk| (unsafe { GetAsyncKeyState(vk) } as u16) & 0x8000 != 0)
}

/// Ctrl+V goes to the window the user was in before Gabay came up: the one just under Gabay in the z-order
/// (or the foreground window when Gabay is not in front). Only on a click.
pub(crate) fn paste() -> bool {
    // Keys sent while the user still holds a modifier come out as another shortcut: wait briefly, else skip.
    for _ in 0..10 {
        if !modifier_held() {
            break;
        }
        sleep(Duration::from_millis(50));
    }
    if modifier_held() {
        return false;
    }
    let target = paste_target();
    // Only send the keys once the target really is the foreground window; no fallback that could hit another.
    if target.0.is_null() || !focus(target, false, false) || unsafe { GetForegroundWindow() } != target {
        return false;
    }
    sleep(Duration::from_millis(60)); // let the window take the focus before the keys arrive
    if modifier_held() {
        return false;
    }
    key(0x11, 0); // Ctrl down
    key(0x56, 0); // V down
    key(0x56, KEYEVENTF_KEYUP.0);
    key(0x11, KEYEVENTF_KEYUP.0);
    true
}

/// The window to paste into: the foreground one, or, when that is Gabay, the first listable window below it.
fn paste_target() -> HWND {
    unsafe {
        let fg = GetForegroundWindow();
        if pid_of(fg) != self_pid() {
            return fg;
        }
        let mut w = GetWindow(fg, GW_HWNDNEXT).unwrap_or_default();
        while !w.0.is_null() {
            // A minimized window is not picked: focus would restore it.
            if pid_of(w) != self_pid() && IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() && listable(w) {
                return w;
            }
            w = GetWindow(w, GW_HWNDNEXT).unwrap_or_default();
        }
        HWND(std::ptr::null_mut())
    }
}

/// Whether the clipboard may be kept in history: not when it is marked excluded or the flag says no.
pub(crate) fn clip_ok() -> bool {
    unsafe {
        let excluded = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if IsClipboardFormatAvailable(excluded).is_ok() {
            return false;
        }
        let can = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if IsClipboardFormatAvailable(can).is_err() {
            return true;
        }
        let mut opened = false;
        for i in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            if i < 4 {
                sleep(Duration::from_millis(20));
            }
        }
        if !opened {
            return false;
        }
        let ok = include_flag(can);
        let _ = CloseClipboard();
        ok
    }
}

/// Reads the DWORD flag of a clipboard format. The clipboard is open.
unsafe fn include_flag(fmt: u32) -> bool {
    let Ok(h) = (unsafe { GetClipboardData(fmt) }) else { return false };
    if h.0.is_null() {
        return false;
    }
    let mem = HGLOBAL(h.0);
    let p = unsafe { GlobalLock(mem) } as *const u8;
    if p.is_null() {
        return false;
    }
    // Another app wrote this data: read it only when it is big enough for the flag.
    let v = unsafe { GlobalSize(mem) } >= 4 && unsafe { std::ptr::read_unaligned(p as *const i32) } != 0;
    let _ = unsafe { GlobalUnlock(mem) };
    v
}

/// The clipboard's change counter, as a decimal string.
pub(crate) fn clip_seq() -> String {
    let seq = unsafe { GetClipboardSequenceNumber() };
    seq.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_window_is_refused_before_anything_changes() {
        // Refused by the IsWindow check: no focus change, no key is sent.
        assert!(!focus(HWND(std::ptr::null_mut()), true, true));
        assert!(!toolwin(HWND(std::ptr::null_mut())));
    }
}
