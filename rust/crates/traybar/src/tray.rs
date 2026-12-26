//! Gabay as the notification area. Apps hand their tray icons to the first window of class Shell_TrayWnd. While it is on,
//! Gabay owns such a window, kept ahead of Explorer's, so the icons come here. Every message is passed on to Explorer
//! unchanged and Explorer's answer returned, so its own tray stays complete and nothing is lost when Gabay stops: the
//! window simply goes away.
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use std::sync::mpsc::{self, Sender};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromWindow, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, DrawIconEx,
    FindWindowExW, FindWindowW, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, InSendMessage, IsWindow, KillTimer, PostMessageW, RegisterClassExW,
    RegisterWindowMessageW, SendMessageTimeoutW, SendNotifyMessageW, SetTimer, SetWindowPos, TranslateMessage, DI_NORMAL,
    GWL_STYLE, HICON, HWND_BOTTOM, HWND_MESSAGE, HWND_TOPMOST, MSG, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE,
    SET_WINDOW_POS_FLAGS, SWP_NOSIZE, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSEXW, WNDPROC, WS_CAPTION, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use crate::parse::{self, TrayData};
use crate::taskbar;

const WM_COPYDATA: u32 = 0x004A;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_HOTKEY: u32 = 0x0312;
/// Private messages (0x0400..0x8000) belong to the taskbar and go to Explorer's too.
const WM_PRIVATE: std::ops::Range<u32> = 0x0400..0x8000;
const WM_APP: u32 = 0x8000;
const WM_CONTEXTMENU: u32 = 0x007B;
/// NIN_SELECT
const NIN_SELECT: u32 = 0x0400;
const RAISE_TIMER: usize = 1;
const RAISE_MS: u32 = 500;
const PUSH_SOON: Duration = Duration::from_millis(250);
const PUSH_LATER: Duration = Duration::from_millis(3000);
const SEND_TIMEOUT_MS: u32 = 3000;
const SWP_FLAGS: SET_WINDOW_POS_FLAGS =
    SET_WINDOW_POS_FLAGS(SWP_NOSIZE.0 | SWP_NOMOVE.0 | SWP_NOACTIVATE.0);

/// One icon as the app gave it to us.
struct TrayItem {
    key: String,
    hwnd: isize,
    uid: u32,
    cb: u32,
    ver: u32,
    tip: String,
    icon: Option<String>,
    hidden: bool,
    pid: u32,
}

/// What the tray thread and the command threads share.
struct State {
    items: Vec<TrayItem>,
    owner_pid: u32,
    last: Option<String>,
}

static STATE: Mutex<State> = Mutex::new(State { items: Vec::new(), owner_pid: 0, last: None });
/// Gabay's tray window (0 when off).
static TRAY_WND: AtomicIsize = AtomicIsize::new(0);
/// The message-only window of the tray thread (0 until it runs).
static CTL: AtomicIsize = AtomicIsize::new(0);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);
/// Held while the tray thread is started.
static STARTING: Mutex<()> = Mutex::new(());
/// Commands waiting for the tray thread; it is woken with a posted WM_APP.
static JOBS: Mutex<VecDeque<(Op, Sender<()>)>> = Mutex::new(VecDeque::new());
/// When the next push is due (the push thread waits for it).
static PUSH_DUE: Mutex<Option<Instant>> = Mutex::new(None);
static PUSH_CV: Condvar = Condvar::new();

thread_local! {
    /// How deep this thread is in forwarding a message to Explorer: a message that comes back is not sent on again.
    static FORWARDING: Cell<u32> = const { Cell::new(0) };
}

#[derive(Clone, Copy)]
enum Op {
    On,
    Off,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn hwnd(v: isize) -> HWND {
    HWND(v as *mut c_void)
}

fn hinstance() -> Option<HINSTANCE> {
    unsafe { GetModuleHandleW(PCWSTR::null()) }.ok().map(|m| HINSTANCE(m.0))
}

/// The window Explorer's taskbar must not be confused with: Gabay's own tray window (0 when off).
pub(crate) fn own_window() -> HWND {
    hwnd(TRAY_WND.load(Relaxed))
}

fn first_tray() -> isize {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.map_or(0, |h| h.0 as isize)
}

/// For one app bar request of the band's: Gabay's tray window steps behind Explorer's. True if it was in front,
/// so that `back` puts it in front again.
pub fn aside() -> bool {
    let t = TRAY_WND.load(Relaxed);
    if t == 0 || first_tray() != t {
        return false;
    }
    unsafe { SetWindowPos(hwnd(t), Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_FLAGS) }.is_ok()
}

pub fn back() {
    raise();
}

/// Apps find the tray with FindWindow, which takes the first in z-order: stay ahead of Explorer's.
fn raise() {
    let t = TRAY_WND.load(Relaxed);
    if t == 0 {
        return;
    }
    let first = first_tray();
    if first == t {
        return;
    }
    // another taskbar tool holds the tray: step aside rather than fight it for every icon
    if first != 0 && taskbar::pid_of(hwnd(first)) != taskbar::shell_pid() {
        return;
    }
    let _ = unsafe { SetWindowPos(hwnd(t), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_FLAGS) };
}

/// Another program (not Explorer, not Gabay) already acting as the tray, like RetroBar.
fn foreign_tray() -> bool {
    let shell = taskbar::shell_pid();
    let own = own_window();
    taskbar::windows_of_class("Shell_TrayWnd")
        .into_iter()
        .any(|h| h != own && shell != 0 && taskbar::pid_of(h) != shell)
}

/// A message to Explorer's taskbar: sent and answered, or None when it didn't answer in time.
/// Messages that come back in the meantime are not sent on again (see `Forwarding`).
fn send_to(target: HWND, m: u32, w: WPARAM, l: LPARAM) -> Option<usize> {
    let _depth = Forwarding::enter();
    let mut res = 0usize;
    let ok = unsafe { SendMessageTimeoutW(target, m, w, l, SMTO_ABORTIFHUNG, SEND_TIMEOUT_MS, Some(&mut res)) }.0 != 0;
    ok.then_some(res)
}

struct Forwarding;

impl Forwarding {
    fn enter() -> Self {
        FORWARDING.with(|c| c.set(c.get() + 1));
        Forwarding
    }
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        FORWARDING.with(|c| c.set(c.get() - 1));
    }
}

fn forwarding() -> bool {
    FORWARDING.with(Cell::get) > 0
}

/// Runs on the tray thread: the window for the tray, and the timers that keep it in front.
fn tray_on(ctl: HWND) {
    if TRAY_WND.load(Relaxed) != 0 || foreign_tray() {
        return; // leave the tray to the tool that has it; Gabay's dock just shows no tray icons
    }
    if !CLASS_REGISTERED.swap(true, Relaxed) {
        register(w!("Shell_TrayWnd"), Some(tray_proc));
    }
    // a hidden, zero-size tool window: nothing on screen, and nothing that can take focus
    let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
    let Ok(t) = (unsafe {
        CreateWindowExW(style, w!("Shell_TrayWnd"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, hinstance(), None)
    }) else {
        return;
    };
    TRAY_WND.store(t.0 as isize, Relaxed);
    raise();
    unsafe { SetTimer(Some(ctl), RAISE_TIMER, RAISE_MS, None) };
    // ask every app to hand its icons over again (what Explorer does when it restarts)
    let msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let _ = unsafe { SendNotifyMessageW(hwnd(0xffff), msg, WPARAM(0), LPARAM(0)) };
}

/// Runs on the tray thread.
fn tray_off(ctl: HWND) {
    let _ = unsafe { KillTimer(Some(ctl), RAISE_TIMER) };
    let t = TRAY_WND.swap(0, Relaxed);
    if t != 0 {
        let _ = unsafe { DestroyWindow(hwnd(t)) };
    }
    {
        let mut s = lock(&STATE);
        s.items.clear();
        s.last = None;
    }
    common::send("tray []");
}

fn register(class: PCWSTR, proc: WNDPROC) {
    let c = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: proc,
        hInstance: hinstance().unwrap_or(HINSTANCE(null_mut())),
        lpszClassName: class,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&c) };
}

/// The tray thread's own window: it only runs the jobs the command threads post to it.
unsafe extern "system" fn ctl_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_APP => {
            run_jobs(h);
            LRESULT(0)
        }
        WM_TIMER if w.0 == RAISE_TIMER => {
            raise();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, w, l) },
    }
}

fn run_jobs(ctl: HWND) {
    loop {
        let job = lock(&JOBS).pop_front();
        let Some((op, ack)) = job else { break };
        match op {
            Op::On => tray_on(ctl),
            Op::Off => tray_off(ctl),
        }
        let _ = ack.send(());
    }
}

/// The window that is the tray. Runs on the tray thread, where Windows calls it for messages sent to it.
unsafe extern "system" fn tray_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Commands meant for the taskbar (Show desktop is WM_COMMAND 407), its hotkeys and its private messages go to
    // Explorer's taskbar, sent or posted the way they came.
    if m == WM_COMMAND || m == WM_HOTKEY || WM_PRIVATE.contains(&m) {
        return forward_command(m, w, l);
    }
    if m != WM_COPYDATA || l.0 == 0 {
        return unsafe { DefWindowProcW(h, m, w, l) };
    }
    // SAFETY: for WM_COPYDATA, lParam points to a COPYDATASTRUCT that Windows has copied into this process.
    let cds = unsafe { std::ptr::read(l.0 as *const COPYDATASTRUCT) };
    if cds.dwData == 1 {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read_tray(&cds)));
    }
    // Explorer still gets everything, tray icons and app bar requests alike, and its answer is the answer.
    forward_message(m, w, l)
}

fn forward_command(m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(tb) = taskbar::explorer_tray() else {
        return LRESULT(0);
    };
    if forwarding() {
        return LRESULT(0);
    }
    if !unsafe { InSendMessage() }.as_bool() {
        let _ = unsafe { PostMessageW(Some(tb), m, w, l) };
        return LRESULT(0);
    }
    send_to(tb, m, w, l).map_or(LRESULT(0), |r| LRESULT(r as isize))
}

fn forward_message(m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(ex) = taskbar::explorer_tray() else {
        return LRESULT(1);
    };
    // While one message is being passed on, others that arrive meanwhile are not, except the band's own app bar
    // requests: those come from Gabay's helper, never from Explorer, and dropping one would leave Explorer without the
    // band. wParam is the app bar's window.
    if forwarding() && (w.0 == 0 || w.0 as isize != common::BAND_HWND.load(Relaxed)) {
        return LRESULT(1);
    }
    send_to(ex, m, w, l).map_or(LRESULT(1), |r| LRESULT(r as isize))
}

/// Shows the Windows-side part of an app's tray message in the tray items. Runs on the tray thread.
fn read_tray(cds: &COPYDATASTRUCT) {
    let n = cds.cbData as i32;
    if cds.lpData.is_null() || n < parse::HEAD as i32 {
        return;
    }
    let len = (n as usize).min(parse::FULL);
    // SAFETY: Windows copied cbData bytes of the message into this process; len never exceeds that.
    let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, len) };
    let Some(d) = parse::parse(bytes) else {
        return;
    };
    let changed = apply(&mut lock(&STATE).items, &d, &Shell);
    if changed {
        schedule_push(PUSH_SOON);
    }
}

/// What `apply` needs from Windows, so the rules can be tested without windows.
trait Probe {
    fn is_window(&self, h: isize) -> bool;
    fn pid_of(&self, h: isize) -> u32;
    fn icon_png(&self, hicon: isize) -> Option<String>;
}

struct Shell;

impl Probe for Shell {
    fn is_window(&self, h: isize) -> bool {
        unsafe { IsWindow(Some(hwnd(h))) }.as_bool()
    }
    fn pid_of(&self, h: isize) -> u32 {
        taskbar::pid_of(hwnd(h))
    }
    fn icon_png(&self, hicon: isize) -> Option<String> {
        icon_png(hicon)
    }
}

/// Applies one tray message to the items. True when the icons may have changed, so a push is due.
fn apply(items: &mut Vec<TrayItem>, d: &TrayData, p: &impl Probe) -> bool {
    let key = parse::item_key(d);
    let hwnd = d.hwnd as i32 as isize;
    let at = items.iter().position(|i| i.key == key);
    match d.msg {
        0 | 1 => {
            // NIM_ADD, NIM_MODIFY
            let i = match at {
                Some(i) => i,
                None => {
                    if hwnd == 0 || !p.is_window(hwnd) {
                        return false;
                    }
                    items.push(TrayItem {
                        key,
                        hwnd: 0,
                        uid: 0,
                        cb: 0,
                        ver: 0,
                        tip: String::new(),
                        icon: None,
                        hidden: false,
                        pid: 0,
                    });
                    items.len() - 1
                }
            };
            let it = &mut items[i];
            if hwnd != 0 {
                it.hwnd = hwnd;
                it.pid = p.pid_of(hwnd);
            }
            it.uid = d.uid;
            if d.uflags & 0x01 != 0 {
                it.cb = d.cb_msg;
            }
            if d.uflags & 0x04 != 0 {
                it.tip = d.tip.clone();
            }
            if d.uflags & 0x08 != 0 && d.state_mask & 1 != 0 {
                it.hidden = d.state & 1 != 0; // NIS_HIDDEN
            }
            if d.uflags & 0x02 != 0 {
                it.icon = p.icon_png(d.hicon as i32 as isize);
            }
        }
        2 => {
            // NIM_DELETE
            if let Some(i) = at {
                items.remove(i);
            }
        }
        4 => {
            // NIM_SETVERSION
            if let Some(i) = at {
                items[i].ver = d.version;
            }
        }
        _ => return false,
    }
    true
}

/// The JSON array of the icons that show in Gabay's dock. Hidden icons, icons without a picture and the owner's
/// own icon are left out.
fn snapshot(items: &[TrayItem], owner: u32) -> String {
    let parts: Vec<String> = items
        .iter()
        .filter(|it| !it.hidden && it.pid != owner)
        .filter_map(|it| it.icon.as_ref().map(|icon| parse::item_json(&it.key, &it.tip, icon)))
        .collect();
    format!("[{}]", parts.join(","))
}

/// Sends the icons to Gabay when they changed, and asks again later (apps quit without removing their icons).
fn push_tray() {
    let json = {
        let mut s = lock(&STATE);
        s.items.retain(|it| Shell.is_window(it.hwnd));
        let now = snapshot(&s.items, s.owner_pid);
        if TRAY_WND.load(Relaxed) != 0 && s.last.as_deref() != Some(now.as_str()) {
            s.last = Some(now.clone());
            Some(now)
        } else {
            None
        }
    };
    if let Some(json) = json {
        common::send(&format!("tray {json}"));
    }
    if TRAY_WND.load(Relaxed) != 0 {
        schedule_push(PUSH_LATER);
    }
}

/// Sets when the next push is due. A later call replaces an earlier due time, as the C# timer's Change did.
fn schedule_push(after: Duration) {
    *lock(&PUSH_DUE) = Some(Instant::now() + after);
    PUSH_CV.notify_one();
}

fn push_loop() {
    loop {
        let mut due = lock(&PUSH_DUE);
        loop {
            match *due {
                None => due = PUSH_CV.wait(due).unwrap_or_else(|e| e.into_inner()),
                Some(t) => {
                    let now = Instant::now();
                    if t <= now {
                        break;
                    }
                    due = PUSH_CV.wait_timeout(due, t - now).unwrap_or_else(|e| e.into_inner()).0;
                }
            }
        }
        *due = None;
        drop(due);
        push_tray();
    }
}

/// The tray thread: creates its window, then pumps messages for it for as long as the process runs.
fn tray_thread(ready: Sender<isize>) {
    let Some(ctl) = create_ctl() else {
        let _ = ready.send(0);
        return;
    };
    CTL.store(ctl.0 as isize, Relaxed);
    let _ = thread::Builder::new().name("gabay-tray-push".into()).spawn(push_loop);
    let _ = ready.send(ctl.0 as isize);
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn create_ctl() -> Option<HWND> {
    register(w!("GabayTrayCtl"), Some(ctl_proc));
    unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("GabayTrayCtl"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, hinstance(), None)
    }
    .ok()
}

/// Starts the tray thread on first use. None if it can't start.
fn ensure_tray_thread() -> Option<HWND> {
    let _starting = lock(&STARTING);
    let c = CTL.load(Relaxed);
    if c != 0 {
        return Some(hwnd(c));
    }
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().name("gabay-tray".into()).spawn(move || tray_thread(tx)).ok()?;
    let ctl = rx.recv().ok()?;
    (ctl != 0).then(|| hwnd(ctl))
}

/// Does the job on the tray thread and waits for it. False if the tray thread can't be reached.
fn ask(op: Op) -> bool {
    let Some(ctl) = ensure_tray_thread() else {
        return false;
    };
    let (tx, rx) = mpsc::channel();
    lock(&JOBS).push_back((op, tx));
    unsafe { PostMessageW(Some(ctl), WM_APP, WPARAM(0), LPARAM(0)) }.is_ok()
        && rx.recv_timeout(Duration::from_secs(5)).is_ok()
}

/// `tray on <gabay pid>` or `tray off`. None when the arguments are bad or the tray thread can't start.
pub fn command(arg: &str) -> Option<()> {
    let a: Vec<&str> = arg.split(' ').collect();
    let op = if a[0] == "on" {
        let owner = match a.get(1) {
            Some(p) => p.parse::<u32>().ok()?,
            None => 0,
        };
        lock(&STATE).owner_pid = owner;
        Op::On
    } else {
        Op::Off
    };
    ask(op).then_some(())
}

/// Gabay is gone: the tray goes back to Explorer, if Gabay ever had it.
pub fn stop() {
    if CTL.load(Relaxed) != 0 {
        ask(Op::Off);
    }
}

/// The icon as a small PNG data URL, drawn now: the app may destroy or change its icon later.
fn icon_png(hicon: isize) -> Option<String> {
    let (black, white) = draw_icon(hicon)?;
    let mut img = image::RgbaImage::new(ICON_PX, ICON_PX);
    for (i, px) in img.pixels_mut().enumerate() {
        let o = i * 4;
        *px = image::Rgba(straight_rgba(&black[o..o + 4], &white[o..o + 4]));
    }
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).ok()?;
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    Some(format!("data:image/png;base64,{data}"))
}

const ICON_PX: u32 = 32;
const ICON_BYTES: usize = (ICON_PX * ICON_PX * 4) as usize;

/// Straight-alpha RGBA of one pixel, from the same pixel drawn over black and over white (both BGRA, row top first).
/// Over black a pixel keeps colour*alpha; over white it also gains 255*(1-alpha), so the difference gives the alpha.
fn straight_rgba(black: &[u8], white: &[u8]) -> [u8; 4] {
    let diff = (0..3).map(|i| i32::from(white[i]) - i32::from(black[i])).max().unwrap_or(0);
    let a = (255 - diff).clamp(0, 255);
    if a == 0 {
        return [0, 0, 0, 0];
    }
    let c = |i: usize| (i32::from(black[i]) * 255 / a).min(255) as u8;
    [c(2), c(1), c(0), a as u8]
}

/// The icon drawn over black and over white, as 32-bit BGRA bitmaps (rows top first), or None if Windows won't draw it.
fn draw_icon(hicon: isize) -> Option<(Vec<u8>, Vec<u8>)> {
    if hicon == 0 {
        return None;
    }
    let dc = unsafe { CreateCompatibleDC(None) };
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: ICON_PX as i32,
            biHeight: -(ICON_PX as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = null_mut();
    let bmp = unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok();
    let out = bmp.and_then(|bmp| {
        let out = draw_both(dc, bmp, bits, hicon);
        let _ = unsafe { DeleteObject(HGDIOBJ(bmp.0)) };
        out
    });
    let _ = unsafe { DeleteDC(dc) };
    out
}

fn draw_both(dc: HDC, bmp: HBITMAP, bits: *mut c_void, hicon: isize) -> Option<(Vec<u8>, Vec<u8>)> {
    if bits.is_null() {
        return None;
    }
    let old = unsafe { SelectObject(dc, HGDIOBJ(bmp.0)) };
    let black = draw_once(dc, bits, hicon, 0x00);
    let white = draw_once(dc, bits, hicon, 0xff);
    unsafe { SelectObject(dc, old) };
    Some((black?, white?))
}

/// One draw of the icon onto the bitmap that dc has selected, over a background of `fill`.
fn draw_once(dc: HDC, bits: *mut c_void, hicon: isize, fill: u8) -> Option<Vec<u8>> {
    unsafe { std::ptr::write_bytes(bits as *mut u8, fill, ICON_BYTES) };
    let drawn = unsafe {
        DrawIconEx(dc, 0, 0, HICON(hicon as *mut c_void), ICON_PX as i32, ICON_PX as i32, 0, None, DI_NORMAL)
    }
    .is_ok();
    drawn.then(|| unsafe { std::slice::from_raw_parts(bits as *const u8, ICON_BYTES) }.to_vec())
}

#[derive(Clone, Copy)]
struct Target {
    hwnd: isize,
    cb: u32,
    uid: u32,
    ver: u32,
    pid: u32,
}

fn find(key: &str) -> Option<Target> {
    lock(&STATE).items.iter().find(|i| i.key == key).map(|i| Target {
        hwnd: i.hwnd,
        cb: i.cb,
        uid: i.uid,
        ver: i.ver,
        pid: i.pid,
    })
}

fn is_window(h: isize) -> bool {
    Shell.is_window(h)
}

/// The wParam and lParam of a click, as Explorer sends them. Version 4 packs the cursor and the message, older
/// versions the id and the message. Each is the C# int, sign-extended.
fn click_args(ver: u32, x: i32, y: i32, uid: u32, msg: u32) -> (isize, isize) {
    if ver >= 4 {
        let w = (x & 0xffff) | ((y & 0xffff) << 16);
        let l = (msg & 0xffff) | ((uid & 0xffff) << 16);
        (w as isize, l as i32 as isize)
    } else {
        (uid as i32 as isize, msg as i32 as isize)
    }
}

/// A click on an icon, sent the way Explorer sends it: to the app's window, with the message it asked for.
pub fn click(arg: &str) -> bool {
    let a: Vec<&str> = arg.split(' ').collect();
    if a.len() < 2 {
        return false;
    }
    let Some(it) = find(a[0]) else {
        return false;
    };
    if it.cb == 0 || !is_window(it.hwnd) {
        return false;
    }
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    let right = a[1] == "r";
    let (down, up) = if right { (0x0204, 0x0205) } else { (0x0201, 0x0202) };
    // Gabay is in front (it was just clicked): let the app come forward to show its window or menu. Only the foreground
    // app may grant that, so join its input queue for the call.
    let fg_thread = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), None) };
    let me = unsafe { GetCurrentThreadId() };
    let attached = fg_thread != 0 && fg_thread != me && unsafe { AttachThreadInput(me, fg_thread, true) }.as_bool();
    let _ = unsafe { AllowSetForegroundWindow(it.pid) };
    if attached {
        let _ = unsafe { AttachThreadInput(me, fg_thread, false) };
    }
    let post = |msg: u32| {
        let (w, l) = click_args(it.ver, p.x, p.y, it.uid, msg);
        let _ = unsafe { PostMessageW(Some(hwnd(it.hwnd)), it.cb, WPARAM(w as usize), LPARAM(l)) };
    };
    post(down);
    post(up);
    if it.ver >= 3 {
        post(if right { WM_CONTEXTMENU } else { NIN_SELECT }); // WM_CONTEXTMENU or NIN_SELECT
    }
    true
}

/// A visible popup menu window of the app, or (for apps that draw their own) a caption-less window of it in front.
fn menu_open(pid: u32) -> bool {
    let mut after = None;
    while let Ok(h) = unsafe { FindWindowExW(None, after, w!("#32768"), PCWSTR::null()) } {
        if h.is_invalid() {
            break;
        }
        after = Some(h);
        if taskbar::visible(h) && taskbar::pid_of(h) == pid {
            return true;
        }
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() || !taskbar::visible(fg) || taskbar::pid_of(fg) != pid {
        return false;
    }
    if (unsafe { GetWindowLongW(fg, GWL_STYLE) } as u32 & WS_CAPTION.0) == WS_CAPTION.0 {
        return false; // a real window
    }
    // apps with frameless main windows (Discord, Spotify, Steam) come to the front after "Open": that is no menu
    let mut r = RECT::default();
    if unsafe { GetWindowRect(fg, &mut r) }.is_err() {
        return false;
    }
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool() {
        return false;
    }
    let m = mi.rcMonitor;
    small_popup(r.right - r.left, r.bottom - r.top, m.right - m.left, m.bottom - m.top)
}

/// Half the monitor's width or less, and 80% of its height or less: a menu, not a window.
fn small_popup(w: i32, h: i32, mw: i32, mh: i32) -> bool {
    i64::from(w) * 2 <= i64::from(mw) && i64::from(h) * 10 <= i64::from(mh) * 8
}

/// After a right-click, true while the app's menu is still open (Gabay stays open under it). `grace` ms is how
/// long to wait for the menu to appear. None for a bad grace value.
pub fn wait(arg: &str) -> Option<bool> {
    let a: Vec<&str> = arg.split(' ').collect();
    if a.len() < 2 {
        return Some(false);
    }
    let Some(it) = find(a[0]) else {
        return Some(false);
    };
    let grace = a[1].parse::<i32>().ok()?.clamp(0, 3000);
    let t0 = Instant::now();
    let mut seen = false;
    while t0.elapsed() < Duration::from_millis(6000) {
        if menu_open(it.pid) {
            seen = true;
        } else if seen || t0.elapsed().as_millis() >= grace as u128 {
            return Some(false);
        }
        thread::sleep(Duration::from_millis(80));
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        windows: Vec<isize>,
    }

    impl Probe for Fake {
        fn is_window(&self, h: isize) -> bool {
            self.windows.contains(&h)
        }
        fn pid_of(&self, h: isize) -> u32 {
            (h as u32) % 1000
        }
        fn icon_png(&self, hicon: isize) -> Option<String> {
            (hicon != 0).then(|| format!("png{hicon}"))
        }
    }

    fn data(msg: u32, hwnd: u32, uid: u32, uflags: u32) -> TrayData {
        TrayData {
            msg,
            hwnd,
            uid,
            uflags,
            cb_msg: 0,
            hicon: 0,
            tip: String::new(),
            state: 0,
            state_mask: 0,
            version: 0,
            guid: [0; 16],
        }
    }

    #[test]
    fn add_takes_the_fields_the_flags_name() {
        let fake = Fake { windows: vec![0x100] };
        let mut items = Vec::new();
        let mut d = data(0, 0x100, 5, 0x1 | 0x2 | 0x4);
        d.cb_msg = 0x400;
        d.hicon = 7;
        d.tip = "tip".into();
        assert!(apply(&mut items, &d, &fake));
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!((it.key.as_str(), it.hwnd, it.uid, it.cb, it.pid), ("256-5", 0x100, 5, 0x400, 0x100));
        assert_eq!((it.tip.as_str(), it.icon.as_deref()), ("tip", Some("png7")));
    }

    #[test]
    fn add_for_a_window_that_is_gone_is_ignored() {
        let fake = Fake { windows: vec![] };
        let mut items = Vec::new();
        assert!(!apply(&mut items, &data(0, 0x100, 5, 0), &fake));
        assert!(!apply(&mut items, &data(1, 0, 5, 0), &fake));
        assert!(items.is_empty());
    }

    #[test]
    fn modify_keeps_what_the_flags_do_not_name() {
        let fake = Fake { windows: vec![0x100] };
        let mut items = Vec::new();
        let mut d = data(0, 0x100, 5, 0x4);
        d.tip = "first".into();
        apply(&mut items, &d, &fake);
        assert!(apply(&mut items, &data(1, 0x100, 5, 0), &fake));
        assert_eq!((items[0].tip.as_str(), items[0].hwnd), ("first", 0x100));
    }

    #[test]
    fn hidden_needs_the_state_mask() {
        let fake = Fake { windows: vec![0x100] };
        let mut items = Vec::new();
        let mut d = data(0, 0x100, 5, 0x8);
        d.state = 1;
        d.state_mask = 0;
        apply(&mut items, &d, &fake);
        assert!(!items[0].hidden);
        d.state_mask = 1;
        apply(&mut items, &d, &fake);
        assert!(items[0].hidden);
    }

    #[test]
    fn delete_and_version_always_count_as_a_change() {
        let fake = Fake { windows: vec![0x100] };
        let mut items = Vec::new();
        apply(&mut items, &data(0, 0x100, 5, 0), &fake);
        let mut v = data(4, 0x100, 5, 0);
        v.version = 4;
        assert!(apply(&mut items, &v, &fake));
        assert_eq!(items[0].ver, 4);
        assert!(apply(&mut items, &data(2, 0x100, 5, 0), &fake));
        assert!(items.is_empty());
        assert!(apply(&mut items, &data(2, 0x100, 5, 0), &fake));
    }

    #[test]
    fn unknown_message_changes_nothing() {
        let fake = Fake { windows: vec![0x100] };
        let mut items = Vec::new();
        assert!(!apply(&mut items, &data(9, 0x100, 5, 0), &fake));
        assert!(items.is_empty());
    }

    #[test]
    fn high_bit_handle_is_negative_in_the_item() {
        let fake = Fake { windows: vec![-1] };
        let mut items = Vec::new();
        apply(&mut items, &data(0, 0xFFFF_FFFF, 2, 0), &fake);
        assert_eq!((items[0].key.as_str(), items[0].hwnd), ("-1-2", -1));
    }

    #[test]
    fn snapshot_leaves_out_hidden_iconless_and_owner_icons() {
        let mk = |key: &str, pid: u32, hidden: bool, icon: Option<&str>| TrayItem {
            key: key.into(),
            hwnd: 1,
            uid: 0,
            cb: 0,
            ver: 0,
            tip: "t".into(),
            icon: icon.map(String::from),
            hidden,
            pid,
        };
        let items = vec![
            mk("a", 1, false, Some("i")),
            mk("b", 1, true, Some("i")),
            mk("c", 1, false, None),
            mk("d", 9, false, Some("i")),
        ];
        assert_eq!(snapshot(&items, 9), "[{\"id\":\"a\",\"tip\":\"t\",\"icon\":\"i\"}]");
        assert_eq!(snapshot(&[], 0), "[]");
    }

    #[test]
    fn click_args_pack_cursor_and_message_for_version_4() {
        // a negative y is masked to 16 bits, and a uid with the top bit set becomes a negative lParam
        let (w, l) = click_args(4, -1, 5, 0x8000, 0x201);
        assert_eq!(w, 0x5ffff);
        assert_eq!(l, 0x8000_0201u32 as i32 as isize);
        assert!(l < 0);
    }

    #[test]
    fn click_args_for_older_versions_are_id_and_message() {
        assert_eq!(click_args(0, 0, 0, 0xffff_ffff, 0x202), (-1, 0x202));
    }

    #[test]
    fn opaque_black_stays_opaque_black() {
        assert_eq!(straight_rgba(&[0, 0, 0, 0], &[0, 0, 0, 0]), [0, 0, 0, 255]);
    }

    #[test]
    fn untouched_pixel_is_transparent() {
        assert_eq!(straight_rgba(&[0, 0, 0, 0], &[255, 255, 255, 255]), [0, 0, 0, 0]);
    }

    #[test]
    fn half_transparent_red_comes_back_straight() {
        // BGRA: red at half alpha is (0,0,128) over black and (127,127,255) over white
        let [r, g, b, a] = straight_rgba(&[0, 0, 128, 0], &[127, 127, 255, 0]);
        assert_eq!((r, g, b), (255, 0, 0));
        assert!((120..=136).contains(&a), "alpha {a}");
    }

    #[test]
    fn menu_is_a_small_popup() {
        assert!(small_popup(200, 300, 1920, 1080));
        assert!(!small_popup(1000, 300, 1920, 1080));
        assert!(!small_popup(200, 900, 1920, 1080));
        assert!(small_popup(960, 864, 1920, 1080));
    }
}
