//! Gabay's own windows: the notch, and the dock notches of the other screens. Placement, click-through and the pointer.
//! Styles are set on the window directly: Tauri's own setters re-apply every flag and would hide a window shown without focus.
use crate::{app, log, screens, screens::Screen, set, MAIN};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{Emitter, EventTarget, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{ProcessFailedEventHandler, ScreenCaptureStartingEventHandler};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::Interface;

pub const NOTCH: (i32, i32) = (560, 700); // the tallest panel (with the dock) plus room for the shadow
const REST_AFTER: u32 = 6; // rest() checks, 5 seconds apart
const DOCK: (i32, i32) = (560, 300); // room below for the open dock and its window previews

pub struct Notch {
    pub win: WebviewWindow,
    hwnd: isize,
    size: (i32, i32),
    /// The window takes the mouse (the pointer is on the notch, or the panel is open).
    pub open: AtomicBool,
    /// Full screen on its display, as last told to the page.
    pub fs: AtomicBool,
    /// How many rest() checks in a row found it closed.
    closed_for: AtomicU32,
}

impl Notch {
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }
    pub fn send(&self, event: &str, value: Value) {
        let _ = app().emit_to(EventTarget::webview_window(self.win.label()), event, value);
    }
    /// true: the notch takes the mouse. false: clicks go to whatever is underneath.
    pub fn interactive(&self, on: bool) {
        self.open.store(on, SeqCst);
        if on && self.closed_for.swap(0, SeqCst) >= REST_AFTER {
            self.memory(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
        }
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd(), GWL_EXSTYLE);
            let bits = (WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize;
            let want = if on { ex & !bits } else { ex | bits };
            if want != ex {
                SetWindowLongPtrW(self.hwnd(), GWL_EXSTYLE, want);
            }
            // Hand the keyboard back to the app underneath if a summon had given it to us.
            if !on && GetForegroundWindow() == self.hwnd() {
                if let Some(next) = below(self.hwnd()) {
                    let _ = SetForegroundWindow(next);
                }
            }
        }
    }
    /// Called every 5 seconds: a notch that has stayed closed for 30 gives back the memory its page doesn't need.
    pub fn rest(&self) {
        if self.open.load(SeqCst) {
            self.closed_for.store(0, SeqCst);
        } else if self.closed_for.fetch_add(1, SeqCst) + 1 == REST_AFTER {
            self.memory(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
        }
    }
    fn memory(&self, level: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) {
        let _ = self.win.with_webview(move |w| unsafe {
            if let Ok(core) = w.controller().CoreWebView2().and_then(|c| c.cast::<ICoreWebView2_19>()) {
                let _ = core.SetMemoryUsageTargetLevel(level); // an older WebView2 can't: nothing changes
            }
        });
    }
    pub fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd()) }.as_bool()
    }
    pub fn show(&self, on: bool) {
        let _ = unsafe { ShowWindow(self.hwnd(), if on { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
    }
    /// Back above everything, without taking focus.
    pub fn raise(&self) {
        let _ = unsafe { SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
    }
    /// Twice on purpose: moving to a display with another scale rescales the window on the first call, the second pins it.
    pub fn place(&self, s: &Screen) {
        let r = s.top_centre(self.size.0, self.size.1);
        for _ in 0..2 {
            let _ = unsafe {
                SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE)
            };
        }
    }
    pub fn rect(&self) -> RECT {
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd(), &mut r) };
        r
    }
    /// Keeps Gabay itself out of screenshots and recordings.
    pub fn hide_from_capture(&self, on: bool) {
        let _ = unsafe { SetWindowDisplayAffinity(self.hwnd(), if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) };
    }
}

/// The next window down that a person could be using: visible, not minimized, not one of ours, not a tool window.
fn below(h: HWND) -> Option<HWND> {
    let mut w = h;
    unsafe {
        while let Ok(next) = GetWindow(w, GW_HWNDNEXT) {
            w = next;
            let mut pid = 0;
            GetWindowThreadProcessId(w, Some(&mut pid));
            let ex = GetWindowLongPtrW(w, GWL_EXSTYLE) as u32;
            if pid != std::process::id() && IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() && ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0 {
                return Some(w);
            }
        }
    }
    None
}

/// Must run off the main thread (Tauri needs that thread free to create the window).
pub fn create(label: &str, hash: &str, at: &Screen, size: (i32, i32), show: bool) -> Option<Arc<Notch>> {
    // Occlusion tracking polls every window on the desktop, and a spare renderer is a whole idle process. Drawing in
    // software saves about 90 MB for a page this small; GABAY_GPU=1 turns the graphics card back on, to compare.
    // The notches of all screens share one page process (about 25 MB saved for each extra screen).
    let mut args = String::from(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion,SpareRendererForSitePerProcess --autoplay-policy=no-user-gesture-required --renderer-process-limit=1",
    );
    if std::env::var("GABAY_GPU").as_deref() != Ok("1") {
        args.push_str(" --disable-gpu");
    }
    let r = at.top_centre(size.0, size.1);
    let url = if hash.is_empty() { "index.html".to_owned() } else { format!("index.html#{hash}") };
    let mut b = WebviewWindowBuilder::new(app(), label, WebviewUrl::App(url.into()))
        .title("Gabay")
        .inner_size(f64::from(size.0), f64::from(size.1))
        .position(f64::from(r.left) / at.scale, f64::from(r.top) / at.scale)
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .resizable(false)
        .minimizable(false) // Show desktop minimizes every window that can be; the notch stays
        .maximizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .visible(show)
        .additional_browser_args(&args)
        // The page only ever shows our own UI: no navigation away, no new windows.
        .on_navigation(|u: &Url| u.host_str() == Some("tauri.localhost") || u.scheme() == "tauri")
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny);
    if crate::preview().is_some() {
        b = b.data_directory(crate::data_dir().join("webview"));
    }
    let win = match b.build() {
        Ok(w) => w,
        Err(e) => {
            log("window", &e.to_string());
            return None;
        }
    };
    let hwnd = win.hwnd().ok()?;
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize)); // not in Alt+Tab
    }
    let main = label == MAIN;
    let name = label.to_owned();
    let _ = win.with_webview(move |w| {
        if let Err(e) = unsafe { harden(&w.controller(), main, name) } {
            log("window", &format!("page settings: {}", e.message()));
        }
    });
    let n = Arc::new(Notch { win, hwnd: hwnd.0 as isize, size, open: AtomicBool::new(false), fs: AtomicBool::new(false), closed_for: AtomicU32::new(0) });
    n.interactive(false);
    n.place(at);
    Some(n)
}

/// No browser menu, zoom or shortcuts; screen capture only while a recording runs; a crashed page comes back.
unsafe fn harden(controller: &ICoreWebView2Controller, main: bool, label: String) -> windows_core::Result<()> {
    let core = controller.CoreWebView2()?;
    let s = core.Settings()?;
    s.SetAreDefaultContextMenusEnabled(false)?;
    s.SetIsStatusBarEnabled(false)?;
    s.SetIsZoomControlEnabled(false)?;
    if let Ok(s3) = s.cast::<ICoreWebView2Settings3>() {
        s3.SetAreBrowserAcceleratorKeysEnabled(false)?;
    }
    let mut token = 0;
    let reloads: Mutex<Vec<Instant>> = Mutex::new(vec![]);
    core.add_ProcessFailed(
        &ProcessFailedEventHandler::create(Box::new(move |core, args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            if let Some(a) = args {
                a.ProcessFailedKind(&mut kind)?;
            }
            log(if main { "notch page" } else { "dock page" }, &format!("gone: {}", kind.0));
            if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                crate::restart_after_crash(); // the whole browser went: only a fresh start brings the windows back
                return Ok(());
            }
            if kind != COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                return Ok(()); // a helper process of the browser's, which it restarts itself
            }
            if main && capture::recording::is_on() {
                std::thread::spawn(crate::ipc::recording_stop); // it can't continue: finish its file
            }
            // At most 3 reloads a minute, so a page that crashes on start can't spin forever.
            let mut r = set(&reloads);
            r.retain(|t| t.elapsed() < Duration::from_secs(60));
            if r.len() < 3 {
                r.push(Instant::now());
                if let Some(c) = core {
                    c.Reload()?;
                }
            } else {
                log("window", &format!("{label}: gave up reloading"));
            }
            Ok(())
        })),
        &mut token,
    )?;
    if let Ok(c27) = core.cast::<ICoreWebView2_27>() {
        c27.add_ScreenCaptureStarting(
            &ScreenCaptureStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(a) = args {
                    a.SetCancel(!(main && capture::recording::is_on()))?;
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// Every notch window by the id of its display; the main one apart.
#[derive(Default)]
pub struct Windows {
    pub main: Option<Arc<Notch>>,
    pub docks: HashMap<i64, Arc<Notch>>,
    /// The display the main notch is on.
    pub placed_on: i64,
}
impl Windows {
    pub fn all(&self) -> Vec<Arc<Notch>> {
        self.main.iter().chain(self.docks.values()).cloned().collect()
    }
}

pub fn create_dock(at: &Screen, show: bool) -> Option<Arc<Notch>> {
    create(&format!("dock-{}", at.id), "mini=1", at, DOCK, show)
}

/// A click-through window hears nothing of the mouse, so this follows the pointer and tells the page under it, as
/// Electron's `forward: true` did. While a notch takes the mouse, its page gets the real events instead.
pub fn follow_pointer() {
    std::thread::spawn(|| {
        let mut last: Option<(String, i32, i32)> = None;
        loop {
            let g = crate::gabay();
            let deaf = g.mouse_locked.load(SeqCst) || g.locked.load(SeqCst);
            let at = if deaf { None } else { screens::cursor() };
            let over = at.and_then(|p| {
                let wins = set(&g.windows).all();
                wins.into_iter().filter(|n| n.visible()).find_map(|n| {
                    let r = n.rect();
                    (p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom).then_some((n, p.x - r.left, p.y - r.top))
                })
            });
            let now = over.as_ref().map(|(n, x, y)| (n.win.label().to_owned(), *x, *y));
            if now != last {
                if let Some((label, ..)) = &last {
                    if now.as_ref().map(|n| &n.0) != Some(label) {
                        let _ = app().emit_to(EventTarget::webview_window(label), "overlay:pointer", Value::Null);
                    }
                }
                if let Some((n, x, y)) = &over {
                    if !n.open.load(SeqCst) {
                        let scale = f64::from(n.rect().right - n.rect().left) / f64::from(n.size.0);
                        n.send("overlay:pointer", json!([f64::from(*x) / scale, f64::from(*y) / scale]));
                    }
                }
                last = now;
            }
            std::thread::sleep(Duration::from_millis(if over.is_some() { 16 } else { 60 }));
        }
    });
}

/// Puts the keyboard in the page. The helper has already handed over the right to come to the front where needed.
pub fn focus(n: &Notch) {
    n.interactive(true);
    unsafe {
        let _ = SetForegroundWindow(n.hwnd());
    }
    let win = n.win.clone();
    let _ = app().run_on_main_thread(move || {
        if let Ok(h) = win.hwnd() {
            let _ = unsafe { SetFocus(Some(h)) };
        }
        let _ = win.with_webview(|w| {
            let _ = unsafe { w.controller().MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
        });
    });
}

/// Dev only: saves what the (never visible) page shows as a PNG, then quits.
pub fn save_picture(n: &Notch, path: std::path::PathBuf) {
    use webview2_com::CapturePreviewCompletedHandler;
    use windows::Win32::System::Com::STGM_READWRITE;
    use windows::Win32::System::Com::STGM_CREATE;
    use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
    let _ = n.win.with_webview(move |w| unsafe {
        let name = windows_core::HSTRING::from(path.as_os_str());
        let done = CapturePreviewCompletedHandler::create(Box::new(|r| {
            if let Err(e) = r {
                eprintln!("preview: {e}");
            }
            app().exit(0);
            Ok(())
        }));
        let r = SHCreateStreamOnFileEx(&name, (STGM_READWRITE | STGM_CREATE).0, 0x80, true, None)
            .and_then(|s| w.controller().CoreWebView2()?.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &s, &done));
        if let Err(e) = r {
            eprintln!("preview: {e}");
            app().exit(1);
        }
    });
}

pub fn from_label(label: &str) -> Option<Arc<Notch>> {
    set(&crate::gabay().windows).all().into_iter().find(|n| n.win.label() == label)
}

pub fn destroy(n: &Notch) {
    if let Some(w) = app().get_webview_window(n.win.label()) {
        let _ = w.destroy();
    }
}
