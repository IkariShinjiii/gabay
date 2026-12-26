//! The reserved band: a black, never-activated strip registered as an app bar, so Windows fits maximized and snapped
//! windows below it (the same mechanism the taskbar uses). It sits just under Gabay's notch (never over it, or it hides
//! the clock) and steps aside while an app is full screen. This is the WinForms Band of nativeSource.ts as one plain
//! window. Every band lives on the band thread; its windows, timers and hooks are only touched there.
//!
//! On some PCs Explorer keeps the band registered but its usable-area figure comes back as the whole screen, or it
//! isn't worked out again when the band goes. So the band checks the figure and puts it right, only ever by its own
//! height, and stops if something else keeps changing it.
use crate::geom::{self, Backoff, Group, Rect, Verdict};
use crate::topfit::{self, from_win, to_win};
use crate::{hw, raw};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindow, GetWindowLongPtrW, GetWindowLongW,
    GetWindowThreadProcessId, IsWindow, KillTimer, RegisterWindowMessageW, SetLayeredWindowAttributes, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, GWLP_USERDATA, GWL_EXSTYLE, GWL_STYLE,
    GW_HWNDPREV, HWND_BOTTOM, HWND_TOPMOST, LWA_COLORKEY, SET_WINDOW_POS_FLAGS, SPIF_SENDCHANGE, SPI_SETWORKAREA,
    SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WM_SETTINGCHANGE, WS_POPUP,
};

const ABN_POSCHANGED: i32 = 1;
const ABN_FULLSCREENAPP: i32 = 2;
/// NOMOVE | NOSIZE | NOACTIVATE
const NOMOVE_NOSIZE_NOACTIVATE: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(0x0002 | 0x0001 | 0x0010);
/// NOZORDER | NOACTIVATE | SHOWWINDOW
const PLACE_FLAGS: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(0x0004 | 0x0010 | 0x0040);
/// TOOLWINDOW | NOACTIVATE | TOPMOST | LAYERED: a shell window that never takes the focus, drawn with a colour key.
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(0x80 | 0x0800_0000 | 0x8 | 0x0008_0000);
const WS_EX_TOPMOST: u32 = 0x8;
const EVENT_OBJECT_SHOW: u32 = 0x8002;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x17;
/// Our own process is skipped: the band's own windows never count.
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

/// Timers, by kind: the usable-area check (2 s), the settle after a change (300 ms), arriving windows (350 ms).
const CHECK: usize = 0;
const SOON: usize = 1;
const ARRIVE: usize = 2;
const TIMER_MS: [u32; 3] = [2000, 300, 350];

/// Explorer's view of one band: what was asked for.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Req {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
    h: i32,
}

#[derive(Clone, Copy, Default)]
struct MonInfo {
    mon: Rect,
    work: Rect,
}

pub struct Band {
    pub idx: usize,
    owner: u32, // Gabay's process: the band only ever goes under a window of Gabay's own
    me: u32,    // this process: the helper's own windows are never moved
    physical: bool,
    hwnd: Cell<isize>,
    used: Cell<bool>,    // a registration has been made: the next one gets a fresh window
    visible: Cell<bool>, // what the window's Visible would say
    registered: Cell<bool>,
    behind: Cell<bool>, // a full-screen app is in front: the band is under it
    req: Cell<Req>,
    above: Cell<isize>, // Gabay's notch window: the band goes right under it (0 for none)
    placed: Cell<Rect>, // where Explorer put the band
    backoff: Cell<Backoff>,
    timer_on: [Cell<bool>; 3],
    hook_show: Cell<isize>,
    hook_restore: Cell<isize>,
    // Windows that appear (or come back from minimized) while the band is there: fitted below it once they settle.
    arrived: RefCell<Vec<isize>>,
    // Screens the band has left (Follow mouse) whose windows still start below it: they go back up when it is turned off.
    left: RefCell<Vec<Rect>>,
    callback: u32,
    taskbar_created: u32,
}

thread_local! {
    // one per screen; never removed, so an index is also a band's place in this list
    static BANDS: RefCell<Vec<Rc<Band>>> = const { RefCell::new(Vec::new()) };
}

pub fn bands() -> Vec<Rc<Band>> {
    BANDS.with(|v| v.borrow().clone())
}

fn band_at(i: usize) -> Option<Rc<Band>> {
    BANDS.with(|v| v.borrow().get(i).cloned())
}

/// A new band, made on the band thread.
pub fn new_band(physical: bool) -> Rc<Band> {
    let b = Rc::new(Band::new(bands().len(), physical));
    BANDS.with(|v| v.borrow_mut().push(b.clone()));
    b
}

fn monitor_of(rc: Rect) -> HMONITOR {
    unsafe { MonitorFromRect(&to_win(rc), MONITOR_DEFAULTTONEAREST) }
}

fn mon_info(hmon: HMONITOR) -> Option<MonInfo> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        Some(MonInfo { mon: from_win(mi.rcMonitor), work: from_win(mi.rcWork) })
    } else {
        None
    }
}

fn set_work_area(work: Rect) {
    let mut w = to_win(work);
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut w as *mut RECT as *mut c_void), SPIF_SENDCHANGE);
    }
}

/// The band has left where it was: if Explorer still keeps exactly its space there, give back exactly that.
/// Only if that screen is still attached (MONITOR_DEFAULTTONULL), so another screen's own band is never undone.
fn give_back_space(was: Rect) {
    let hmon = unsafe { MonitorFromRect(&to_win(was), MONITOR_DEFAULTTONULL) };
    if hmon.0.is_null() {
        return;
    }
    let Some(mi) = mon_info(hmon) else { return };
    if let Some(work) = geom::give_back(mi.work, mi.mon, was) {
        set_work_area(work);
    }
}

/// Every app bar request goes through here. While Gabay collects tray icons, its own Shell_TrayWnd stands in front
/// (apps find the tray by its class), and on some PCs Explorer doesn't take in a band whose requests came through it;
/// so for the moment of each request Gabay's steps behind Explorer's.
fn bar(msg: u32, d: &mut APPBARDATA) -> usize {
    let aside = common::TRAY_ASIDE.get().is_some_and(|f| f());
    common::BAND_HWND.store(d.hWnd.0 as isize, Relaxed);
    let r = unsafe { SHAppBarMessage(msg, d) };
    if aside {
        if let Some(back) = common::TRAY_BACK.get() {
            back();
        }
    }
    r
}

impl Band {
    fn new(idx: usize, physical: bool) -> Band {
        Band {
            idx,
            owner: common::self_pid(),
            me: unsafe { GetCurrentProcessId() },
            physical,
            hwnd: Cell::new(0),
            used: Cell::new(false),
            visible: Cell::new(false),
            registered: Cell::new(false),
            behind: Cell::new(false),
            req: Cell::new(Req::default()),
            above: Cell::new(0),
            placed: Cell::new(Rect::default()),
            backoff: Cell::new(Backoff::default()),
            timer_on: [Cell::new(false), Cell::new(false), Cell::new(false)],
            hook_show: Cell::new(0),
            hook_restore: Cell::new(0),
            arrived: RefCell::new(Vec::new()),
            left: RefCell::new(Vec::new()),
            callback: unsafe { RegisterWindowMessageW(w!("GabayAppBar")) },
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        }
    }

    pub fn ensure_window(&self) {
        self.handle();
    }

    /// The window, made when first needed. It is black and colour-keyed, so it paints nothing and clicks fall through.
    fn handle(&self) -> HWND {
        if self.hwnd.get() == 0 {
            self.hwnd.set(self.create());
        }
        hw(self.hwnd.get())
    }

    fn create(&self) -> isize {
        let h = unsafe {
            CreateWindowExW(
                EX_STYLE,
                w!("GabayBand"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                crate::module(),
                None,
            )
        }
        .unwrap_or_default();
        unsafe {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_COLORKEY);
            SetWindowLongPtrW(h, GWLP_USERDATA, self as *const Band as isize);
        }
        raw(h)
    }

    /// A new registration gets a window Explorer has never seen: on some PCs it won't take back a band window it was
    /// told to remove (the band then stays out of the usable area however often it is registered again).
    fn fresh(&self) {
        if self.used.get() {
            self.recreate();
        }
        self.used.set(true);
    }

    fn recreate(&self) {
        let old = self.hwnd.get();
        if old != 0 {
            unsafe {
                let _ = DestroyWindow(hw(old));
            }
        }
        self.hwnd.set(self.create());
        if self.visible.get() {
            self.show_native();
        }
    }

    fn show_native(&self) {
        unsafe {
            let _ = ShowWindow(self.handle(), SW_SHOWNOACTIVATE);
        }
    }

    fn show(&self) {
        self.visible.set(true);
        self.show_native();
    }

    fn hide(&self) {
        self.visible.set(false);
        let h = self.hwnd.get();
        if h != 0 {
            unsafe {
                let _ = ShowWindow(hw(h), SW_HIDE);
            }
        }
    }

    fn data(&self) -> APPBARDATA {
        APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.handle(), ..Default::default() }
    }

    fn mon(&self) -> MonInfo {
        mon_info(monitor_of(self.placed.get())).unwrap_or_default()
    }

    /// The band is for this screen and this height (Gabay asked for it).
    pub fn is(&self, l: i32, t: i32) -> bool {
        let r = self.req.get();
        self.registered.get() && r.l == l && r.t == t
    }

    pub fn active(&self) -> bool {
        self.registered.get()
    }

    pub fn reserve(&self, g: Group) {
        let new = Req { l: g.l, t: g.t, r: g.r, b: g.b, h: g.h };
        let changed = !self.registered.get() || self.req.get() != new;
        self.req.set(new);
        self.above.set(self.notch_of(g.notch));
        if changed {
            self.backoff.set(self.backoff.get().reset());
        }
        let had = self.registered.get();
        let before = self.placed.get();
        if !had {
            self.fresh();
            let mut d = self.data();
            d.uCallbackMessage = self.callback;
            bar(ABM_NEW, &mut d);
            self.registered.set(true);
        }
        // Nothing new to tell Explorer otherwise: asking again only has it work the usable area out again, which on some
        // PCs leaves the band out.
        if changed {
            self.place();
        }
        // Moved to another screen (Follow mouse): that screen gets its space back if Explorer kept it. Its windows stay
        // where they are: the band follows the pointer from screen to screen, and moving them each time would resize them
        // over and over. They go back up when the band is turned off.
        let after = self.placed.get();
        if had && self.physical && monitor_of(before) != monitor_of(after) {
            give_back_space(before);
            let gone = monitor_of(before);
            let mut left = self.left.borrow_mut();
            left.retain(|x| monitor_of(*x) != gone);
            left.push(before);
        }
        // back on a screen it had left: that one is the current band again
        let here = monitor_of(after);
        self.left.borrow_mut().retain(|x| monitor_of(*x) != here);
        if !self.visible.get() {
            self.show();
        }
        if !self.behind.get() {
            self.raise();
        }
        if self.physical {
            self.timer_start(CHECK);
            self.check();
            self.watch(true);
            self.fit();
        }
    }

    /// The notch window, if it is Gabay's own: the band goes right under it.
    fn notch_of(&self, notch: isize) -> isize {
        if notch == 0 || self.owner == 0 {
            return 0;
        }
        let h = hw(notch);
        let mut pid = 0u32;
        let ours = unsafe { IsWindow(Some(h)) }.as_bool()
            && unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) } != 0
            && pid == self.owner;
        if ours {
            notch
        } else {
            0
        }
    }

    fn place(&self) {
        let req = self.req.get();
        let mut d = self.data();
        d.uEdge = ABE_TOP;
        d.rc = to_win(Rect { l: req.l, t: req.t, r: req.r, b: req.t + req.h });
        bar(ABM_QUERYPOS, &mut d); // Windows may move it below another top bar
        d.rc.bottom = d.rc.top + req.h;
        bar(ABM_SETPOS, &mut d);
        let p = from_win(d.rc);
        self.placed.set(p);
        unsafe {
            let _ = SetWindowPos(self.handle(), None, p.l, p.t, p.r - p.l, req.h, PLACE_FLAGS);
        }
    }

    fn set_z(&self, after: HWND) {
        unsafe {
            let _ = SetWindowPos(self.handle(), Some(after), 0, 0, 0, 0, NOMOVE_NOSIZE_NOACTIVATE);
        }
    }

    /// Gabay's notch, while it is a topmost window.
    fn notch_window(&self) -> isize {
        let a = self.above.get();
        if a == 0 {
            return 0;
        }
        let ok = unsafe { IsWindow(Some(hw(a))) }.as_bool()
            && (unsafe { GetWindowLongW(hw(a), GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST) != 0;
        if ok {
            a
        } else {
            0
        }
    }

    fn raise(&self) {
        let h = self.handle();
        // back from behind a full-screen app
        if (unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST) == 0 {
            self.set_z(HWND_TOPMOST);
        }
        let a = self.notch_window();
        if a != 0 {
            self.set_z(hw(a));
        }
    }

    fn under_notch(&self) -> bool {
        let a = self.notch_window();
        if a == 0 {
            return true;
        }
        let mut w = self.handle();
        for _ in 0..512 {
            // GW_HWNDPREV: the windows above
            w = match unsafe { GetWindow(w, GW_HWNDPREV) } {
                Ok(p) if !p.0.is_null() => p,
                _ => break,
            };
            if raw(w) == a {
                return true;
            }
        }
        false
    }

    /// Something else keeps setting the usable area: leave it be for a while rather than fight, then try again.
    fn check(&self) {
        if !self.registered.get() || !self.physical {
            return;
        }
        if !self.behind.get() && !self.under_notch() {
            self.raise();
        }
        let mi = self.mon();
        let p = self.placed.get();
        // only a band that lies on its monitor (a screen that just changed is placed again by Gabay first)
        if !geom::sits_on(p, mi.mon, mi.work) || mi.work.t >= p.b {
            return; // honored
        }
        let mut bo = self.backoff.get();
        let verdict = bo.step(Instant::now());
        self.backoff.set(bo);
        if verdict != Verdict::Fix {
            return;
        }
        // Explorer left the band out of the usable area, or lost it: register it anew, in a fresh window, which has
        // Explorer work the area out again with the band in it (a band it no longer knows makes the removal a no-op)
        let mut gone = self.data();
        bar(ABM_REMOVE, &mut gone);
        self.fresh();
        let mut d = self.data();
        d.uCallbackMessage = self.callback;
        bar(ABM_NEW, &mut d);
        self.place();
        let mi = self.mon();
        let p = self.placed.get();
        if mi.work.t >= p.b {
            return;
        }
        // still left out: start the usable area under the band, the rest of it as Windows has it
        set_work_area(Rect { t: p.b, ..mi.work });
    }

    fn soon_restart(&self) {
        self.timer_stop(SOON);
        self.timer_start(SOON);
    }

    fn fit(&self) {
        if !self.registered.get() || !self.physical {
            return;
        }
        let p = self.placed.get();
        topfit::down(monitor_of(p), self.mon().mon, p.b, self.owner, self.me);
    }

    fn fit_arrived(&self) {
        let list: Vec<isize> = std::mem::take(&mut *self.arrived.borrow_mut());
        if !self.registered.get() || !self.physical {
            return;
        }
        let p = self.placed.get();
        let hmon = monitor_of(p);
        let mon = self.mon().mon;
        for h in list {
            topfit::arrived(hw(h), hmon, mon, p.b, self.owner, self.me);
        }
    }

    /// The band has gone from where it was: windows that started right below it go back up to the top.
    fn unfit(&self, was: Rect) {
        let hmon = unsafe { MonitorFromRect(&to_win(was), MONITOR_DEFAULTTONULL) };
        if hmon.0.is_null() {
            return;
        }
        let Some(mi) = mon_info(hmon) else { return };
        topfit::up(hmon, was.b, mi.work.t, self.owner, self.me);
    }

    fn watch(&self, on: bool) {
        if on && self.hook_show.get() == 0 {
            // out of context: Windows calls back on this thread's message loop
            let show = unsafe {
                SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(win_event), 0, 0, WINEVENT_SKIPOWNPROCESS)
            };
            let restore = unsafe {
                SetWinEventHook(
                    EVENT_SYSTEM_MINIMIZEEND,
                    EVENT_SYSTEM_MINIMIZEEND,
                    None,
                    Some(win_event),
                    0,
                    0,
                    WINEVENT_SKIPOWNPROCESS,
                )
            };
            self.hook_show.set(show.0 as isize);
            self.hook_restore.set(restore.0 as isize);
        } else if !on && self.hook_show.get() != 0 {
            unsafe {
                let _ = UnhookWinEvent(HWINEVENTHOOK(self.hook_show.get() as *mut c_void));
                if self.hook_restore.get() != 0 {
                    let _ = UnhookWinEvent(HWINEVENTHOOK(self.hook_restore.get() as *mut c_void));
                }
            }
            self.hook_show.set(0);
            self.hook_restore.set(0);
            self.timer_stop(ARRIVE);
            self.arrived.borrow_mut().clear();
        }
    }

    fn on_win_event(&self, h: HWND, obj: i32, child: i32) {
        if obj != 0 || child != 0 || h.0.is_null() {
            return; // the window itself, not a part of it
        }
        let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
        let ex = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
        if !geom::arrival_ok(style, ex) {
            return;
        }
        {
            let mut a = self.arrived.borrow_mut();
            let r = raw(h);
            if a.len() < 64 && !a.contains(&r) {
                a.push(r);
            }
        }
        self.timer_start(ARRIVE); // a moment for its app to put it where it goes
    }

    /// Window messages for this band: the app bar's notices, Explorer starting again, and the usable area changing.
    /// The caller then passes the message to DefWindowProc, as the old form did.
    pub fn on_msg(&self, msg: u32, w: WPARAM, l: LPARAM) {
        let registered = self.registered.get();
        if registered && msg == self.callback {
            match w.0 as i32 {
                ABN_POSCHANGED => self.place(),
                ABN_FULLSCREENAPP => {
                    // full screen app opened: drop behind it; closed: back on top, under the notch
                    let behind = l.0 != 0;
                    self.behind.set(behind);
                    if behind {
                        self.set_z(HWND_BOTTOM);
                    } else {
                        self.raise();
                    }
                }
                _ => {}
            }
        } else if registered && msg == self.taskbar_created {
            // Explorer started again and forgot its app bars: register anew (harmless when it still has this one)
            let mut d = self.data();
            d.uCallbackMessage = self.callback;
            bar(ABM_NEW, &mut d);
            self.place();
            if self.physical {
                self.soon_restart();
            }
        } else if registered && self.physical && msg == WM_SETTINGCHANGE && w.0 as u32 == SPI_SETWORKAREA.0 {
            self.soon_restart(); // the usable area changed: look again once things settle
        }
    }

    fn timer_key(&self, kind: usize) -> usize {
        self.idx * 3 + kind + 1
    }

    fn timer_start(&self, kind: usize) {
        if self.timer_on[kind].get() {
            return;
        }
        unsafe {
            // on the host window: without a window Windows ignores the id and makes up its own
            SetTimer(Some(crate::host()), self.timer_key(kind), TIMER_MS[kind], Some(timer_proc));
        }
        self.timer_on[kind].set(true);
    }

    fn timer_stop(&self, kind: usize) {
        if !self.timer_on[kind].get() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(crate::host()), self.timer_key(kind));
        }
        self.timer_on[kind].set(false);
    }

    /// Gabay is gone or quitting: take the reserved space back and the band's windows and hooks with it.
    pub fn release(&self) {
        self.timer_stop(CHECK);
        self.timer_stop(SOON);
        self.watch(false);
        if self.registered.get() {
            // shrink to nothing first, so Explorer works the usable area out again as it does for a move, then leave
            let placed = self.placed.get();
            let mut d = self.data();
            d.uEdge = ABE_TOP;
            d.rc = to_win(Rect { b: placed.t, ..placed });
            bar(ABM_SETPOS, &mut d);
            let mut gone = self.data();
            bar(ABM_REMOVE, &mut gone);
            self.registered.set(false);
            if self.physical {
                give_back_space(placed);
                self.unfit(placed);
                let left: Vec<Rect> = self.left.borrow().clone();
                for x in left {
                    self.unfit(x);
                }
            }
            self.left.borrow_mut().clear();
        }
        self.hide();
    }
}

/// The band's window procedure: the band's messages first, then DefWindowProc, as the form did.
pub unsafe extern "system" fn band_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let p = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) };
    if p != 0 {
        // SAFETY: set in create() to a band that stays in BANDS for the life of the thread.
        let band = unsafe { &*(p as *const Band) };
        band.on_msg(msg, w, l);
    }
    unsafe { DefWindowProcW(h, msg, w, l) }
}

unsafe extern "system" fn timer_proc(_h: HWND, _msg: u32, id: usize, _time: u32) {
    let n = id.wrapping_sub(1);
    let Some(band) = band_at(n / 3) else { return };
    match n % 3 {
        CHECK => band.check(),
        SOON => {
            band.timer_stop(SOON);
            band.check();
            band.fit();
        }
        _ => {
            band.timer_stop(ARRIVE);
            band.fit_arrived();
        }
    }
}

unsafe extern "system" fn win_event(
    hook: HWINEVENTHOOK,
    _ev: u32,
    h: HWND,
    obj: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    let hook = hook.0 as isize;
    if hook == 0 {
        return;
    }
    if let Some(b) = bands().into_iter().find(|b| b.hook_show.get() == hook || b.hook_restore.get() == hook) {
        b.on_win_event(h, obj, child);
    }
}

