//! What several parts of Gabay share: the helper's output line, and small window and process lookups.
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowThreadProcessId};

/// Gabay's own process id (the app, not the helper): its windows are never listed, moved or counted.
pub static SELF_PID: AtomicU32 = AtomicU32::new(0);
/// A full-screen app is in front (set by the helper's main loop).
pub static FS_ACTIVE: AtomicBool = AtomicBool::new(false);
/// The reserved band's window (band sets it): its app bar requests must always reach Explorer (traybar reads it).
pub static BAND_HWND: AtomicIsize = AtomicIsize::new(0);
/// Set by traybar: put Gabay's own Shell_TrayWnd behind Explorer's for a moment (true if it was in front), and back.
/// Band calls these around its app bar requests, as nativeSource.ts does with TrayAside and TrayBack.
pub static TRAY_ASIDE: OnceLock<fn() -> bool> = OnceLock::new();
pub static TRAY_BACK: OnceLock<fn()> = OnceLock::new();

pub fn self_pid() -> u32 {
    SELF_PID.load(Relaxed)
}

static OUT: Mutex<()> = Mutex::new(());
/// One line to Gabay on stdout. Lines from different threads never mix.
pub fn send(line: &str) {
    let _held = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// A handle as the line protocol writes it (decimal).
pub fn parse_hwnd(s: &str) -> Option<HWND> {
    s.trim().parse::<i64>().ok().map(|n| HWND(n as isize as *mut _))
}

pub fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

pub fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Full path of a running program, or None when Windows won't say.
pub fn proc_path(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        ok.then(|| String::from_utf16_lossy(&buf[..n as usize]))
    }
}
