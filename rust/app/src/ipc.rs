//! Every request from Gabay's pages, by the same channel names the Electron version used. One gate checks who asks:
//! the main notch may use every channel, the other screens' dock notches only DOCK's. Arguments are untrusted.
use crate::{app, dock, gabay, helper, log, notch, os, screens, set, settings, MAIN};
use launcher::{apps, recent, system};
use serde_json::{json, Value};
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;
use tauri::ipc::{InvokeBody, Request};
use tauri::WebviewWindow;

const DOCK: [&str; 16] = [
    "tray:get", "tray:click", "windows:get", "windows:click", "windows:thumbs", "windows:focus", "windows:close", "windows:pinorder",
    "windows:launch", "windows:menu", "shell:start", "shell:taskview", "desktop:toggle", "theme:accent", "dock:look", "log:error",
];

pub fn allowed(label: &str, channel: &str) -> bool {
    label == MAIN || (label.starts_with("dock-") && DOCK.contains(&channel))
}

#[tauri::command]
pub async fn overlay_call(window: WebviewWindow, channel: String, args: Vec<Value>) -> Result<Value, String> {
    let label = window.label().to_owned();
    if !allowed(&label, &channel) {
        return Err("forbidden".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
        handle(&label, &channel, arg(0), arg(1), arg(2)).ok_or_else(|| "unknown channel".to_owned())
    })
    .await
    .map_err(|_| "failed".to_owned())? // a panic in one request is that request's failure only
}

/// Runs on the main thread, so calls in quick succession are handled in the order the page made them.
#[tauri::command]
pub fn overlay_interactive(window: WebviewWindow, on: bool) {
    let g = gabay();
    if g.mouse_locked.load(SeqCst) {
        return; // a game has the mouse: nothing on the notch may take it
    }
    if let Some(n) = notch::from_label(window.label()) {
        n.interactive(on);
    }
}

/// A piece of a recording, as raw bytes. Main thread too: the pieces must be written in order.
#[tauri::command]
pub fn rec_chunk(window: WebviewWindow, request: Request<'_>) {
    if window.label() != MAIN {
        return;
    }
    match request.body() {
        InvokeBody::Raw(b) => capture::recording::chunk(b),
        // when the page's fast path is unavailable, bytes arrive as a list of numbers
        InvokeBody::Json(Value::Array(a)) => {
            let bytes: Option<Vec<u8>> = a.iter().map(|n| n.as_u64().and_then(|n| u8::try_from(n).ok())).collect();
            if let Some(b) = bytes {
                capture::recording::chunk(&b);
            }
        }
        InvokeBody::Json(_) => {}
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

pub fn recording_stop() -> bool {
    let saved = capture::recording::stop();
    if let Some(n) = &set(&gabay().windows).main {
        n.hide_from_capture(false);
    }
    saved
}

fn note_id(v: &Value) -> Option<String> {
    v.as_u64().filter(|n| u32::try_from(*n).is_ok()).map(|n| n.to_string())
}

fn output_id(v: &Value) -> Option<&str> {
    let id = v.as_str()?;
    let (a, b) = id.strip_prefix('{')?.strip_suffix('}')?.split_once("}.{")?;
    let ok = |t: &str, extra: u8| !t.is_empty() && t.bytes().all(|c| c.is_ascii_hexdigit() || c == extra);
    (ok(a, b'.') && ok(b, b'-')).then_some(id)
}

/// None: no such channel.
fn handle(label: &str, channel: &str, a: &Value, b: &Value, c: &Value) -> Option<Value> {
    let g = gabay();
    let main = || set(&g.windows).main.clone();
    Some(match channel {
        // --- launcher: the page only handles opaque ids; paths stay here ---
        "launcher:search" => apps::search(s(a)),
        "launcher:all" => apps::all(),
        "launcher:files" => find_files(s(a)),
        "launcher:recent" => {
            if crate::preview().is_some() {
                let sample = |id, name, folder| json!({ "id": id, "name": name, "starred": false, "kind": "file", "folder": folder });
                return Some(json!([
                    sample("r:sample1", "Budget 2026.xlsx", "Documents"),
                    sample("r:sample2", "Trip notes.docx", "Desktop"),
                    sample("r:sample3", "Logo draft.png", "Pictures")
                ]));
            }
            if !settings().recent_files {
                return Some(json!([]));
            }
            let list = recent::recent(4);
            let mut hits = set(&g.recent_hits);
            hits.clear();
            let one = |f: recent::RecentFile| {
                let id = format!("r:{}", g.file_seq.fetch_add(1, SeqCst)); // never reused, like search hits
                hits.insert(id.clone(), f.path);
                json!({ "id": id, "name": f.name, "starred": false, "kind": "file", "folder": f.folder })
            };
            Value::Array(list.into_iter().map(one).collect())
        }
        "launcher:reveal" => file_of(a).is_some_and(|p| apps::reveal(&p)).into(),
        "launcher:icon" => match file_of(a) {
            Some(p) => apps::file_icon(&p),
            None => apps::icon(s(a)),
        }
        .into(),
        "launcher:launch" => match file_of(a) {
            Some(p) => apps::open_path(&p),
            None => apps::launch(s(a)),
        }
        .into(),
        "launcher:toggle-star" => {
            let on = apps::toggle_star(s(a));
            if settings().hide_taskbar {
                dock::push(); // starred apps are the dock's pinned apps
            }
            on.into()
        }
        "power:run" => system::power(s(a)).into(),
        "project:get" => system::project_mode().into(),
        "project:set" => system::set_project_mode(s(a)).into(),
        "stats:get" => system::stats(),

        // --- clipboard, to-dos, notes ---
        "clipboard:list" => store::clips::list(s(a)),
        // Says what happened, so the panel can tell when a paste did not. The paste is opt-in and only follows a click.
        "clipboard:copy" => {
            if !store::clips::copy_back(s(a)) {
                "failed"
            } else if !settings().paste_on_click {
                "copied"
            } else if !helper::running() {
                "nohelper"
            } else if helper::yes("paste", "") {
                "pasted"
            } else {
                "nopaste"
            }
            .into()
        }
        "clipboard:toggle-pin" => store::clips::toggle_pin(s(a)).into(),
        "clipboard:clear" => {
            store::clips::clear();
            Value::Null
        }
        "todos:list" => store::todos::list(),
        "todos:add" => store::todos::add(s(a)),
        "todos:toggle" => store::todos::toggle(s(a)),
        "todos:remove" => store::todos::remove(s(a)),
        "notes:get" => store::notes::get().into(),
        "notes:set" => a.as_str().is_some_and(store::notes::set).into(),

        // --- windows and the dock ---
        "presence:wait" => {
            while os::idle_seconds() >= 5 {
                std::thread::sleep(Duration::from_secs(2));
            }
            true.into()
        }
        "tray:get" => Value::Array(set(&g.tray).clone()),
        "tray:click" => {
            let (id, button) = (s(a), s(b));
            // only an icon the helper listed, and only a left or right click
            if !set(&g.tray).iter().any(|t| t["id"] == id) || !matches!(button, "l" | "r") {
                return Some(false.into());
            }
            let ok = helper::yes("trayclick", &format!("{id} {button}"));
            if ok && button == "r" {
                // It opens the app's menu: answer once that has closed, so the panel stays open under it till then. At
                // most 2 minutes: a menu left open longer no longer keeps the panel down over the screen.
                let mut grace = 1500;
                for _ in 0..20 {
                    if !helper::yes("traywait", &format!("{id} {grace}")) {
                        break;
                    }
                    grace = 0;
                }
            }
            ok.into()
        }
        "windows:get" => {
            if !settings().hide_taskbar {
                return Some(json!([]));
            }
            // Asked when the panel opens: catches what no shell message reports (a switch of virtual desktop).
            let raw = helper::call("windows", "");
            if raw.is_array() {
                *set(&g.wins) = dock::take_wins(&raw);
            }
            dock::for_ui()
        }
        "windows:click" => match dock::find_win(a) {
            Some(w) => helper::yes(if w.active && !w.minimized { "minimize" } else { "focus" }, &w.id),
            None => false,
        }
        .into(),
        "windows:focus" => dock::find_win(a).is_some_and(|w| helper::yes("focus", &w.id)).into(),
        "windows:close" => dock::find_win(a).is_some_and(|w| helper::yes("close", &w.id)).into(),
        "windows:thumbs" => {
            let wins = dock::find(a).map(|g| g.wins).unwrap_or_default();
            let one = |w: dock::Win| {
                let thumb = if w.minimized { None } else { w.id.parse().ok().and_then(capture::window_thumb) };
                json!({ "id": w.id, "title": w.title, "thumb": thumb })
            };
            Value::Array(wins.into_iter().take(8).map(one).collect())
        }
        "windows:pinorder" => {
            let keys = a.as_array().filter(|k| k.len() <= 200);
            let ids = keys.and_then(|k| k.iter().map(|k| dock::find(k).and_then(|g| g.launch_id)).collect::<Option<Vec<String>>>());
            let ok = ids.is_some_and(|ids| apps::set_pin_order(&ids));
            dock::push();
            ok.into()
        }
        "windows:launch" => dock::find(a).is_some_and(|g| dock::launch(&g)).into(),
        "windows:menu" => match (dock::find(a), notch::from_label(label)) {
            (Some(g), Some(n)) => dock::menu(&g, &n),
            _ => false,
        }
        .into(),
        // The dock's Start button. A click on Gabay already closes an open Start (it takes the focus) just before the
        // click arrives, so a Start that closed a moment ago stays closed.
        "shell:start" => {
            let just_closed = set(&g.start_closed).is_some_and(|t| t.elapsed() < Duration::from_millis(500));
            (!g.start_open.load(SeqCst) && !just_closed && helper::yes("startmenu", "")).into()
        }
        "shell:taskview" => helper::yes("taskview", "").into(),
        "desktop:toggle" => {
            let ok = helper::yes("desktop", "");
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(400)); // once Windows has finished moving everything
                crate::keep_notches_up();
            });
            ok.into()
        }
        "dock:look" => crate::dock_look(),
        "theme:accent" => accent().into(),

        // --- sound, media, notifications (the helper) ---
        "mic:get" => boolean(helper::call("micget", "")),
        "mic:set" => match a.as_bool() {
            Some(m) => boolean(helper::call("micset", if m { "mute" } else { "unmute" })),
            None => Value::Null,
        },
        "media:get" => set(&g.media).clone(),
        "media:command" => (matches!(s(a), "toggle" | "next" | "prev") && helper::yes("media", s(a))).into(),
        "media:seek" => a.as_f64().is_some_and(|t| t >= 0.0 && helper::yes("seek", &format!("{t:.2}"))).into(),
        "volume:nudge" => {
            let by = a.as_f64().map(|d| d.clamp(-20.0, 20.0));
            let now = by.and_then(|_| helper::call("volget", "")["volume"].as_f64());
            by.zip(now).map_or(Value::Null, |(by, v)| helper::call("vol", &format!("{}", (v + by).clamp(0.0, 100.0).round())))
        }
        "output:list" => {
            let raw = helper::call("outlist", "");
            let one = |d: &Value| {
                let kind = d["kind"].as_str().filter(|k| matches!(*k, "headphones" | "display")).unwrap_or("speakers");
                let name = dock::text(&d["name"], 120).unwrap_or_else(|| "Speakers".into());
                output_id(&d["id"]).map(|id| json!({ "id": id, "name": name, "kind": kind, "current": d["current"] == true }))
            };
            Value::Array(raw.as_array().into_iter().flatten().filter_map(one).collect())
        }
        "output:set" => output_id(a).is_some_and(|id| helper::yes("outset", id)).into(),
        "mixer:list" => {
            let raw = helper::call("mixer", "");
            let mut paths = set(&g.mixer_paths);
            paths.clear();
            let one = |m: &Value| {
                let pid = m["pid"].as_u64().and_then(|p| u32::try_from(p).ok())?;
                if let Some(p) = m["path"].as_str() {
                    paths.insert(pid, p.to_owned());
                }
                let name = dock::text(&m["name"], 80).unwrap_or_else(|| "App".into());
                Some(json!({ "pid": pid, "name": name, "volume": m["volume"].as_f64().unwrap_or(100.0) }))
            };
            Value::Array(raw.as_array().into_iter().flatten().filter_map(one).collect())
        }
        "mixer:icon" => {
            let path = a.as_u64().and_then(|p| u32::try_from(p).ok()).and_then(|p| set(&g.mixer_paths).get(&p).cloned());
            path.and_then(|p| apps::file_icon(&p)).into()
        }
        "mixer:set" => match (a.as_u64().and_then(|p| u32::try_from(p).ok()), b.as_f64()) {
            (Some(pid), Some(v)) => helper::yes("appvol", &format!("{pid} {}", v.clamp(0.0, 100.0).round())),
            _ => false,
        }
        .into(),
        "bt:list" => {
            let raw = helper::call("bt", "");
            let one = |d: &Value| dock::text(&d["name"], 120).map(|n| json!({ "name": n, "connected": d["connected"] == true }));
            Value::Array(raw.as_array().into_iter().flatten().filter_map(one).collect())
        }
        "note:dismiss" => note_id(a).is_some_and(|id| helper::yes("notedismiss", &id)).into(),
        "note:open" => note_id(a).is_some_and(|id| helper::yes("noteopen", &id)).into(),
        "windows:dnd" => helper::yes("dnd", "").into(),
        "network:kind" => match helper::call("net", "") {
            Value::String(k) if matches!(k.as_str(), "wifi" | "ethernet" | "offline") => k.into(),
            _ => "offline".into(),
        },
        // Desktops often have no battery or Wi-Fi; the page leaves those out. null while the helper starts.
        "hardware:get" => match helper::call("hw", "") {
            Value::Object(h) => json!({ "battery": h.get("battery") != Some(&false.into()), "wifi": h.get("wifi") != Some(&false.into()) }),
            _ => Value::Null,
        },

        // --- Controls ---
        "quick:get" => with_wifi(quick::get()),
        "quick:peek" => match quick::peek() {
            Value::Null => Value::Null,
            q => with_known_wifi(q),
        },
        "quick:slide" => {
            if let Some(v) = b.as_f64() {
                quick::slide(s(a), v);
            }
            Value::Null
        }
        "quick:set" => with_wifi(quick::set(a)),
        "quick:open" => quick::settings_page(s(a)).is_some_and(open_uri).into(),
        "quick:tool" => quick::tool_path(s(a)).is_some_and(|p| apps::open_path(&p)).into(),
        "wifi:list" => online::wifi::list(),
        "wifi:connect" => a.as_str().is_some_and(online::wifi::connect).into(),
        "wifi:disconnect" => online::wifi::disconnect().into(),

        // --- screenshots and recording: Gabay hides itself, so the notch isn't in them ---
        "capture:shot" => {
            let (Some(n), Some(at)) = (main(), crate::target_screen()) else { return Some(Value::Null) };
            n.hide_from_capture(true);
            std::thread::sleep(Duration::from_millis(60)); // a frame or two, for the screen to be redrawn without it
            let shot = capture::screenshot(at.rect);
            if !capture::recording::is_on() {
                n.hide_from_capture(false);
            }
            match shot {
                Some(shot) => {
                    store::clips::write_image(&shot.png);
                    json!({ "thumb": shot.thumb })
                }
                None => Value::Null,
            }
        }
        "capture:snip" => open_uri("ms-screenclip:").into(),
        "rec:start" => {
            let ok = capture::recording::start();
            if let (true, Some(n)) = (ok, main()) {
                n.hide_from_capture(true);
            }
            ok.into()
        }
        "rec:stop" => recording_stop().into(),

        // --- online ---
        "weather:get" => settings().place.map_or(Value::Null, |p| online::weather::get(&p.name, p.lat, p.lon)),
        "weather:find" => {
            let place = online::weather::find_place(s(a));
            if place.is_object() {
                crate::change_settings(|now| store::settings::sanitize(&json!({ "place": place }), now));
            }
            place
        }
        "lyrics:get" if !settings().lyrics => Value::Null,
        "lyrics:get" => match (a.as_str(), b.as_str()) {
            (Some(title), Some(artist)) => online::lyrics::get(title, artist, c.as_f64().unwrap_or(0.0)),
            _ => Value::Null,
        },
        "calendar:get" => online::calendar::agenda(*a == true),
        "calendar:set" => a.as_str().is_some_and(online::calendar::set_url).into(),
        "update:get" => {
            if *a == true {
                crate::look_for_update();
            }
            json!({ "current": crate::VERSION, "available": *set(&g.update), "packaged": crate::PACKAGED, "progress": online::updater::progress() })
        }
        "update:install" => crate::install_update().into(),
        "shinji:status" if shinji_on() => online::shinji::status(&settings().shinji_url),
        "shinji:usage" if shinji_on() => online::shinji::usage(&settings().shinji_url),
        "shinji:ask" if shinji_on() => {
            let q = s(a).trim();
            let ok = !q.is_empty() && q.encode_utf16().count() <= 500;
            if ok { online::shinji::ask(&settings().shinji_url, q) } else { Value::Null }
        }
        "shinji:open" if shinji_on() => open_uri(&settings().shinji_url).into(),
        "shinji:open" => false.into(),
        "shinji:status" | "shinji:usage" | "shinji:ask" => Value::Null,

        // --- settings and the app itself ---
        "settings:get" => crate::snapshot(),
        "settings:set" => crate::apply_patch(a),
        "settings:reset" => {
            let now = settings();
            let mut v = serde_json::to_value(store::settings::Settings::default()).unwrap_or(Value::Null);
            v["welcomed"] = true.into();
            v["reviewAt"] = now.review_at.into();
            v["seenVersion"] = now.seen_version.into();
            crate::apply_patch(&v)
        }
        "hotkey:pause" => crate::pause_hotkey(*a == true).into(),
        // With the taskbar hidden, Gabay's tray icon has nowhere to show, so this is the way out.
        "app:quit" => {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(50)); // let the reply reach the page first
                app().exit(0);
            });
            true.into()
        }
        "review:open" => open_uri("https://github.com/IkariShinjiii/gabay/issues/new?template=review.yml").into(),
        "bug:report" => {
            let st = settings();
            let shown = |d: &screens::Screen| {
                let (w, h) = (f64::from(d.width()) / d.scale, f64::from(d.height()) / d.scale);
                format!("{w:.0}x{h:.0}@{}x{}", d.scale, if d.internal { " (built-in)" } else { "" })
            };
            let info = store::diag::ReportInfo {
                version: crate::VERSION,
                webview: &tauri::webview_version().unwrap_or_default(),
                displays: screens::all().iter().map(shown).collect(),
                helper_running: helper::running(),
                settings: &st,
            };
            match (a.as_str(), b.as_str()) {
                (Some(text), Some(how)) => match store::diag::report(text, how, &info) {
                    Some(Some(url)) => open_uri(&url),
                    sent => sent.is_some(),
                },
                _ => false,
            }
            .into()
        }
        "log:error" => {
            let short: String = s(a).chars().take(300).collect();
            log(if label == MAIN { "notch page" } else { "dock page" }, &short);
            Value::Null
        }
        _ => return None,
    })
}

fn boolean(v: Value) -> Value {
    if v.is_boolean() { v } else { Value::Null }
}
fn shinji_on() -> bool {
    settings().shinji || matches!(crate::preview(), Some("Shinji" | "ShinjiPill")) // the preview has no saved setting
}
/// Fixed addresses and Gabay's own only: nothing here comes from the page.
fn open_uri(uri: &str) -> bool {
    apps::open_path(uri)
}

fn with_wifi(mut q: Value) -> Value {
    q["wifi"] = online::wifi::connected();
    *set(&gabay().wifi) = q["wifi"].clone();
    q
}
fn with_known_wifi(mut q: Value) -> Value {
    let known = set(&gabay().wifi).clone();
    q["wifi"] = if known.is_object() { known } else { json!({ "ssid": null, "signal": null }) };
    q
}

fn file_of(id: &Value) -> Option<String> {
    let id = id.as_str()?;
    let g = gabay();
    let hit = set(&g.file_hits).get(id).cloned();
    hit.or_else(|| set(&g.recent_hits).get(id).cloned())
}

/// Files, from Windows' own search index. Only the last search's results can be opened.
fn find_files(q: &str) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let q = q.trim();
    if q.chars().count() < 2 || q.encode_utf16().count() > 100 {
        return json!([]);
    }
    let g = gabay();
    let mine = g.file_ask.fetch_add(1, SeqCst) + 1;
    let raw = helper::call("files", &STANDARD.encode(q));
    let mut hits = set(&g.file_hits);
    if g.file_ask.load(SeqCst) != mine {
        return json!([]); // the page has already moved on to a newer search
    }
    hits.clear();
    let one = |f: &Value| {
        let (path, name) = (f["p"].as_str()?, f["n"].as_str()?);
        let b = path.as_bytes();
        let local = b.len() > 3 && b[0].is_ascii_alphabetic() && &b[1..3] == b":\\";
        let low = path.to_lowercase();
        if !local || low.ends_with(".lnk") || low.ends_with(".url") {
            return None; // shortcuts: the apps above already cover them
        }
        let id = format!("f:{}", g.file_seq.fetch_add(1, SeqCst)); // never reused, so a cached icon belongs to its file
        hits.insert(id.clone(), path.to_owned());
        let folder: String = path.rsplit('\\').nth(1).unwrap_or("").chars().take(80).collect();
        let name: String = name.chars().take(200).collect();
        Some(json!({ "id": id, "name": name, "starred": false, "kind": "file", "folder": folder }))
    };
    Value::Array(raw.as_array().into_iter().flatten().take(8).filter_map(one).collect())
}

/// The Windows accent colour as #rrggbb.
fn accent() -> Option<String> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let (mut abgr, mut size) = (0u32, 4u32);
    let got = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\DWM"),
            w!("AccentColor"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut abgr as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    let [r, g, b, _] = abgr.to_le_bytes();
    got.is_ok().then(|| format!("#{r:02x}{g:02x}{b:02x}"))
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn docks_get_only_their_channels() {
        assert!(allowed(MAIN, "settings:set") && allowed("dock-7", "windows:get"));
        for c in ["settings:set", "clipboard:list", "notes:get", "power:run", "shinji:ask", "app:quit", "capture:shot"] {
            assert!(!allowed("dock-7", c), "{c}");
        }
        assert!(!allowed("other", "windows:get") && !allowed("", "windows:get"));
    }
    #[test]
    fn output_ids_are_checked() {
        assert!(output_id(&json!("{0.0.0.00000000}.{a1b2c3d4-0000-1111-2222-333344445555}")).is_some());
        for bad in [json!("{0.0}.{x}"), json!("{0.0}.{a} b"), json!(""), json!(5), json!("{}.{}")] {
            assert!(output_id(&bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn note_ids_are_32_bit() {
        assert_eq!(note_id(&json!(4294967295u64)).as_deref(), Some("4294967295"));
        for bad in [json!(4294967296u64), json!(-1), json!(1.5), json!("1")] {
            assert!(note_id(&bad).is_none(), "{bad}");
        }
    }
}
