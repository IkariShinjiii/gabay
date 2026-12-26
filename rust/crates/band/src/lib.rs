//! Gabay's reserved band (the appbar command): one band per screen, registered as an app bar under the notch.
//! All bands live on one thread with a message loop. Other threads reach it with `on_band`, which waits for the work.
mod band;
mod geom;
mod topfit;

use geom::Args;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{mpsc, Mutex};
use std::thread;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassExW, SendMessageW, TranslateMessage,
    HWND_MESSAGE, MSG, WM_APP, WNDCLASSEXW, WNDPROC, WINDOW_EX_STYLE, WINDOW_STYLE,
};

/// The band thread's id (0 until the thread is up).
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
/// The message-only window that `on_band` sends work to.
static HOST: AtomicIsize = AtomicIsize::new(0);
/// Set-up of the band thread happens one at a time.
static START: Mutex<()> = Mutex::new(());
/// Per-monitor DPI on the band thread: the band reads the screen in physical pixels, as Gabay sends them.
static PHYSICAL: AtomicBool = AtomicBool::new(false);
const WM_INVOKE: u32 = WM_APP + 1;

/// Nothing to set up at start: the band thread starts with the first appbar command, as before.
pub fn start() {}

/// Answers one helper command with its JSON reply, or None when the command isn't one of this crate's.
pub fn run(cmd: &str, arg: &str) -> Option<String> {
    if cmd != "appbar" {
        return None;
    }
    Some(app_bar(arg).to_string())
}

/// Gabay is gone or quitting: put back whatever this crate changed in Windows.
pub fn stop() {
    if THREAD_ID.load(Relaxed) == 0 {
        return; // no band was ever made
    }
    on_band(&mut || {
        for b in band::bands() {
            b.release();
        }
    });
}

/// The appbar command: "true", "false" for a refused argument, or "null" when a number could not be read (what the old
/// helper replied when its code threw).
fn app_bar(arg: &str) -> &'static str {
    if !ensure_started() {
        return "null";
    }
    let groups = match geom::parse_appbar(arg) {
        Args::Refused => return "false",
        Args::Bad => return "null",
        Args::Groups(g) => g,
    };
    on_band(&mut || {
        // a group goes to the band already on that screen, else a free one; bands left over are released
        let mut used: Vec<usize> = Vec::new();
        let mut todo = Vec::new();
        for (i, g) in groups.iter().enumerate() {
            let found = band::bands().into_iter().find(|b| !used.contains(&b.idx) && b.is(g.l, g.t));
            match found {
                Some(b) => {
                    used.push(b.idx);
                    b.reserve(*g);
                }
                None => todo.push(i),
            }
        }
        // screens that are gone or no longer wanted (or all, for off)
        for b in band::bands() {
            if !used.contains(&b.idx) {
                b.release();
            }
        }
        for i in todo {
            let g = groups[i];
            let found = band::bands().into_iter().find(|b| !used.contains(&b.idx) && !b.active());
            let b = found.unwrap_or_else(|| band::new_band(PHYSICAL.load(Relaxed)));
            used.push(b.idx);
            b.reserve(g);
        }
    });
    "true"
}

/// Starts the band thread on first use. False if it could not start.
fn ensure_started() -> bool {
    let _one = START.lock().unwrap_or_else(|e| e.into_inner());
    if THREAD_ID.load(Relaxed) != 0 {
        return true;
    }
    let (ready, started) = mpsc::channel();
    if thread::Builder::new().name("band".into()).spawn(move || band_thread(ready)).is_err() {
        return false;
    }
    started.recv().is_ok()
}

fn band_thread(ready: mpsc::Sender<()>) {
    // Per-monitor aware on this thread only: Gabay sends physical pixels, and the band must read the screen the same
    // way on every monitor and scale.
    let physical = !unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.0.is_null();
    PHYSICAL.store(physical, Relaxed);
    register_class(w!("GabayBand"), Some(band::band_proc), true);
    register_class(w!("GabayBandHost"), Some(host_proc), false);
    let host = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("GabayBandHost"),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            module(),
            None,
        )
    };
    let Ok(host) = host else { return };
    HOST.store(raw(host), Relaxed);
    let first = band::new_band(physical);
    first.ensure_window();
    THREAD_ID.store(unsafe { GetCurrentThreadId() }, Relaxed);
    let _ = ready.send(());
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn register_class(name: PCWSTR, proc_: WNDPROC, black: bool) {
    let brush = if black { HBRUSH(unsafe { GetStockObject(BLACK_BRUSH) }.0) } else { HBRUSH::default() };
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: proc_,
        hInstance: module().unwrap_or_default(),
        hbrBackground: brush,
        lpszClassName: name,
        ..Default::default()
    };
    // 0 when the class exists already: that is fine
    unsafe { RegisterClassExW(&class) };
}

/// Runs `body` on the band thread and waits for it. On the band thread already, it runs now.
fn on_band(mut body: &mut dyn FnMut()) {
    if unsafe { GetCurrentThreadId() } == THREAD_ID.load(Relaxed) {
        body();
        return;
    }
    // SendMessage waits until host_proc has run the body, so the pointer stays valid
    unsafe {
        SendMessageW(
            host(),
            WM_INVOKE,
            None,
            Some(LPARAM(&mut body as *mut &mut dyn FnMut() as isize)),
        );
    }
}

unsafe extern "system" fn host_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_INVOKE {
        // SAFETY: on_band passes a pointer to a body that is alive until SendMessage returns.
        let body = unsafe { &mut *(l.0 as *mut &mut dyn FnMut()) };
        body();
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, msg, w, l) }
}

fn module() -> Option<HINSTANCE> {
    unsafe { GetModuleHandleW(None) }.ok().map(|m| HINSTANCE(m.0))
}

/// The band thread's message-only window; it also owns the bands' timers.
pub(crate) fn host() -> HWND {
    hw(HOST.load(Relaxed))
}

pub(crate) fn hw(v: isize) -> HWND {
    HWND(v as *mut c_void)
}

pub(crate) fn raw(h: HWND) -> isize {
    h.0 as isize
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

    static FIRED: Mutex<Vec<usize>> = Mutex::new(vec![]);
    unsafe extern "system" fn note(_: HWND, _: u32, id: usize, _: u32) {
        FIRED.lock().unwrap().push(id);
    }

    /// The band thread runs work sent to it, and its timers keep their ids and stop when told. No app bar is involved.
    #[test]
    fn timers_keep_their_ids_and_stop() {
        assert!(ensure_started());
        on_band(&mut || unsafe {
            SetTimer(Some(host()), 901, 20, Some(note));
        });
        thread::sleep(Duration::from_millis(200));
        on_band(&mut || unsafe {
            KillTimer(Some(host()), 901).unwrap();
        });
        let n = FIRED.lock().unwrap().len();
        assert!(n >= 2 && FIRED.lock().unwrap().iter().all(|id| *id == 901));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(FIRED.lock().unwrap().len(), n);
    }
}
