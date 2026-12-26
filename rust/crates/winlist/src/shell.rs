//! "wins": a hidden window that Windows' shell hook reports window changes to. Each burst of changes
//! becomes one fresh window list, pushed as "wins ..." when it differs from the last one.
use crate::{lock, pump};
use common::{pid_of, self_pid, send};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{self, Sender};
use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow, DestroyWindow, GetForegroundWindow,
    RegisterClassW, RegisterShellHookWindow, RegisterWindowMessageW, WINDOW_EX_STYLE, WNDCLASSW, WS_POPUP,
};

pub(crate) static TID: AtomicU32 = AtomicU32::new(0);
/// The message the shell sends to the hook window (RegisterWindowMessage "SHELLHOOK").
static SHELL_MSG: AtomicU32 = AtomicU32::new(0);

const HSHELL_WINDOWDESTROYED: i32 = 2;
const HSHELL_WINDOWACTIVATED: i32 = 4;
const HSHELL_FLASH: i32 = 0x8006;
/// Several messages arrive together (open, activate, retitle): one list a moment later covers them.
const DEBOUNCE: Duration = Duration::from_millis(120);

struct Watch {
    on: bool,
    started: bool,
    /// When the next list is due; None when nothing is pending.
    due: Option<Instant>,
    /// The last list pushed, so an unchanged list is not sent again.
    last: Option<String>,
    /// The last window someone used that isn't Gabay: clicking it in Gabay minimizes it.
    active: i64,
    flashing: Vec<i64>,
}

static WATCH: Mutex<Watch> = Mutex::new(Watch {
    on: false,
    started: false,
    due: None,
    last: None,
    active: 0,
    flashing: Vec::new(),
});
static DUE: Condvar = Condvar::new();

/// Turns the window list on or off. "on" also starts the shell hook (once) and pushes a list at once.
/// Returns false when Windows would not give the hook window.
pub(crate) fn wins(arg: &str) -> bool {
    if arg != "on" {
        lock(&WATCH).on = false;
        return true;
    }
    if !ensure_started() {
        return false;
    }
    let mut w = lock(&WATCH);
    w.on = true;
    w.last = None;
    w.due = Some(Instant::now());
    DUE.notify_all();
    true
}

/// The last window used that isn't Gabay, and the windows that want attention.
pub(crate) fn snapshot() -> (i64, Vec<i64>) {
    let w = lock(&WATCH);
    (w.active, w.flashing.clone())
}

/// Starts the hook window and the push thread the first time. Returns false if the window can't be made.
fn ensure_started() -> bool {
    {
        let mut w = lock(&WATCH);
        if w.started {
            return true;
        }
        w.started = true;
        let fg = unsafe { GetForegroundWindow() };
        if pid_of(fg) != self_pid() {
            w.active = fg.0 as isize as i64;
        }
    }
    static PUSH: Once = Once::new();
    PUSH.call_once(|| {
        std::thread::spawn(push_loop);
    });
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || shell_thread(tx));
    let ok = rx.recv().unwrap_or(false);
    if !ok {
        lock(&WATCH).started = false;
    }
    ok
}

/// The hook window's thread: makes the window, registers it for shell messages, and runs its message loop.
fn shell_thread(ready: Sender<bool>) {
    let Some(hwnd) = make_window() else {
        let _ = ready.send(false);
        return;
    };
    unsafe {
        let _ = RegisterShellHookWindow(hwnd);
    }
    let _ = ready.send(true);
    pump(&TID);
    unsafe {
        let _ = DeregisterShellHookWindow(hwnd);
        let _ = DestroyWindow(hwnd);
    }
}

/// A hidden tool window (no taskbar button) that the shell reports to.
fn make_window() -> Option<HWND> {
    unsafe {
        let module = GetModuleHandleW(windows::core::PCWSTR::null()).ok()?;
        let hinst = HINSTANCE(module.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: w!("GabayShellWatch"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return None;
        }
        SHELL_MSG.store(RegisterWindowMessageW(w!("SHELLHOOK")), Relaxed);
        // WS_EX_TOOLWINDOW: no taskbar button, and Alt+Tab does not list it.
        CreateWindowExW(
            WINDOW_EX_STYLE(0x80),
            w!("GabayShellWatch"),
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
        .ok()
    }
}

unsafe extern "system" fn wnd_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let shell = SHELL_MSG.load(Relaxed);
    if shell != 0 && msg == shell {
        on_shell(wp.0 as i32, HWND(lp.0 as *mut c_void));
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

fn on_shell(code: i32, h: HWND) {
    let id = h.0 as isize as i64;
    let mut w = lock(&WATCH);
    if code == HSHELL_FLASH {
        // An app wants attention (the taskbar's orange button).
        if !w.flashing.contains(&id) {
            w.flashing.push(id);
        }
    } else if (code & 0x7FFF) == HSHELL_WINDOWACTIVATED {
        if !h.0.is_null() && pid_of(h) != self_pid() {
            w.active = id;
        }
        w.flashing.retain(|x| *x != id);
    } else if code == HSHELL_WINDOWDESTROYED {
        w.flashing.retain(|x| *x != id);
    }
    if w.on {
        w.due = Some(Instant::now() + DEBOUNCE);
        DUE.notify_all();
    }
}

/// Waits for a due list, builds it, and sends it when it differs from the last one.
fn push_loop() {
    loop {
        let mut w = lock(&WATCH);
        loop {
            match w.due {
                Some(t) if t <= Instant::now() => break,
                Some(t) => {
                    w = DUE.wait_timeout(w, t - Instant::now()).unwrap_or_else(|e| e.into_inner()).0;
                }
                None => w = DUE.wait(w).unwrap_or_else(|e| e.into_inner()),
            }
        }
        w.due = None;
        if !w.on {
            continue;
        }
        drop(w);
        let now = crate::winenum::windows_json();
        let mut w = lock(&WATCH);
        if w.on && w.last.as_deref() != Some(now.as_str()) {
            send(&format!("wins {now}"));
            w.last = Some(now);
        }
    }
}
