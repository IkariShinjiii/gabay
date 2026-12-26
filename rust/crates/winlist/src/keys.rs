//! The Windows key tap: a plain tap of Win is taken over, so Gabay opens instead of Start.
use crate::{lock, pump};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL,
};

pub(crate) static TID: AtomicU32 = AtomicU32::new(0);

const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_TAB: u8 = 0x09;
/// A key nothing uses: pressed between Win down and up, it keeps Start from opening.
const VK_UNASSIGNED: u8 = 0xE8;
const LLKHF_INJECTED: u32 = 0x10;
const WM_KEYUP: usize = 0x0101;
const WM_SYSKEYUP: usize = 0x0105;

/// Where the tap stands: Win is held, and another key went down while it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tap {
    down: bool,
    combo: bool,
}

/// One low-level keyboard event, as the hook reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub vk: u32,
    pub up: bool,
    /// Sent by a program (our own dummy key, or another tool): it never counts.
    pub injected: bool,
}

/// The tap state machine. Returns the new state, and true when a plain Win tap just ended.
pub(crate) fn step(tap: Tap, k: Key) -> (Tap, bool) {
    if k.injected {
        return (tap, false);
    }
    if k.vk == VK_LWIN || k.vk == VK_RWIN {
        if !k.up {
            // Auto-repeat while Win is held changes nothing.
            return if tap.down { (tap, false) } else { (Tap { down: true, combo: false }, false) };
        }
        if !tap.down {
            return (tap, false);
        }
        return (Tap::default(), !tap.combo);
    }
    if tap.down {
        (Tap { down: true, combo: true }, false)
    } else {
        (tap, false)
    }
}

static ON: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static TAP: Mutex<Tap> = Mutex::new(Tap { down: false, combo: false });

/// Sends one key event. Keys sent here carry the injected flag, so the hook ignores them.
pub(crate) fn key(vk: u8, flags: u32) {
    unsafe { keybd_event(vk, 0, KEYBD_EVENT_FLAGS(flags), 0) }
}

unsafe extern "system" fn kbd_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && ON.load(Relaxed) {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let event = Key {
            vk: k.vkCode,
            up: wp.0 == WM_KEYUP || wp.0 == WM_SYSKEYUP,
            injected: k.flags.0 & LLKHF_INJECTED != 0,
        };
        let fire = {
            let mut tap = lock(&TAP);
            let (next, fire) = step(*tap, event);
            *tap = next;
            fire
        };
        if fire {
            // Same as the helper: close Start's way in with a dummy key, then tell Gabay.
            key(VK_UNASSIGNED, 0);
            key(VK_UNASSIGNED, KEYEVENTF_KEYUP.0);
            common::send("winkey");
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Turns the Win-tap takeover on or off. The hook thread starts the first time it is turned on.
pub(crate) fn set(on: bool) {
    ON.store(on, Relaxed);
    if !on {
        // A press still held when this turns off must not count when it is released.
        *lock(&TAP) = Tap::default();
        return;
    }
    if STARTED.swap(true, Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        // The hook runs on this thread: a starved thread would lag every key and get dropped by Windows.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok();
        let hook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_proc), module.map(|m| HINSTANCE(m.0)), 0)
        };
        match hook {
            Ok(h) => {
                pump(&TID);
                unsafe {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
            // No hook: Start keeps its key, and a later "on" may try again.
            Err(_) => {
                ON.store(false, Relaxed);
                STARTED.store(false, Relaxed);
            }
        }
    });
}

/// Win+Tab, the way the keyboard sends it (Task View). Only on a click.
pub(crate) fn task_view() {
    key(VK_LWIN as u8, KEYEVENTF_EXTENDEDKEY.0);
    key(VK_TAB, 0);
    key(VK_TAB, KEYEVENTF_KEYUP.0);
    key(VK_LWIN as u8, KEYEVENTF_EXTENDEDKEY.0 | KEYEVENTF_KEYUP.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: u32 = VK_LWIN;
    const A: u32 = 0x41;

    fn ev(vk: u32, up: bool) -> Key {
        Key { vk, up, injected: false }
    }

    /// Feeds events in order; returns the final state and how many taps fired.
    fn run(events: &[Key]) -> (Tap, usize) {
        events.iter().fold((Tap::default(), 0), |(t, n), &k| {
            let (t, fire) = step(t, k);
            (t, n + fire as usize)
        })
    }

    #[test]
    fn plain_tap_fires_once() {
        assert_eq!(run(&[ev(WIN, false), ev(WIN, true)]).1, 1);
    }

    #[test]
    fn right_win_counts_too() {
        assert_eq!(run(&[ev(VK_RWIN, false), ev(VK_RWIN, true)]).1, 1);
    }

    #[test]
    fn combo_keeps_start_closed() {
        // Win+A: a shortcut, not a tap.
        assert_eq!(run(&[ev(WIN, false), ev(A, false), ev(A, true), ev(WIN, true)]).1, 0);
    }

    #[test]
    fn key_up_of_another_key_also_makes_a_combo() {
        // Key released while Win is held (it went down before Win).
        assert_eq!(run(&[ev(A, false), ev(WIN, false), ev(A, true), ev(WIN, true)]).1, 0);
    }

    #[test]
    fn auto_repeat_of_win_does_not_reset_combo() {
        // Win, A, then Win auto-repeats while held: still a combo, no tap on release.
        let events = [ev(WIN, false), ev(A, false), ev(WIN, false), ev(WIN, false), ev(WIN, true)];
        assert_eq!(run(&events).1, 0);
    }

    #[test]
    fn repeat_without_combo_still_one_tap() {
        let events = [ev(WIN, false), ev(WIN, false), ev(WIN, false), ev(WIN, true)];
        assert_eq!(run(&events).1, 1);
    }

    #[test]
    fn injected_keys_never_count() {
        let injected_win = Key { vk: WIN, up: false, injected: true };
        let injected_a = Key { vk: A, up: false, injected: true };
        // Our dummy key and another tool's Win tap are ignored, and an injected A is no combo.
        let events = [injected_win, ev(WIN, false), injected_a, ev(WIN, true)];
        assert_eq!(run(&events).1, 1);
        assert_eq!(run(&[ev(WIN, false), injected_a, ev(WIN, true)]).1, 1);
        assert_eq!(run(&[ev(WIN, false), Key { vk: WIN, up: true, injected: true }, ev(WIN, true)]).1, 1);
    }

    #[test]
    fn release_without_press_does_nothing() {
        assert_eq!(run(&[ev(WIN, true)]), (Tap::default(), 0));
    }

    #[test]
    fn turned_off_mid_press_does_not_fire_on_release() {
        let (held, _) = run(&[ev(WIN, false)]);
        assert!(held.down);
        // What set(false) does: the press is forgotten.
        let off = Tap::default();
        let (after, fire) = step(off, ev(WIN, true));
        assert!(!fire);
        assert_eq!(after, Tap::default());
    }

    #[test]
    fn win_pressed_while_off_is_not_counted_after_on() {
        // Win went down while the takeover was off: the state never saw it, so its release is nothing.
        let (after, fire) = step(Tap::default(), ev(WIN, true));
        assert!(!fire);
        assert!(!after.down);
    }

    #[test]
    fn tap_after_combo_is_a_fresh_press() {
        let events = [ev(WIN, false), ev(A, false), ev(WIN, true), ev(WIN, false), ev(WIN, true)];
        assert_eq!(run(&events).1, 1);
    }
}
