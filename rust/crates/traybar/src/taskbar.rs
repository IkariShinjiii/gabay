//! The Windows taskbar: its auto-hide setting, hiding it outright, and the watcher that shows it again if Gabay ends.
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;

use windows::core::{Error, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{SHAppBarMessage, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetShellWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, ShowWindow, SW_HIDE,
    SW_SHOWNA,
};

use crate::tray;

const ABM_GETSTATE: u32 = 4;
const ABM_SETSTATE: u32 = 10;
const ABS_AUTOHIDE: usize = 1;
const WM_COMMAND: u32 = 0x0111;
const WM_SYSCOMMAND: u32 = 0x0112;
/// SC_TASKLIST: the taskbar's own message for its Start button.
const SC_TASKLIST: usize = 0xF130;
/// The taskbar's command for Show desktop (its far corner).
const SHOW_DESKTOP: usize = 407;

/// Taskbar hidden by Gabay, checked by the keeper thread. The lock also covers each ShowWindow, as in the C#.
static HIDDEN: Mutex<bool> = Mutex::new(false);
static KEEPER: OnceLock<()> = OnceLock::new();
static WATCHING: AtomicBool = AtomicBool::new(false);

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(crate) fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Every top-level window of this class, in z-order.
pub(crate) fn windows_of_class(class: &str) -> Vec<HWND> {
    let class = wide(class);
    let mut out = Vec::new();
    let mut after = None;
    while let Ok(h) = unsafe { FindWindowExW(None, after, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
        if h.is_invalid() {
            break;
        }
        out.push(h);
        after = Some(h);
    }
    out
}

pub(crate) fn shell_pid() -> u32 {
    let sh = unsafe { GetShellWindow() };
    if sh.is_invalid() {
        0
    } else {
        pid_of(sh)
    }
}

/// Explorer's own taskbar: the Shell_TrayWnd of the process that owns the desktop. Not just any one but Gabay's:
/// other taskbar tools (RetroBar and the like) make one too, and forwarding to them could loop back here.
pub(crate) fn explorer_tray() -> Option<HWND> {
    let shell = shell_pid();
    let own = tray::own_window();
    windows_of_class("Shell_TrayWnd")
        .into_iter()
        .find(|&h| h != own && (shell == 0 || pid_of(h) == shell))
}

/// Explorer's taskbars: the main one and the ones on other screens.
fn taskbars() -> Vec<HWND> {
    let shell = shell_pid();
    let own = tray::own_window();
    ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"]
        .into_iter()
        .flat_map(windows_of_class)
        .filter(|&h| h != own && (shell == 0 || pid_of(h) == shell))
        .collect()
}

pub(crate) fn visible(h: HWND) -> bool {
    unsafe { IsWindowVisible(h) }.as_bool()
}

fn appbar() -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: explorer_tray().unwrap_or(HWND(std::ptr::null_mut())),
        ..Default::default()
    }
}

pub fn auto_hide() -> bool {
    let mut d = appbar();
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) };
    state & ABS_AUTOHIDE != 0
}

pub fn set_auto_hide(on: bool) {
    let mut d = appbar();
    d.lParam = LPARAM(isize::from(on));
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
}

fn hidden_state() -> MutexGuard<'static, bool> {
    HIDDEN.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn hide(on: bool) {
    if on {
        spawn_watch();
    }
    let mut hidden = hidden_state();
    *hidden = on;
    if on {
        KEEPER.get_or_init(|| {
            let _ = thread::Builder::new().name("gabay-taskbar".into()).spawn(keep_hidden_loop);
        });
        hide_visible();
    } else {
        show_hidden();
    }
}

/// Explorer shows its taskbars again on its own (a restart, a new monitor, Start opening), so while hidden they are
/// checked twice a second and hidden again. Nothing in Explorer is changed: showing the windows undoes it all.
fn keep_hidden_loop() {
    loop {
        thread::sleep(Duration::from_millis(500));
        let hidden = hidden_state();
        if *hidden {
            hide_visible();
        }
    }
}

fn hide_visible() {
    for h in taskbars() {
        if visible(h) {
            let _ = unsafe { ShowWindow(h, SW_HIDE) };
        }
    }
}

fn show_hidden() {
    for h in taskbars() {
        if !visible(h) {
            let _ = unsafe { ShowWindow(h, SW_SHOWNA) }; // back, without taking focus
        }
    }
}

/// While the taskbar is hidden outright, a small watcher outside Gabay's process tree shows it again if Gabay ends
/// without doing so, however it ends (so Task Manager's End process tree doesn't take the watcher too).
fn spawn_watch() {
    let app = common::self_pid();
    if app == 0 || WATCHING.swap(true, Relaxed) {
        return;
    }
    let started = std::env::current_exe().ok().and_then(|exe| {
        // cmd starts the watcher and exits at once, so the watcher's parent is gone and it isn't in Gabay's tree
        let args = format!("/d /c start \"\" /b \"{}\" --watch {app} {}", exe.display(), std::process::id());
        Command::new("cmd.exe")
            .raw_arg(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .ok()
    });
    if started.is_none() {
        WATCHING.store(false, Relaxed);
    }
}

/// Waits for Gabay or its helper, whichever ends first: a restarted helper hides the taskbar again and starts its own
/// watcher, and a helper that is not restarted no longer leaves the taskbar hidden.
pub fn watch(app: u32, helper: u32) {
    let name = wide(&format!("Local\\GabayTaskbarWatch{helper}"));
    let Ok(mutex) = (unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }) else {
        return;
    };
    if Error::from_thread().code() == ERROR_ALREADY_EXISTS.to_hresult() {
        close(mutex);
        return; // one watcher per helper
    }
    let procs = (open(app), open(helper));
    if let (Some(g), Some(me)) = procs {
        while running(g) && running(me) {
            thread::sleep(Duration::from_millis(500));
        }
    }
    for h in [procs.0, procs.1].into_iter().flatten() {
        close(h);
    }
    // a normal quit has already restored it; a restarted Gabay or helper hides it again if it wants
    thread::sleep(Duration::from_millis(1500));
    show_hidden();
    close(mutex);
}

fn open(pid: u32) -> Option<HANDLE> {
    unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok()
}

/// True while the process has not ended.
fn running(h: HANDLE) -> bool {
    (unsafe { WaitForSingleObject(h, 0) }) == WAIT_TIMEOUT
}

fn close(h: HANDLE) {
    let _ = unsafe { CloseHandle(h) };
}

fn post_to_tray(msg: u32, w: usize) -> bool {
    explorer_tray().is_some_and(|tb| unsafe { PostMessageW(Some(tb), msg, WPARAM(w), LPARAM(0)) }.is_ok())
}

/// Opens or closes the Start menu, as the taskbar's Start button does (also works while the taskbar is hidden).
pub fn start_menu() -> bool {
    post_to_tray(WM_SYSCOMMAND, SC_TASKLIST)
}

/// Shows the desktop and back, as the taskbar's far corner does.
pub fn show_desktop() -> bool {
    post_to_tray(WM_COMMAND, SHOW_DESKTOP)
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "read-only: asks Windows for the taskbar's auto-hide state"]
    fn auto_hide_reads() {
        let _ = super::auto_hide();
    }

    #[test]
    fn wide_is_zero_terminated() {
        assert_eq!(super::wide("ab"), vec![97, 98, 0]);
    }
}
