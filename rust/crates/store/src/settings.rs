//! Port of electron/settings.ts (and loopbackUrl from electron/shinji.ts).
use crate::{file, read_json, utf16_cut, utf16_len, write_json_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

pub const HOTKEYS: [&str; 4] = ["Control+Alt+G", "Control+Shift+G", "Control+Alt+Space", "Control+Alt+J"];
pub const COLLAPSE_MIN: i64 = 200;
pub const COLLAPSE_MAX: i64 = 1500;
pub(crate) const ACCENTS: [&str; 8] = ["mint", "windows", "blue", "purple", "pink", "orange", "red", "green"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

/// Field meanings are documented in electron/settings.ts. JSON names are camelCase, as the page and settings.json use.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub hotkey: String,
    pub collapse_ms: i64,
    pub display_id: Option<i64>,
    pub follow_mouse: bool,
    pub notifications: bool,
    pub note_preview: bool,
    pub note_sound: bool,
    pub reserve_top: bool,
    pub accent: String,
    pub place: Option<Place>,
    pub lyrics: bool,
    pub recent_files: bool,
    pub paste_on_click: bool,
    pub dnd_until: i64,
    pub welcomed: bool,
    pub review_at: i64,
    pub seen_version: String,
    pub visibility: String,
    pub hide_taskbar: bool,
    pub taskbar_full: bool,
    pub tray_icons: bool,
    pub win_key: bool,
    pub open_on_click: bool,
    pub taskbar_was_auto_hide: Option<bool>,
    pub auto_update: bool,
    pub update_channel: String,
    pub language: String,
    pub shinji: bool,
    pub shinji_pill: bool,
    pub shinji_url: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkey: HOTKEYS[0].into(),
            collapse_ms: 400,
            display_id: None,
            follow_mouse: false,
            notifications: true,
            note_preview: true,
            note_sound: true,
            reserve_top: false,
            accent: "mint".into(),
            place: None,
            lyrics: false,
            recent_files: true,
            paste_on_click: false,
            dnd_until: 0,
            welcomed: false,
            review_at: 0,
            seen_version: String::new(),
            visibility: "always".into(),
            hide_taskbar: false,
            taskbar_full: false,
            tray_icons: false,
            win_key: true,
            open_on_click: false,
            taskbar_was_auto_hide: None,
            auto_update: true,
            update_channel: "stable".into(),
            language: "en".into(),
            shinji: false,
            shinji_pill: false,
            shinji_url: "http://127.0.0.1:3000".into(),
        }
    }
}

/// A custom hotkey in canonical form ("Control+Alt+Shift+Key"), or None when it is not allowed.
/// It needs two of Ctrl, Alt and Shift, one of them Ctrl or Alt, so it can never take over typing or
/// everyday shortcuts like Ctrl+C. Never the Win key (Windows reserves those).
pub(crate) fn valid_hotkey(raw: &Value) -> Option<String> {
    let s = raw.as_str()?;
    if utf16_len(s) > 40 {
        return None;
    }
    let mut parts: Vec<&str> = s.split('+').collect();
    let key = parts.pop()?;
    for (i, m) in parts.iter().enumerate() {
        if parts[..i].contains(m) || !matches!(*m, "Control" | "Alt" | "Shift") {
            return None;
        }
    }
    if parts.len() < 2 || !(parts.contains(&"Control") || parts.contains(&"Alt")) || !hotkey_key(key) {
        return None;
    }
    let mut out: Vec<&str> = ["Control", "Alt", "Shift"].into_iter().filter(|m| parts.contains(m)).collect();
    out.push(key);
    Some(out.join("+"))
}

/// Letters A-Z, digits, F1-F24 and Space.
fn hotkey_key(k: &str) -> bool {
    if k == "Space" {
        return true;
    }
    if let [c] = k.as_bytes() {
        return c.is_ascii_uppercase() || c.is_ascii_digit();
    }
    match k.strip_prefix('F') {
        Some(d) => !d.starts_with('0') && d.bytes().all(|c| c.is_ascii_digit()) && d.parse::<u32>().is_ok_and(|n| n <= 24),
        None => false,
    }
}

/// The Shinji OS address, only when it is plain http on this PC with no credentials, path or query. Otherwise None.
pub(crate) fn loopback_url(raw: &Value) -> Option<String> {
    let s = raw.as_str()?;
    if utf16_len(s) > 60 {
        return None;
    }
    let u = url::Url::parse(s).ok()?;
    let host = u.host_str()?;
    if u.scheme() != "http" || (host != "127.0.0.1" && host != "localhost") {
        return None;
    }
    // WHATWG: an empty query, fragment or password is the same as none
    if !u.username().is_empty() || u.password().is_some_and(|p| !p.is_empty()) {
        return None;
    }
    if u.query().is_some_and(|q| !q.is_empty()) || u.fragment().is_some_and(|f| !f.is_empty()) || u.path() != "/" {
        return None;
    }
    Some(match u.port() {
        Some(port) => format!("http://{host}:{port}"),
        None => format!("http://{host}"),
    })
}

/// Any JSON into valid settings: a missing, unknown or out-of-range value keeps `base`'s.
pub fn sanitize(raw: &Value, base: &Settings) -> Settings {
    let r = raw.as_object();
    let get = |k: &str| r.and_then(|m| m.get(k));
    let flag = |k: &str, b: bool| get(k).and_then(Value::as_bool).unwrap_or(b);
    let num = |k: &str| get(k).and_then(Value::as_f64).filter(|n| n.is_finite());
    let one_of = |k: &str, options: &[&str], b: &str| {
        get(k).and_then(Value::as_str).filter(|s| options.contains(s)).map(String::from).unwrap_or_else(|| b.to_string())
    };

    let hotkey = get("hotkey").and_then(valid_hotkey).unwrap_or_else(|| base.hotkey.clone());
    let collapse_ms = match num("collapseMs") {
        Some(n) => n.round().clamp(COLLAPSE_MIN as f64, COLLAPSE_MAX as f64) as i64,
        None => base.collapse_ms,
    };
    let display_id = match get("displayId") {
        None => base.display_id,
        Some(Value::Null) => None,
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && n.fract() == 0.0 => Some(n as i64),
            _ => base.display_id,
        },
    };
    let place = match get("place") {
        None => base.place.clone(),
        Some(Value::Null) => None,
        Some(p) => valid_place(p).or_else(|| base.place.clone()),
    };
    let dnd_until = match num("dndUntil") {
        Some(n) if n == -1.0 || n >= 0.0 => n as i64,
        _ => base.dnd_until,
    };
    let review_at = match num("reviewAt") {
        Some(n) if n == -1.0 || n >= 0.0 => n as i64,
        _ => base.review_at,
    };
    let seen_version = match get("seenVersion").and_then(Value::as_str) {
        Some(s) if is_version(s) => s.to_string(),
        _ => base.seen_version.clone(),
    };
    let taskbar_was_auto_hide = match get("taskbarWasAutoHide") {
        None => base.taskbar_was_auto_hide,
        Some(Value::Null) => None,
        Some(v) => v.as_bool().or(base.taskbar_was_auto_hide),
    };
    let shinji_url = get("shinjiUrl").and_then(loopback_url).unwrap_or_else(|| base.shinji_url.clone());

    Settings {
        hotkey,
        collapse_ms,
        display_id,
        follow_mouse: flag("followMouse", base.follow_mouse),
        notifications: flag("notifications", base.notifications),
        note_preview: flag("notePreview", base.note_preview),
        note_sound: flag("noteSound", base.note_sound),
        reserve_top: flag("reserveTop", base.reserve_top),
        accent: one_of("accent", &ACCENTS, &base.accent),
        place,
        lyrics: flag("lyrics", base.lyrics),
        recent_files: flag("recentFiles", base.recent_files),
        paste_on_click: flag("pasteOnClick", base.paste_on_click),
        dnd_until,
        welcomed: flag("welcomed", base.welcomed),
        review_at,
        seen_version,
        visibility: one_of("visibility", &["always", "auto", "smart"], &base.visibility),
        hide_taskbar: flag("hideTaskbar", base.hide_taskbar),
        taskbar_full: flag("taskbarFull", base.taskbar_full),
        tray_icons: flag("trayIcons", base.tray_icons),
        win_key: flag("winKey", base.win_key),
        open_on_click: flag("openOnClick", base.open_on_click),
        taskbar_was_auto_hide,
        auto_update: flag("autoUpdate", base.auto_update),
        update_channel: one_of("updateChannel", &["stable", "preview"], &base.update_channel),
        language: one_of("language", &["en", "fil"], &base.language),
        shinji: flag("shinji", base.shinji),
        shinji_pill: flag("shinjiPill", base.shinji_pill),
        shinji_url,
    }
}

/// { name, lat, lon } within range, with the name cut to 80 units. None when it is not one.
fn valid_place(p: &Value) -> Option<Place> {
    let o = p.as_object()?;
    let name = o.get("name")?.as_str()?;
    let lat = o.get("lat")?.as_f64()?;
    let lon = o.get("lon")?.as_f64()?;
    if lat.abs() > 90.0 || lon.abs() > 180.0 {
        return None;
    }
    Some(Place { name: utf16_cut(name, 80).to_string(), lat, lon })
}

/// ^\d+\.\d+\.\d+$ with ASCII digits only.
fn is_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
}

pub fn load() -> Settings {
    load_from(&file("settings.json"))
}

pub(crate) fn load_from(path: &Path) -> Settings {
    match read_json(path) {
        Some(v) => sanitize(&v, &Settings::default()),
        None => Settings::default(),
    }
}

pub fn save(s: &Settings) -> std::io::Result<()> {
    save_to(&file("settings.json"), s)
}

pub(crate) fn save_to(path: &Path, s: &Settings) -> std::io::Result<()> {
    let mut v = serde_json::to_value(s)?;
    // the JS app writes whole-number coordinates without ".0"
    if let Some(place) = v.get_mut("place").and_then(Value::as_object_mut) {
        for k in ["lat", "lon"] {
            let whole = place.get(k).and_then(Value::as_f64).filter(|f| f.fract() == 0.0 && f.abs() < 9e15);
            if let Some(f) = whole {
                place.insert(k.into(), json!(f as i64));
            }
        }
    }
    write_json_atomic(path, &v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Settings {
        Settings::default()
    }

    #[test]
    fn hotkeys_accept_only_safe_combos() {
        assert_eq!(valid_hotkey(&json!("Control+Alt+G")).as_deref(), Some("Control+Alt+G"));
        assert_eq!(valid_hotkey(&json!("Shift+Alt+Control+F12")).as_deref(), Some("Control+Alt+Shift+F12"));
        assert_eq!(valid_hotkey(&json!("Alt+Shift+Space")).as_deref(), Some("Alt+Shift+Space"));
        assert_eq!(valid_hotkey(&json!("Control+Alt+F24")).as_deref(), Some("Control+Alt+F24"));
        for bad in [
            "Control+G",         // one modifier
            "Shift+Shift+G",     // duplicate
            "Control+Control+G", // duplicate
            "Control+Shift+Alt", // no key (Alt is a modifier)
            "Control+Alt+g",     // lowercase letter
            "Control+Alt+F0",    // no F0
            "Control+Alt+F01",   // leading zero
            "Control+Alt+F25",   // above F24
            "Control+Alt+Enter", // not in the list
            "Win+Control+G",     // unknown modifier
            "Control+Alt+",      // empty key
            "Control+Alt+G+H",   // extra part
            "Control+Alt",       // no key
            "",
        ] {
            assert_eq!(valid_hotkey(&json!(bad)), None, "{bad}");
        }
        assert_eq!(valid_hotkey(&json!(5)), None);
        assert_eq!(valid_hotkey(&json!(format!("Control+Alt+{}", "G".repeat(40)))), None);
    }

    #[test]
    fn loopback_accepts_plain_local_http_only() {
        assert_eq!(loopback_url(&json!("http://127.0.0.1:3000")).as_deref(), Some("http://127.0.0.1:3000"));
        assert_eq!(loopback_url(&json!("http://localhost:3000/")).as_deref(), Some("http://localhost:3000"));
        assert_eq!(loopback_url(&json!("http://127.0.0.1:80")).as_deref(), Some("http://127.0.0.1"));
        assert_eq!(loopback_url(&json!("http://127.0.0.1?")).as_deref(), Some("http://127.0.0.1"));
        assert_eq!(loopback_url(&json!("http://127.0.0.1#")).as_deref(), Some("http://127.0.0.1"));
        for bad in [
            "https://127.0.0.1",
            "http://example.com",
            "http://user:pw@127.0.0.1",
            "http://127.0.0.1/path",
            "http://127.0.0.1?x=1",
            "http://127.0.0.1#x",
            "ftp://127.0.0.1",
            "not a url",
            "",
        ] {
            assert_eq!(loopback_url(&json!(bad)), None, "{bad}");
        }
        assert_eq!(loopback_url(&json!(7)), None);
        assert_eq!(loopback_url(&json!(format!("http://127.0.0.1/{}", "a".repeat(60)))), None);
    }

    #[test]
    fn missing_and_wrong_types_keep_base() {
        assert_eq!(sanitize(&json!({}), &base()), base());
        assert_eq!(sanitize(&json!([1, 2]), &base()), base());
        assert_eq!(sanitize(&json!(null), &base()), base());
        let s = sanitize(
            &json!({"followMouse": "yes", "notifications": 1, "accent": "neon", "visibility": "sometimes",
                    "language": "de", "updateChannel": "beta", "hotkey": "Control+G", "collapseMs": "400",
                    "seenVersion": "1.6", "shinjiUrl": "https://x", "dndUntil": "5", "reviewAt": true}),
            &base(),
        );
        assert_eq!(s, base());
    }

    #[test]
    fn numbers_are_read_like_js() {
        let s = sanitize(&json!({"collapseMs": 4e2, "dndUntil": 400.0, "reviewAt": -1, "displayId": 2.0}), &base());
        assert_eq!(s.collapse_ms, 400);
        assert_eq!(s.dnd_until, 400);
        assert_eq!(s.review_at, -1);
        assert_eq!(s.display_id, Some(2));
        assert_eq!(sanitize(&json!({"collapseMs": 10}), &base()).collapse_ms, COLLAPSE_MIN);
        assert_eq!(sanitize(&json!({"collapseMs": 99999}), &base()).collapse_ms, COLLAPSE_MAX);
        assert_eq!(sanitize(&json!({"collapseMs": 333.5}), &base()).collapse_ms, 334);
        assert_eq!(sanitize(&json!({"displayId": 1.5}), &base()).display_id, None);
        assert_eq!(sanitize(&json!({"dndUntil": -5}), &base()).dnd_until, 0);
    }

    #[test]
    fn null_and_missing_differ_for_nullable_fields() {
        let mut b = base();
        b.display_id = Some(3);
        b.place = Some(Place { name: "x".into(), lat: 1.0, lon: 2.0 });
        b.taskbar_was_auto_hide = Some(true);
        assert_eq!(sanitize(&json!({}), &b).display_id, Some(3));
        assert_eq!(sanitize(&json!({"displayId": null}), &b).display_id, None);
        assert_eq!(sanitize(&json!({}), &b).place, b.place);
        assert_eq!(sanitize(&json!({"place": null}), &b).place, None);
        assert_eq!(sanitize(&json!({"taskbarWasAutoHide": null}), &b).taskbar_was_auto_hide, None);
        assert_eq!(sanitize(&json!({"taskbarWasAutoHide": false}), &b).taskbar_was_auto_hide, Some(false));
        assert_eq!(sanitize(&json!({"taskbarWasAutoHide": "no"}), &b).taskbar_was_auto_hide, Some(true));
    }

    #[test]
    fn place_is_checked_field_by_field() {
        let ok = sanitize(&json!({"place": {"name": "Manila", "lat": 14.6, "lon": 121.0}}), &base());
        assert_eq!(ok.place, Some(Place { name: "Manila".into(), lat: 14.6, lon: 121.0 }));
        let long = "a".repeat(100);
        let cut = sanitize(&json!({"place": {"name": long, "lat": 0, "lon": 0}}), &base());
        assert_eq!(cut.place.map(|p| utf16_len(&p.name)), Some(80));
        for bad in [
            json!({"name": "x", "lat": 91, "lon": 0}),
            json!({"name": "x", "lat": 0, "lon": -181}),
            json!({"name": 5, "lat": 0, "lon": 0}),
            json!({"name": "x", "lat": "0", "lon": 0}),
            json!({"name": "x", "lat": 0}),
            json!("Manila"),
            json!(5),
            json!([1]),
        ] {
            assert_eq!(sanitize(&json!({"place": bad}), &base()).place, None);
        }
    }

    #[test]
    fn valid_values_are_taken() {
        let s = sanitize(
            &json!({"hotkey": "Shift+Control+Space", "accent": "pink", "visibility": "smart", "language": "fil",
                    "updateChannel": "preview", "seenVersion": "1.6.9", "shinjiUrl": "http://localhost:4000",
                    "shinji": true, "shinjiPill": true, "winKey": false, "dndUntil": -1, "reviewAt": 12,
                    "welcomed": true, "taskbarFull": true, "trayIcons": true, "openOnClick": true,
                    "autoUpdate": false, "pasteOnClick": true, "recentFiles": false, "lyrics": true}),
            &base(),
        );
        assert_eq!(s.hotkey, "Control+Shift+Space");
        assert_eq!(s.accent, "pink");
        assert_eq!(s.visibility, "smart");
        assert_eq!(s.language, "fil");
        assert_eq!(s.update_channel, "preview");
        assert_eq!(s.seen_version, "1.6.9");
        assert_eq!(s.shinji_url, "http://localhost:4000");
        assert!(s.shinji && s.shinji_pill && s.welcomed && s.taskbar_full && s.tray_icons && s.open_on_click);
        assert!(!s.win_key && !s.auto_update && s.paste_on_click && !s.recent_files && s.lyrics);
        assert_eq!((s.dnd_until, s.review_at), (-1, 12));
    }

    #[test]
    fn version_must_be_three_numbers() {
        assert!(is_version("1.6.9"));
        assert!(is_version("10.0.26200"));
        for bad in ["1.6", "1.6.9.1", "1.6.x", "1.6.9\n", "", "1..9", "\u{0661}.6.9"] {
            assert!(!is_version(bad), "{bad:?}");
        }
    }

    #[test]
    fn save_then_load_round_trips_with_js_number_format() {
        let dir = std::env::temp_dir().join(format!("gabay-store-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("settings.json");
        let mut s = base();
        s.place = Some(Place { name: "Manila".into(), lat: 14.0, lon: 121.5 });
        save_to(&path, &s).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("\"lat\":14,"), "{text}");
        assert!(text.contains("\"collapseMs\":400"));
        assert!(text.contains("\"taskbarWasAutoHide\":null"));
        assert_eq!(load_from(&path), s);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn broken_file_loads_defaults_and_is_kept_before_save() {
        let dir = std::env::temp_dir().join(format!("gabay-store-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("settings.json");
        std::fs::write(&path, b"{not json").expect("write");
        assert_eq!(load_from(&path), base());
        save_to(&path, &base()).expect("save");
        assert_eq!(std::fs::read(dir.join("settings.json.broken")).expect("kept"), b"{not json");
        std::fs::remove_dir_all(&dir).ok();
    }
}
