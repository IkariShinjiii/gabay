//! Gabay: a black notch at the top of the screen. This is the part around the page: windows, settings, the helper's events.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod dock;
mod helper;
mod ipc;
mod login;
mod notch;
mod os;
mod screens;

use notch::{Notch, Windows};
use screens::Screen;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use store::settings::{self as saved, Settings};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::AppHandle;

pub const MAIN: &str = "notch";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Installed builds only: updates, the login item. A debug build is a developer's.
pub const PACKAGED: bool = !cfg!(debug_assertions);
/// The collapsed notch's height: the band kept free at the top, and the strip Smart hide watches.
const BAND: i32 = 24;

/// Everything Gabay knows while it runs.
#[derive(Default)]
pub struct Gabay {
    settings: Mutex<Settings>,
    /// Settings changes run one at a time: each reads the last one's result.
    changing: Mutex<()>,
    pub windows: Mutex<Windows>,
    hotkey: Mutex<Option<String>>,
    hotkey_pause: AtomicU64,
    /// A game holds the mouse (hidden or locked pointer): no notch listens to the pointer at all.
    pub mouse_locked: AtomicBool,
    /// The PC is locked, or its session is away.
    pub locked: AtomicBool,
    /// Gabay is up because the Start menu is.
    start_shown: AtomicBool,
    /// The Start menu is in front, whatever the settings.
    pub start_open: AtomicBool,
    pub start_closed: Mutex<Option<Instant>>,
    win_key_sent: Mutex<Option<bool>>,
    note_access: Mutex<Option<String>>,
    pub media: Mutex<Value>,
    pub wins: Mutex<Vec<dock::Win>>,
    pub groups: Mutex<Vec<dock::Group>>,
    pub tray: Mutex<Vec<Value>>,
    pub file_hits: Mutex<HashMap<String, String>>,
    pub recent_hits: Mutex<HashMap<String, String>>,
    pub file_seq: AtomicU64,
    pub file_ask: AtomicU64,
    pub mixer_paths: Mutex<HashMap<u32, String>>,
    pub wifi: Mutex<Value>,
    pub update: Mutex<Value>,
    update_retry_at: AtomicI64,
    nudges: Mutex<Vec<Instant>>,
}

static APP: OnceLock<AppHandle> = OnceLock::new();
static JOBS: OnceLock<Sender<Job>> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();

pub fn gabay() -> &'static Gabay {
    static G: OnceLock<Gabay> = OnceLock::new();
    G.get_or_init(Gabay::default)
}
pub fn app() -> &'static AppHandle {
    APP.get().expect("set before any window exists")
}
/// A lock that a panic elsewhere can't take away for good.
pub fn set<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
pub fn settings() -> Settings {
    set(&gabay().settings).clone()
}
pub fn log(place: &str, message: &str) {
    store::diag::log_error(place, message);
}
fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Dev only: GABAY_PREVIEW=<tab> draws that tab in a window nobody sees, saves a picture to GABAY_PREVIEW_OUT and quits.
/// It registers no hotkey or tray icon, starts no helper, reads no clipboard and uses a throwaway data folder.
pub fn preview() -> Option<&'static str> {
    static P: OnceLock<Option<String>> = OnceLock::new();
    P.get_or_init(|| std::env::var("GABAY_PREVIEW").ok().filter(|p| !PACKAGED && !p.is_empty())).as_deref()
}
/// The Electron version's folder, so settings, pins, notes and to-dos carry over. A debug build keeps to its own.
pub fn data_dir() -> PathBuf {
    if preview().is_some() {
        return std::env::temp_dir().join("gabay-preview-rs");
    }
    let base = std::env::var_os("APPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join(if PACKAGED { "gabay" } else { "gabay-dev" })
}

// --- sending to the pages ---
fn main_notch() -> Option<std::sync::Arc<Notch>> {
    set(&gabay().windows).main.clone()
}
pub fn send(event: &str, v: Value) {
    if let Some(n) = main_notch() {
        n.send(event, v);
    }
}
fn send_docks(event: &str, v: &Value) {
    let docks: Vec<_> = set(&gabay().windows).docks.values().cloned().collect();
    docks.iter().for_each(|d| d.send(event, v.clone()));
}
pub fn send_all(event: &str, v: Value) {
    send_docks(event, &v);
    send(event, v);
}

// --- work that touches windows or the helper runs here, in order, never on the main thread ---
enum Job {
    /// Screens or scaling changed: place now, and again once the burst is over.
    Displays,
    Place,
    Lock,
    Unlock,
    Recover,
    Summon,
}
fn job(j: Job) {
    if let Some(tx) = JOBS.get() {
        let _ = tx.send(j);
    }
}
fn work(rx: std::sync::mpsc::Receiver<Job>) {
    let mut later: Vec<(Instant, Job)> = vec![];
    loop {
        // The pointer check for Follow mouse, only with more than one display and never while locked.
        let follow = settings().follow_mouse;
        let next = later.iter().map(|(t, _)| t.saturating_duration_since(Instant::now())).min();
        let wait = next.unwrap_or(Duration::from_secs(3600)).min(Duration::from_millis(if follow { 500 } else { 3_600_000 }));
        let got = match rx.recv_timeout(wait) {
            Ok(j) => Some(j),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let after = |ms| Instant::now() + Duration::from_millis(ms);
        match got {
            Some(Job::Displays) => {
                place();
                later.retain(|(_, j)| !matches!(j, Job::Place));
                later.push((after(1500), Job::Place));
            }
            Some(Job::Place) => place(),
            Some(Job::Lock) => on_lock(),
            Some(Job::Unlock) => {
                gabay().locked.store(false, SeqCst);
                send("overlay:lock", false.into());
                job(Job::Recover);
            }
            // Unlocking or waking can bring other screens and scaling, and Windows can show its taskbar again.
            Some(Job::Recover) => {
                later.retain(|(_, j)| !matches!(j, Job::Place));
                later.extend([300, 2000, 6000].map(|ms| (after(ms), Job::Place)));
                if settings().hide_taskbar {
                    std::thread::spawn(|| {
                        std::thread::sleep(Duration::from_secs(2));
                        apply_taskbar();
                    });
                }
            }
            Some(Job::Summon) => summon(),
            None if follow && !gabay().locked.load(SeqCst) => {
                let all = screens::all();
                let on = screens::cursor().and_then(|p| all.iter().find(|s| s.holds(p.x, p.y)).map(|s| s.id));
                if all.len() > 1 && on.is_some_and(|id| id != set(&gabay().windows).placed_on) {
                    place();
                }
            }
            None => {}
        }
        let now = Instant::now();
        let due = later.iter().any(|(t, _)| *t <= now);
        later.retain(|(t, _)| *t > now);
        if due {
            place(); // only Place is ever put off
        }
    }
}

/// Opens the panel with the caret in the search field.
fn summon() {
    // A game has the mouse: taking focus now would throw the player out of the match.
    if gabay().mouse_locked.load(SeqCst) {
        return;
    }
    if let Some(n) = main_notch() {
        notch::focus(&n);
        n.send("overlay:summon", Value::Null);
    }
}

/// Locking closes the panel and lets go of the mouse, so nothing is left open on screen for whoever comes next.
fn on_lock() {
    let g = gabay();
    g.locked.store(true, SeqCst);
    let all = set(&g.windows).all();
    all.iter().for_each(|n| n.interactive(false));
    send_docks("dock:close", &Value::Null);
    send("overlay:lock", true.into());
}

pub fn target_screen() -> Option<Screen> {
    let s = settings();
    screens::target(&screens::all(), s.display_id, s.follow_mouse)
}

fn place() {
    let Some(at) = target_screen() else { return };
    let main = {
        let mut w = set(&gabay().windows);
        w.placed_on = at.id;
        w.main.clone()
    };
    if let Some(n) = main {
        n.place(&at);
    }
    apply_cover();
    sync_docks();
    apply_reserve(); // after the docks, so each band can sit under its screen's notch
}

/// While the taskbar is hidden, every other screen gets a dock notch (the taskbar is gone there too). Following the mouse
/// moves the main notch between screens, so then each screen keeps one and the notch's own screen hides it.
fn sync_docks() {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = set(&ONE);
    let g = gabay();
    let s = settings();
    let all = if s.hide_taskbar && preview().is_none() { screens::all() } else { vec![] };
    let placed_on = set(&g.windows).placed_on;
    let want: Vec<&Screen> = all.iter().filter(|d| s.follow_mouse || d.id != placed_on).collect();
    let gone: Vec<_> = {
        let mut w = set(&g.windows);
        let ids: Vec<i64> = w.docks.keys().copied().filter(|id| !want.iter().any(|d| d.id == *id)).collect();
        ids.iter().filter_map(|id| w.docks.remove(id)).collect()
    };
    gone.iter().for_each(|d| notch::destroy(d));
    for at in want {
        let here = at.id == placed_on;
        let have = set(&g.windows).docks.get(&at.id).cloned();
        let Some(d) = have else {
            if let Some(d) = notch::create_dock(at, !here) {
                set(&g.windows).docks.insert(at.id, d);
            }
            continue;
        };
        d.place(at);
        if here && d.visible() {
            // closed as it hides, so it can't come back open and holding the mouse
            d.interactive(false);
            d.send("dock:close", Value::Null);
            d.show(false);
        } else if !here && !d.visible() {
            d.show(true);
        }
    }
}

/// After Show desktop: every notch back in front. A dock notch hidden on purpose (Follow mouse) stays hidden.
pub fn keep_notches_up() {
    let (all, hidden) = {
        let w = set(&gabay().windows);
        (w.all(), w.docks.get(&w.placed_on).map(|d| d.win.label().to_owned()))
    };
    for n in all.iter().filter(|n| Some(n.win.label()) != hidden.as_deref()) {
        n.show(true);
        n.raise();
    }
}

// --- settings that the helper carries out ---
/// The strip kept free across the top of every display, in physical pixels, each under that display's own notch window.
fn apply_reserve() {
    if preview().is_some() {
        return;
    }
    if !settings().reserve_top {
        helper::call("appbar", "off");
        return;
    }
    let groups: Vec<String> = {
        let w = set(&gabay().windows);
        let one = |d: &Screen| {
            let n = if d.id == w.placed_on { w.main.as_ref() } else { w.docks.get(&d.id) };
            let r = d.rect;
            format!("{} {} {} {} {} {}", r.left, r.top, r.right, r.bottom, d.px(BAND), n.map_or(0, |n| n.hwnd().0 as isize))
        };
        screens::all().iter().map(one).collect()
    };
    helper::call("appbar", &groups.join(";"));
}
/// Smart hide: the helper watches the strip the collapsed notch sits in and says when another app's window is under it.
fn apply_cover() {
    if preview().is_some() {
        return;
    }
    let at = target_screen().filter(|_| settings().visibility == "smart");
    let Some(d) = at else {
        helper::call("cover", "off");
        send("overlay:covered", false.into());
        return;
    };
    let (cx, half) = (d.rect.left + d.width() / 2, d.px(130)); // the notch's width plus room for a toast's growth
    helper::call("cover", &format!("{} {} {} {}", cx - half, d.rect.top, cx + half, d.rect.top + d.px(BAND)));
}
/// The Windows key is taken over only while Gabay can show: over a full-screen app or a game it must reach Windows.
fn sync_win_key(force: bool) {
    let g = gabay();
    let s = settings();
    let fs = main_notch().is_some_and(|n| n.fs.load(SeqCst));
    let want = preview().is_none() && s.hide_taskbar && s.win_key && !fs && !g.mouse_locked.load(SeqCst);
    {
        let mut sent = set(&g.win_key_sent);
        if !force && *sent == Some(want) {
            return;
        }
        *sent = Some(want);
    }
    helper::call("winkey", if want { "1" } else { "0" });
}
/// Hides the taskbar with Windows' own auto-hide. The person's earlier choice is saved first and put back when this is
/// turned off, when Gabay quits (the helper does it as it exits), or on the next start if Gabay was killed.
fn apply_taskbar() {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = set(&ONE);
    if preview().is_some() || !helper::running() {
        return;
    }
    let bit = |b: bool| if b { "1" } else { "0" };
    let s = settings();
    if s.hide_taskbar {
        let was = match s.taskbar_was_auto_hide {
            Some(w) => w,
            None => {
                let Some(w) = helper::call("tbget", "").as_bool() else { return };
                change_settings(|now| Settings { taskbar_was_auto_hide: Some(w), ..now.clone() });
                w
            }
        };
        helper::call("tbset", &format!("1 {}", bit(was)));
        helper::call("tbhide", bit(s.taskbar_full));
        helper::call("tray", &if s.tray_icons { format!("on {}", std::process::id()) } else { "off".into() });
        helper::call("wins", "on");
        sync_win_key(true);
        return;
    }
    sync_win_key(true);
    helper::call("tbhide", "0"); // also undoes a hide left over from a run that was killed
    helper::call("tray", "off");
    set(&gabay().tray).clear();
    send("overlay:tray", json!([]));
    helper::call("wins", "off");
    set(&gabay().wins).clear();
    send("overlay:windows", json!([]));
    if let Some(was) = s.taskbar_was_auto_hide {
        if helper::yes("tbset", bit(was)) {
            change_settings(|now| Settings { taskbar_was_auto_hide: None, ..now.clone() });
        }
    }
}

// --- settings ---
pub fn change_settings(f: impl FnOnce(&Settings) -> Settings) {
    let next = {
        let mut s = set(&gabay().settings);
        *s = f(&s);
        s.clone()
    };
    if let Err(e) = saved::save(&next) {
        log("settings", &format!("not saved: {}", e.kind()));
    }
}
/// What a dock notch needs to look like the main one; nothing else of the settings.
pub fn dock_look() -> Value {
    let s = settings();
    json!({ "accent": s.accent, "language": s.language, "visibility": s.visibility, "openOnClick": s.open_on_click })
}
pub fn snapshot() -> Value {
    let all = screens::all();
    let outside = all.iter().filter(|o| !o.internal).count();
    let one = |(i, d): (usize, &Screen)| {
        let label = if d.internal { "Laptop screen".into() } else if outside > 1 { format!("External {}", i + 1) } else { "External screen".into() };
        let (w, h) = (f64::from(d.width()) / d.scale, f64::from(d.height()) / d.scale);
        json!({ "id": d.id, "label": label, "detail": format!("{w:.0}x{h:.0}{}", if d.primary { ", main" } else { "" }) })
    };
    json!({
        "settings": settings(),
        "activeHotkey": *set(&gabay().hotkey),
        "hotkeys": saved::HOTKEYS,
        "version": VERSION,
        "notificationAccess": *set(&gabay().note_access),
        "collapseRange": { "min": saved::COLLAPSE_MIN, "max": saved::COLLAPSE_MAX },
        "displays": all.iter().enumerate().map(one).collect::<Vec<_>>()
    })
}
/// One place applies a settings change, for both the Settings tab and Reset. Every field is checked by sanitize.
pub fn apply_patch(patch: &Value) -> Value {
    let g = gabay();
    let _one = set(&g.changing);
    let old = settings();
    // Two are Gabay's own records: a patch (or Reset's defaults) never overwrites them.
    change_settings(|now| Settings {
        taskbar_was_auto_hide: now.taskbar_was_auto_hide,
        shinji_url: now.shinji_url.clone(),
        ..saved::sanitize(patch, now)
    });
    let new = settings();
    // Also retried when the same hotkey is picked again: the app that held it may have exited since.
    let picked = patch.get("hotkey").is_some();
    if new.hotkey != old.hotkey || (picked && set(&g.hotkey).as_ref() != Some(&new.hotkey)) {
        apply_hotkey();
    }
    if new.display_id != old.display_id || new.follow_mouse != old.follow_mouse {
        job(Job::Place); // also wakes the worker, which reads Follow mouse
    }
    helper::call("notes", if new.notifications && preview().is_none() { "on" } else { "off" });
    if new.reserve_top != old.reserve_top {
        apply_reserve();
    }
    if new.visibility != old.visibility {
        apply_cover();
    }
    let bar = |s: &Settings| (s.hide_taskbar, s.taskbar_full, s.tray_icons, s.win_key);
    if bar(&new) != bar(&old) {
        apply_taskbar();
    }
    if new.hide_taskbar != old.hide_taskbar {
        sync_docks();
    }
    send_docks("dock:look", &dock_look());
    if new.update_channel != old.update_channel && PACKAGED {
        std::thread::spawn(look_for_update);
    }
    snapshot()
}

// --- the hotkey ---
/// The saved choice first, then the other candidates: another app may own a combination.
fn apply_hotkey() {
    if preview().is_some() {
        return;
    }
    let want = settings().hotkey;
    let rest = saved::HOTKEYS.iter().filter(|k| **k != want).map(|k| (*k).to_owned());
    let got = os::set_hotkey(std::iter::once(want.clone()).chain(rest).collect());
    *set(&gabay().hotkey) = got;
}
/// While Settings records a new hotkey, the current one is let go so pressing it is recorded instead of summoning. It
/// comes back by itself after 20 s in case the page never says it is done.
pub fn pause_hotkey(on: bool) -> bool {
    if preview().is_some() {
        return false;
    }
    let g = gabay();
    let mine = g.hotkey_pause.fetch_add(1, SeqCst) + 1;
    if on {
        os::set_hotkey(vec![]);
        *set(&g.hotkey) = None;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(20));
            if g.hotkey_pause.load(SeqCst) == mine && set(&g.hotkey).is_none() {
                apply_hotkey();
            }
        });
    } else if set(&g.hotkey).is_none() {
        apply_hotkey();
    }
    true
}

// --- updates ---
/// A found update installs by itself once the person has been away for 3 minutes, with nothing full screen and no
/// recording running (unless automatic updates are off).
pub fn look_for_update() {
    if !PACKAGED {
        return;
    }
    let found = online::updater::check(&settings().update_channel, VERSION);
    let mut now = set(&gabay().update);
    if found.is_object() && found["version"] != now["version"] {
        send("overlay:update", found.clone());
    }
    *now = found;
}
pub fn install_update() -> bool {
    let ok = PACKAGED && online::updater::install(|p| send("overlay:update-progress", p));
    if ok {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(500));
            app().exit(0);
        });
    }
    ok
}
fn update_loop() {
    std::thread::sleep(Duration::from_secs(20));
    let g = gabay();
    let mut checked: Option<Instant> = None;
    loop {
        if checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(3600)) {
            checked = Some(Instant::now());
            look_for_update();
        }
        let fs = main_notch().is_some_and(|n| n.fs.load(SeqCst));
        let busy = fs || g.mouse_locked.load(SeqCst) || capture::recording::is_on();
        let ready = set(&g.update).is_object() && settings().auto_update && now_ms() >= g.update_retry_at.load(SeqCst);
        if ready && !busy && os::idle_seconds() >= 180 && !install_update() {
            g.update_retry_at.store(now_ms() + 3_600_000, SeqCst); // try again in an hour
        }
        std::thread::sleep(Duration::from_secs(30));
    }
}

// --- what the helper reports (everything in it is other programs' data) ---
fn on_helper(e: helper::Event) {
    let g = gabay();
    match e {
        helper::Event::Ready => {
            helper::call("notes", if settings().notifications { "on" } else { "off" });
            apply_reserve();
            apply_cover();
            apply_taskbar();
        }
        helper::Event::Gone => {
            // Never leave the notch hidden, or a camera dot lit, because the helper went away.
            on_fullscreen("0");
            *set(&g.media) = Value::Null;
            send("overlay:media", Value::Null);
            set(&g.wins).clear();
            dock::push();
            on_start(false);
            send("overlay:privacy", json!({ "mic": [], "cam": [] }));
            *set(&g.win_key_sent) = None;
        }
        helper::Event::Line(kind, rest) => {
            let json = || serde_json::from_str::<Value>(&rest).ok();
            match kind.as_str() {
                "fs" => on_fullscreen(&rest),
                "start" => on_start(rest == "1"),
                "winkey" => on_win_key(),
                "cover" if settings().visibility == "smart" => send("overlay:covered", (rest == "1").into()),
                "noteaccess" => {
                    let ok = (1..=40).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphabetic());
                    *set(&g.note_access) = ok.then(|| rest.clone());
                }
                "media" => {
                    if let Some(raw) = json() {
                        let next = media(&raw, &set(&g.media));
                        *set(&g.media) = next.clone();
                        send("overlay:media", next);
                    }
                }
                "wins" => {
                    if let Some(raw) = json() {
                        *set(&g.wins) = if settings().hide_taskbar { dock::take_wins(&raw) } else { vec![] };
                        dock::push();
                    }
                }
                "tray" => {
                    if let Some(raw) = json() {
                        let s = settings();
                        let icons = if s.hide_taskbar && s.tray_icons { dock::take_tray(&raw) } else { vec![] };
                        *set(&g.tray) = icons.clone();
                        send_all("overlay:tray", icons.into());
                    }
                }
                "priv" => {
                    if let Some(raw) = json() {
                        let names = |v: &Value| -> Vec<String> {
                            let texts = v.as_array().into_iter().flatten().filter_map(Value::as_str);
                            texts.take(8).map(|t| t.chars().take(60).collect()).collect()
                        };
                        send("overlay:privacy", json!({ "mic": names(&raw["mic"]), "cam": names(&raw["cam"]) }));
                    }
                }
                "note" => {
                    if let Some(raw) = json() {
                        on_note(&raw);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Now playing. Art comes only when the track changes; the last one is kept otherwise. Only image data passes.
fn media(raw: &Value, last: &Value) -> Value {
    if !raw.is_object() {
        return Value::Null;
    }
    let art = match raw["art"].as_str() {
        Some(a) => {
            let ok = a.strip_prefix("image/").and_then(|r| r.split_once(";base64,"));
            let ok = ok.is_some_and(|(t, d)| matches!(t, "png" | "jpeg" | "jpg" | "gif" | "bmp" | "webp") && dock::is_base64(d));
            if ok { format!("data:{a}") } else { String::new() }
        }
        None => last["art"].as_str().unwrap_or("").to_owned(),
    };
    let t = |k: &str| dock::text(&raw[k], 200).unwrap_or_default();
    json!({ "title": t("title"), "artist": t("artist"), "app": t("app"), "playing": raw["playing"] == true, "duration": raw["duration"].as_f64().unwrap_or(0.0), "art": art })
}

fn on_note(raw: &Value) {
    let s = settings();
    if !s.notifications || !raw.is_object() {
        return;
    }
    let quiet = s.dnd_until == -1 || now_ms() < s.dnd_until; // do not disturb: listed in the inbox, not shown
    // Windows is silent while its own Do not disturb is on, so Gabay plays the sound instead (if wanted).
    let sound = !quiet && s.note_sound && helper::yes("dnd", "");
    let part = |k: &str, max| if s.note_preview { dock::text(&raw[k], max) } else { None };
    let mut n = json!({
        "app": dock::text(&raw["app"], 80).unwrap_or_else(|| "Notification".into()),
        "title": part("title", 120), "body": part("body", 240), "sound": sound, "quiet": quiet
    });
    if let Some(id) = raw["id"].as_u64() {
        n["id"] = id.into();
    }
    send("overlay:note", n);
}

/// "0", "0 1" (a game in a window is aiming) or "1 left top right bottom[ captured]", in physical pixels.
fn parse_fs(rest: &str) -> (Option<(i32, i32)>, bool) {
    let n: Vec<i32> = rest.split(' ').filter_map(|x| x.parse().ok()).collect();
    match n[..] {
        [1, l, t, r, b] => (Some(((l + r) / 2, (t + b) / 2)), false),
        [1, l, t, r, b, held] => (Some(((l + r) / 2, (t + b) / 2)), held == 1),
        _ => (None, n == [0, 1]),
    }
}
fn on_fullscreen(rest: &str) {
    let g = gabay();
    let (centre, held) = parse_fs(rest);
    if g.mouse_locked.swap(held, SeqCst) != held {
        let all = set(&g.windows).all();
        all.iter().for_each(|n| n.interactive(false));
    }
    let all = screens::all();
    let on = centre.and_then(|(x, y)| all.iter().find(|s| s.holds(x, y))).map(|s| s.id);
    let (main, docks) = {
        let w = set(&g.windows);
        let docks: Vec<_> = w.docks.iter().map(|(id, d)| (*id, d.clone())).collect();
        (w.main.clone().map(|m| (w.placed_on, m)), docks)
    };
    // each other screen's dock notch steps aside only for a full-screen app on its own screen
    for (id, n) in main.into_iter().chain(docks) {
        let fs = on == Some(id);
        if n.fs.swap(fs, SeqCst) != fs {
            n.send("overlay:fullscreen", fs.into());
        }
    }
    sync_win_key(false);
}

/// While Gabay stands in for the taskbar, it comes up with the Start menu, as the taskbar does. That is also the way in
/// over a full-screen game: Start is in front of the game then.
fn on_start(open: bool) {
    let g = gabay();
    if g.start_open.swap(open, SeqCst) && !open {
        *set(&g.start_closed) = Some(Instant::now());
    }
    let show = open && settings().hide_taskbar && preview().is_none();
    if g.start_shown.swap(show, SeqCst) == show {
        return;
    }
    if show {
        g.mouse_locked.store(false, SeqCst);
        if let Some(n) = main_notch() {
            if n.fs.swap(false, SeqCst) {
                n.send("overlay:fullscreen", false.into());
            }
        }
        sync_win_key(false);
    }
    send("overlay:start", show.into());
}

/// A tap of the Windows key that was kept from opening Start: Gabay opens instead, or closes if it is open.
fn on_win_key() {
    let Some(n) = main_notch() else { return };
    if gabay().mouse_locked.load(SeqCst) || n.fs.load(SeqCst) {
        helper::call("startmenu", ""); // Gabay can't take focus over a game, so Start opens as usual
    } else if n.open.load(SeqCst) {
        n.send("overlay:dismiss", Value::Null);
    } else {
        // Windows gives Gabay no right to the front for a key the helper saw: the helper hands it over first.
        helper::call("ownfocus", &(n.hwnd().0 as isize).to_string());
        job(Job::Summon);
    }
}

/// The browser behind the page is gone, windows and all. Not when that happens right after starting, or it could loop.
pub fn restart_after_crash() {
    let long_enough = STARTED.get().is_some_and(|t| t.elapsed() > Duration::from_secs(60));
    std::thread::spawn(move || {
        shut_down();
        if long_enough {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).arg("--again").spawn();
            }
        }
        std::process::exit(1);
    });
}

fn shut_down() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        os::stop();
        store::clips::stop();
        launcher::downloads::stop();
        capture::recording::stop(); // flush whatever a recording in progress has buffered
        helper::stop();
    });
}

/// This process, its helper and its browser processes, from (id, parent id, program). By name too: an app opened from
/// Gabay is its child as well, and Windows reuses ids, so an older program can look like one.
fn own_processes(me: u32, all: &[(u32, u32, String)]) -> Vec<u32> {
    let mut ours = vec![me];
    let mut i = 0;
    while i < ours.len() {
        let of = ours[i];
        for (id, parent, name) in all {
            let kind = ["msedgewebview2.exe", "gabay-native.exe"].iter().any(|n| name.eq_ignore_ascii_case(n));
            if *parent == of && kind && !ours.contains(id) {
                ours.push(*id);
            }
        }
        i += 1;
    }
    ours
}

/// Gabay is never what a game should wait for: it and its browser processes run below normal priority.
fn lower_priority() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::Threading::*;
    let mut all: Vec<(u32, u32, String)> = vec![];
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let end = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            all.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..end])));
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        for pid in own_processes(std::process::id(), &all) {
            if let Ok(p) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) {
                let _ = SetPriorityClass(p, BELOW_NORMAL_PRIORITY_CLASS);
                let _ = CloseHandle(p);
            }
        }
    }
}

fn tray_icon(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Show Gabay", true, None::<&str>)?;
    let login = CheckMenuItem::with_id(app, "login", "Launch at login", PACKAGED, login::is_on(), None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &login, &PredefinedMenuItem::separator(app)?, &quit])?;
    TrayIconBuilder::with_id("gabay")
        .icon(tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        .tooltip("Gabay")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|_, e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                job(Job::Summon);
            }
        })
        .on_menu_event(move |app, e| match e.id().as_ref() {
            "show" => job(Job::Summon),
            "login" => {
                login::turn(!login::is_on());
                let _ = login.set_checked(login::is_on());
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// Everything after the window system is up. Runs on its own thread: windows can't be made on the main one.
fn start() {
    let g = gabay();
    let Some(at) = target_screen() else { return log("start", "no display") };
    let hash = preview().map(|p| format!("preview={p}")).unwrap_or_default();
    set(&g.windows).placed_on = at.id;
    // A preview's window is shown far outside every screen: a hidden page would not draw.
    let at = match preview() {
        Some(_) => Screen { rect: windows::Win32::Foundation::RECT { left: -20_000, top: 0, right: -18_080, bottom: 1080 }, scale: 1.0, ..at },
        None => at,
    };
    let Some(n) = notch::create(MAIN, &hash, &at, notch::NOTCH, true) else {
        app().exit(1);
        return;
    };
    set(&g.windows).main = Some(n.clone());
    std::thread::spawn(launcher::apps::ensure_index); // so the first search is instant
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(5));
        let all = set(&gabay().windows).all();
        all.iter().for_each(|n| n.rest());
    });
    if preview().is_some() {
        let wait = std::env::var("GABAY_PREVIEW_WAIT").ok().and_then(|w| w.parse().ok()).unwrap_or(2500);
        std::thread::sleep(Duration::from_millis(wait));
        match std::env::var_os("GABAY_PREVIEW_OUT") {
            Some(out) => notch::save_picture(&n, out.into()),
            None => app().exit(0),
        }
        return;
    }
    let (tx, rx) = channel();
    let _ = JOBS.set(tx);
    std::thread::spawn(move || work(rx));
    os::listen(|e| {
        job(match e {
            os::Os::Hotkey | os::Os::SecondLaunch => Job::Summon,
            os::Os::Lock => Job::Lock,
            os::Os::Unlock => Job::Unlock,
            os::Os::Resume => Job::Recover,
            os::Os::Displays => Job::Displays,
        });
    });
    apply_hotkey();
    notch::follow_pointer();
    helper::start(on_helper);
    sync_docks();
    store::clips::start();
    launcher::downloads::start(|d| send("overlay:download", d), |name| {
        send("overlay:download-done", name.chars().take(200).collect::<String>().into());
    });
    if PACKAGED {
        login::first_run();
        std::thread::spawn(update_loop);
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(3));
        quick::get(); // so the first Controls tab opens with real values instead of a spinner
        std::thread::sleep(Duration::from_secs(3));
        lower_priority();
    });
}

/// Windows moves a window out of space an app bar has just reserved, which would push the notch below its own band. It
/// goes straight back. A few returns in a row is the limit, so this can never bounce back and forth.
fn on_moved() {
    let g = gabay();
    let Some(n) = main_notch() else { return };
    let placed_on = set(&g.windows).placed_on;
    let Some(at) = screens::all().into_iter().find(|s| s.id == placed_on) else { return };
    let (want, now) = (at.top_centre(notch::NOTCH.0, notch::NOTCH.1), n.rect());
    if (now.left - want.left).abs() <= 2 && (now.top - want.top).abs() <= 2 {
        return;
    }
    let mut nudges = set(&g.nudges);
    nudges.retain(|t| t.elapsed() < Duration::from_secs(10));
    if nudges.len() < 5 {
        nudges.push(Instant::now());
        drop(nudges);
        n.place(&at);
    }
}

fn main() {
    let _ = STARTED.set(Instant::now());
    if std::env::args().any(|a| a == "--again") {
        std::thread::sleep(Duration::from_secs(2)); // the crashed Gabay is still leaving
    }
    if preview().is_none() && !os::first_instance() {
        return;
    }
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    store::init(dir.clone());
    online::init(dir.clone());
    launcher::init(dir);
    std::panic::set_hook(Box::new(|p| {
        let at = p.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        log("main", &format!("panic at {at}")); // the place only: a message could hold someone's data
    }));
    let mut s = saved::load();
    if s.review_at == 0 && preview().is_none() {
        s.review_at = now_ms() + 3 * 86_400_000; // ask for a review once, three days after the first start
        let _ = saved::save(&s);
    }
    *set(&gabay().settings) = s;
    let built = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![ipc::overlay_call, ipc::overlay_interactive, ipc::rec_chunk])
        .on_window_event(|w, e| {
            if w.label() == MAIN && preview().is_none() && matches!(e, tauri::WindowEvent::Moved(_)) {
                std::thread::spawn(on_moved);
            }
        })
        .setup(|a| {
            let _ = APP.set(a.handle().clone());
            if preview().is_none() {
                tray_icon(a)?;
            }
            std::thread::spawn(start);
            Ok(())
        })
        .build(tauri::generate_context!());
    match built {
        Ok(a) => a.run(|_, e| match e {
            // a dock notch closing (a screen unplugged) must not end Gabay
            tauri::RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
            tauri::RunEvent::Exit => shut_down(),
            _ => {}
        }),
        Err(e) => {
            eprintln!("gabay: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_gabays_own_processes_are_its_own() {
        let p = |id, parent, name: &str| (id, parent, name.to_owned());
        let all = [p(1, 0, "Gabay.exe"), p(2, 1, "gabay-native.exe"), p(3, 1, "msedgewebview2.exe"), p(4, 3, "msedgewebview2.exe"), p(5, 1, "notepad.exe"), p(6, 4, "other.exe"), p(7, 6, "msedgewebview2.exe")];
        assert_eq!(own_processes(1, &all), [1, 2, 3, 4]);
    }
    #[test]
    fn full_screen_lines() {
        assert_eq!(parse_fs("0"), (None, false));
        assert_eq!(parse_fs("0 1"), (None, true));
        assert_eq!(parse_fs("1 0 0 1920 1080"), (Some((960, 540)), false));
        assert_eq!(parse_fs("1 -1920 0 0 1080 1"), (Some((-960, 540)), true));
        assert_eq!(parse_fs("junk"), (None, false));
    }
    #[test]
    fn art_must_be_a_picture_and_is_kept_between_updates() {
        let first = media(&json!({ "title": "a", "art": "image/png;base64,AAAA" }), &Value::Null);
        assert_eq!(first["art"], "data:image/png;base64,AAAA");
        assert_eq!(media(&json!({ "title": "a" }), &first)["art"], first["art"]);
        for bad in ["image/svg+xml;base64,AAAA", "text/html;base64,AAAA", "image/png;base64,\"x", "image/png"] {
            assert_eq!(media(&json!({ "art": bad }), &first)["art"], "", "{bad}");
        }
        assert_eq!(media(&Value::Null, &first), Value::Null);
    }
}
