//! The open-window list: which windows the taskbar would show, and the JSON the helper sends back.
use common::{class_of, pid_of, proc_path, self_pid};
use std::ffi::c_void;
use windows::core::BOOL;
use windows::Win32::Foundation::{FALSE, HWND, LPARAM, TRUE};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW, IsIconic,
    IsWindowVisible, GWL_EXSTYLE, GW_OWNER,
};

const WS_EX_TOOLWINDOW: i32 = 0x80;

/// Taskbar rules: visible, unowned, not a tool window, not cloaked (another desktop, a suspended Store app), titled.
pub(crate) fn listable(h: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() || !GetWindow(h, GW_OWNER).unwrap_or_default().0.is_null() {
            return false; // owned popups belong to their owner
        }
        if GetWindowLongW(h, GWL_EXSTYLE) & WS_EX_TOOLWINDOW != 0 {
            return false;
        }
        let mut cloaked = 0u32;
        let dwm = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
        if dwm.is_ok() && cloaked != 0 {
            return false;
        }
        if GetWindowTextLengthW(h) == 0 {
            return false;
        }
    }
    !matches!(
        class_of(h).as_str(),
        "Progman" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
    )
}

/// A JSON string the way the helper writes it: only quotes, backslashes and control characters are escaped.
pub(crate) fn json_str(s: &str) -> String {
    let mut o = String::from('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

struct List {
    out: String,
    first: bool,
    active: i64,
    flashing: Vec<i64>,
}

/// The window list as the helper sends it: a JSON array of {h, t, p, min, fg, flash}.
pub(crate) fn windows_json() -> String {
    let (active, flashing) = crate::shell::snapshot();
    let mut list = List { out: String::from("["), first: true, active, flashing };
    unsafe {
        let _ = EnumWindows(Some(list_cb), LPARAM(&mut list as *mut List as isize));
    }
    list.out.push(']');
    list.out
}

struct Child {
    host: u32,
    inner: u32,
}

unsafe extern "system" fn child_cb(c: HWND, l: LPARAM) -> BOOL {
    let ch = unsafe { &mut *(l.0 as *mut Child) };
    let cp = pid_of(c);
    if cp != ch.host {
        ch.inner = cp;
        return FALSE;
    }
    TRUE
}

unsafe extern "system" fn list_cb(h: HWND, l: LPARAM) -> BOOL {
    let list = unsafe { &mut *(l.0 as *mut List) };
    if !listable(h) {
        return TRUE;
    }
    let mut pid = pid_of(h);
    if pid == self_pid() {
        return TRUE;
    }
    // Store apps run inside ApplicationFrameHost; the real app is the child window from another process.
    if class_of(h) == "ApplicationFrameWindow" {
        let mut ch = Child { host: pid, inner: 0 };
        unsafe {
            let _ = EnumChildWindows(Some(h), Some(child_cb), LPARAM(&mut ch as *mut Child as isize));
        }
        if ch.inner == 0 {
            return TRUE; // a suspended Store app with no content
        }
        pid = ch.inner;
    }
    let title = unsafe {
        let mut buf = vec![0u16; (GetWindowTextLengthW(h).max(0) + 1) as usize];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    };
    let id = h.0 as isize as i64;
    let path = match proc_path(pid) {
        Some(p) => json_str(&p),
        None => "null".into(),
    };
    let min = unsafe { IsIconic(h).as_bool() };
    if !list.first {
        list.out.push(',');
    }
    list.first = false;
    list.out.push_str(&format!(
        r#"{{"h":"{id}","t":{},"p":{path},"min":{min},"fg":{},"flash":{}}}"#,
        json_str(&title),
        id == list.active,
        list.flashing.contains(&id),
    ));
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_strings_escape_like_the_helper() {
        assert_eq!(json_str("plain"), "\"plain\"");
        assert_eq!(json_str("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(json_str("\u{1}\n"), "\"\\u0001\\u000a\"");
        // Non-ASCII goes out as it is, as the helper does.
        assert_eq!(json_str("é"), "\"é\"");
    }
}
