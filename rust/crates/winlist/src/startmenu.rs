//! The Start menu is open: its host (or Windows search) is the foreground app. Watched with a foreground hook,
//! so Gabay comes up together with Start, as the taskbar does.
use crate::{lock, pump};
use common::{pid_of, proc_path, send};
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::sync::Mutex;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, EVENT_SYSTEM_FOREGROUND, WINEVENT_OUTOFCONTEXT};

pub(crate) static TID: AtomicU32 = AtomicU32::new(0);

struct Cache {
    /// -1 until the first check, then 0 or 1: what was last sent as "start".
    state: i32,
    /// Process id -> is a Start host. Ids get reused, so the cache is kept small.
    pids: Vec<(u32, bool)>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { state: -1, pids: Vec::new() });

/// A Start menu host, by its program name (the file name without extension).
pub(crate) fn is_start_host(stem: &str) -> bool {
    matches!(stem, "StartMenuExperienceHost" | "SearchHost" | "SearchApp")
}

/// Whether a process is a Start host. Unknown or unreadable processes are not.
pub(crate) fn is_start_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let mut c = lock(&CACHE);
    if let Some(&(_, known)) = c.pids.iter().find(|(p, _)| *p == pid) {
        return known;
    }
    let yes = proc_path(pid).is_some_and(|p| {
        Path::new(&p).file_stem().and_then(|s| s.to_str()).is_some_and(is_start_host)
    });
    if c.pids.len() > 64 {
        c.pids.clear();
    }
    c.pids.push((pid, yes));
    yes
}

/// Sends "start 1" or "start 0" when the Start menu's state changes.
pub(crate) fn check() {
    let pid = pid_of(unsafe { GetForegroundWindow() });
    let now = is_start_pid(pid) as i32;
    let mut c = lock(&CACHE);
    if now == c.state {
        return;
    }
    c.state = now;
    send(&format!("start {now}"));
}

unsafe extern "system" fn on_foreground(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    check();
}

/// Starts the foreground hook on its own thread. Returns at once.
pub(crate) fn watch() {
    std::thread::spawn(|| {
        // Out of context: Windows calls the hook on this thread's message loop.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(on_foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        pump(&TID);
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_hosts_by_name() {
        assert!(is_start_host("StartMenuExperienceHost"));
        assert!(is_start_host("SearchHost"));
        assert!(is_start_host("SearchApp"));
        assert!(!is_start_host("searchhost"));
        assert!(!is_start_host("explorer"));
    }
}
