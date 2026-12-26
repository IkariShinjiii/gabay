//! What Windows tells a program through window messages: the hotkey, lock and unlock, waking, screen changes, and a second
//! launch. One hidden window on its own thread hears them all.
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};
use windows::core::w;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::RegisterSuspendResumeNotification;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::PCWSTR;

pub enum Os {
    Hotkey,
    SecondLaunch,
    Lock,
    Unlock,
    Resume,
    Displays,
}

const CLASS: PCWSTR = w!("GabayEvents");
const SECOND: u32 = WM_APP + 1;
const SET_HOTKEY: u32 = WM_APP + 2;
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static ON: OnceLock<Box<dyn Fn(Os) + Send + Sync>> = OnceLock::new();
/// The hotkeys to try, in order; answered with the one that was free.
static WANT: Mutex<Vec<String>> = Mutex::new(vec![]);
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// True for the first Gabay. A later one hands over to it (it opens) and should exit.
pub fn first_instance() -> bool {
    unsafe {
        let made = CreateMutexW(None, false, w!("Local\\Gabay-one-notch")); // held until the process ends
        if made.is_ok() && GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        for _ in 0..50 {
            if let Ok(h) = FindWindowExW(Some(HWND_MESSAGE), None, CLASS, None) {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                let _ = PostMessageW(Some(h), SECOND, WPARAM(0), LPARAM(0));
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100)); // it is still starting
        }
        false
    }
}

/// "Control+Alt+G" as Windows wants it.
pub fn parse_hotkey(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = MOD_NOREPEAT;
    let mut parts: Vec<&str> = s.split('+').collect();
    let key = parts.pop()?;
    for p in parts {
        mods |= match p {
            "Control" => MOD_CONTROL,
            "Alt" => MOD_ALT,
            "Shift" => MOD_SHIFT,
            _ => return None,
        };
    }
    let vk = match key.as_bytes() {
        [c] if c.is_ascii_uppercase() || c.is_ascii_digit() => u32::from(*c),
        _ if key == "Space" => u32::from(VK_SPACE.0),
        _ => {
            let n: u32 = key.strip_prefix('F')?.parse().ok().filter(|n| (1..=24).contains(n))?;
            u32::from(VK_F1.0) + n - 1
        }
    };
    Some((mods, vk))
}

/// Lets go of the current hotkey and takes the first free one of `want` (none for an empty list).
pub fn set_hotkey(want: Vec<String>) -> Option<String> {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    *WANT.lock().unwrap_or_else(|e| e.into_inner()) = want.clone();
    let h = HWND(WINDOW.load(SeqCst) as *mut _);
    let n = unsafe { SendMessageW(h, SET_HOTKEY, None, None) }.0;
    usize::try_from(n - 1).ok().and_then(|i| want.into_iter().nth(i))
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tell = |e: Os| {
        if let Some(on) = ON.get() {
            on(e);
        }
    };
    match m {
        WM_HOTKEY => tell(Os::Hotkey),
        SECOND => tell(Os::SecondLaunch),
        SET_HOTKEY => {
            let _ = UnregisterHotKey(Some(h), 1);
            let want = WANT.lock().unwrap_or_else(|e| e.into_inner());
            let got = want.iter().position(|k| parse_hotkey(k).is_some_and(|(mods, vk)| RegisterHotKey(Some(h), 1, mods, vk).is_ok()));
            return LRESULT(got.map_or(0, |i| i as isize + 1));
        }
        WM_WTSSESSION_CHANGE => match wp.0 as u32 {
            WTS_SESSION_LOCK => tell(Os::Lock),
            WTS_SESSION_UNLOCK => tell(Os::Unlock),
            _ => {}
        },
        WM_POWERBROADCAST if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC => tell(Os::Resume),
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(1)
}
/// Message-only windows get no broadcasts, so screen changes are heard by a second, never shown, ordinary window.
unsafe extern "system" fn broadcast_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_DISPLAYCHANGE || (m == WM_SETTINGCHANGE && wp.0 as u32 == SPI_SETWORKAREA.0) {
        if let Some(on) = ON.get() {
            on(Os::Displays);
        }
    }
    DefWindowProcW(h, m, wp, lp)
}

/// Starts listening. `on` runs on the listening thread, so it must hand slow work to another. Returns once ready.
pub fn listen(on: impl Fn(Os) + Send + Sync + 'static) {
    let _ = ON.set(Box::new(on));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let class = |name, f| WNDCLASSW { lpfnWndProc: Some(f), hInstance: module.into(), lpszClassName: name, ..Default::default() };
        RegisterClassW(&class(CLASS, proc));
        RegisterClassW(&class(w!("GabayScreens"), broadcast_proc));
        let make = |name, parent| CreateWindowExW(WS_EX_TOOLWINDOW, name, None, WS_POPUP, 0, 0, 0, 0, parent, None, Some(module.into()), None);
        let Ok(h) = make(CLASS, Some(HWND_MESSAGE)) else { return };
        let _ = make(w!("GabayScreens"), None);
        WINDOW.store(h.0 as isize, SeqCst);
        let _ = WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION);
        let _ = RegisterSuspendResumeNotification(windows::Win32::Foundation::HANDLE(h.0), DEVICE_NOTIFY_WINDOW_HANDLE);
        let _ = tx.send(());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    });
    let _ = rx.recv();
}

/// Lets go of the hotkey as Gabay leaves.
pub fn stop() {
    if WINDOW.load(SeqCst) != 0 {
        set_hotkey(vec![]);
    }
}

/// Seconds since the last key press or mouse move anywhere.
pub fn idle_seconds() -> u32 {
    let mut li = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        if GetLastInputInfo(&mut li).as_bool() { GetTickCount().wrapping_sub(li.dwTime) / 1000 } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hotkeys_parse() {
        let base = MOD_NOREPEAT | MOD_CONTROL;
        assert_eq!(parse_hotkey("Control+Alt+G"), Some((base | MOD_ALT, u32::from(b'G'))));
        assert_eq!(parse_hotkey("Control+Shift+F12"), Some((base | MOD_SHIFT, 0x7B)));
        assert_eq!(parse_hotkey("Control+Alt+Space"), Some((base | MOD_ALT, 0x20)));
        for bad in ["", "Super+G", "Control+F25", "Control+F0", "Control+g", "Control+Alt+"] {
            assert_eq!(parse_hotkey(bad), None, "{bad}");
        }
    }
}
