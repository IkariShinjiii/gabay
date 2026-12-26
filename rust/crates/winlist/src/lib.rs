//! The open-window list, the full-screen and Start-menu watch, the Windows key tap, and focus, paste and close.
mod focus;
mod keys;
mod shell;
mod startmenu;
mod tick;
mod winenum;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostThreadMessageW, TranslateMessage, MSG, WM_QUIT,
};

/// Set by stop(): the watch loop ends after its current pass.
static STOPPED: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs this thread's message loop until WM_QUIT. The thread id is kept so stop() can post that quit.
fn pump(tid: &AtomicU32) {
    tid.store(unsafe { GetCurrentThreadId() }, Relaxed);
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    tid.store(0, Relaxed);
}

/// Ends a thread started with pump(), if it is still running.
fn quit(tid: &AtomicU32) {
    let t = tid.load(Relaxed);
    if t != 0 {
        unsafe {
            let _ = PostThreadMessageW(t, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// A reply for a command that answers true or false. A bad argument gets null, as the helper's catch-all does.
fn tf(v: Option<bool>) -> String {
    match v {
        Some(true) => "true",
        Some(false) => "false",
        None => "null",
    }
    .into()
}

/// Starts the watch thread and the Start-menu hook thread. Returns at once.
pub fn start() {
    startmenu::watch();
    std::thread::spawn(tick::main_loop);
}

/// Answers one helper command with its JSON reply, or None when the command isn't one of this crate's.
pub fn run(cmd: &str, arg: &str) -> Option<String> {
    use windows::Win32::Foundation::HWND;
    let handle = || common::parse_hwnd(arg);
    Some(match cmd {
        "cover" => tick::cover(arg),
        "wins" => tf(Some(shell::wins(arg))),
        "windows" => winenum::windows_json(),
        "focus" => tf(handle().map(|h: HWND| focus::focus(h, true, false))),
        "ownfocus" => tf(handle().map(focus::own_focus)),
        "paste" => tf(Some(focus::paste())),
        "close" => tf(handle().map(focus::close)),
        "minimize" => tf(handle().map(focus::minimize)),
        "toolwin" => tf(handle().map(focus::toolwin)),
        "winkey" => {
            keys::set(arg == "1");
            "true".into()
        }
        "taskview" => {
            keys::task_view();
            "true".into()
        }
        "clipok" => tf(Some(focus::clip_ok())),
        "clipseq" => focus::clip_seq(),
        _ => return None,
    })
}

/// Gabay is gone or quitting: put back whatever this crate changed in Windows.
pub fn stop() {
    STOPPED.store(true, Relaxed);
    // Each thread unhooks its own hook once its message loop ends.
    quit(&startmenu::TID);
    quit(&keys::TID);
    quit(&shell::TID);
    keys::set(false);
    shell::wins("off");
    tick::cover("off");
    common::FS_ACTIVE.store(false, Relaxed);
}

#[cfg(test)]
mod live {
    /// Read-only: lists the windows and checks the reply's shape. Prints a count only, never titles or paths.
    #[test]
    #[ignore]
    fn window_list_shape() {
        let json = super::run("windows", "").expect("windows is this crate's command");
        assert!(json.starts_with('[') && json.ends_with(']'));
        println!("listed windows: {}", json.matches("\"h\":").count());
    }
}
