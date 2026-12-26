//! The dock: pinned apps first (open or not), then other open apps. Windows of one program share an icon. Program paths
//! stay here; the page gets opaque keys, names and pictures.
use crate::{gabay, helper, set};
use launcher::apps;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Mutex;
use windows::core::HSTRING;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Win {
    pub id: String,
    pub title: String,
    pub path: Option<String>,
    pub minimized: bool,
    pub active: bool,
    pub attention: bool,
}
#[derive(Clone, Default, Debug)]
pub struct Group {
    pub key: String,
    pub name: String,
    pub path: Option<String>,
    pub launch_id: Option<String>,
    pub wins: Vec<Win>,
}

/// JavaScript's slice(0, max) for text, without cutting a character in half; None when blank.
pub fn text(v: &Value, max: usize) -> Option<String> {
    let t = v.as_str()?.trim();
    (!t.is_empty()).then(|| t.chars().take(max).collect())
}

pub fn take_wins(raw: &Value) -> Vec<Win> {
    let one = |w: &Value| {
        let id = w["h"].as_str().filter(|h| (1..=20).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_digit()))?;
        Some(Win {
            id: id.into(),
            title: text(&w["t"], 200).unwrap_or_default(),
            path: w["p"].as_str().map(Into::into),
            minimized: w["min"] == true,
            active: w["fg"] == true,
            attention: w["flash"] == true,
        })
    };
    raw.as_array().into_iter().flatten().filter_map(one).take(40).collect()
}

/// Tray icons come from any program on the PC: only well-formed ids and small PNG pictures pass.
pub fn take_tray(raw: &Value) -> Vec<Value> {
    let id_ok = |s: &str| {
        let hex = s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let digits = |t: &str, max| (1..=max).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit());
        hex || s.strip_prefix('-').unwrap_or(s).split_once('-').is_some_and(|(a, b)| digits(a, 20) && digits(b, 10))
    };
    let one = |t: &Value| {
        let id = t["id"].as_str().filter(|s| id_ok(s))?;
        let icon = t["icon"].as_str().filter(|s| s.len() < 60_000 && s.strip_prefix("data:image/png;base64,").is_some_and(is_base64))?;
        Some(json!({ "id": id, "tip": text(&t["tip"], 128).unwrap_or_default(), "icon": icon }))
    };
    raw.as_array().into_iter().flatten().take(64).filter_map(one).collect()
}
pub fn is_base64(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

pub fn key_of(path: &str) -> String {
    let hex: String = Sha1::digest(path.to_lowercase().as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("g{}", &hex[..12])
}

pub fn group(pins: Vec<apps::Pin>, wins: Vec<Win>) -> Vec<Group> {
    let mut groups: Vec<Group> = pins
        .into_iter()
        .map(|p| Group { key: format!("p{}", p.id), name: p.name, path: p.exe, launch_id: Some(p.id), wins: vec![] })
        .collect();
    for w in wins {
        let exe = w.path.as_ref().map(|p| p.to_lowercase());
        let at = groups.iter().position(|g| exe.is_some() && g.path.as_ref().map(|p| p.to_lowercase()) == exe);
        let at = at.unwrap_or_else(|| {
            let file = w.path.as_deref().and_then(|p| p.rsplit(['\\', '/']).next()).unwrap_or("");
            let base = if file.to_lowercase().ends_with(".exe") { &file[..file.len() - 4] } else { file };
            groups.push(Group {
                key: w.path.as_deref().map_or_else(|| format!("w{}", w.id), key_of),
                name: if base.is_empty() { w.title.clone() } else { base.into() },
                path: w.path.clone(),
                ..Default::default()
            });
            groups.len() - 1
        });
        groups[at].wins.push(w);
    }
    groups
}

fn icon_for(path: &str) -> Option<String> {
    static ICONS: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);
    if let Some(hit) = set(&ICONS).get_or_insert_default().get(path) {
        return hit.clone();
    }
    let icon = apps::file_icon(path);
    let mut held = set(&ICONS);
    let all = held.get_or_insert_default();
    if all.len() > 200 {
        all.clear();
    }
    all.insert(path.into(), icon.clone());
    icon
}

/// Rebuilds the dock from the windows last reported, as the page wants it (DockApp[]).
pub fn for_ui() -> Value {
    let wins = set(&gabay().wins).clone();
    let groups = group(apps::pinned(), wins);
    *set(&gabay().groups) = groups.clone();
    let one = |g: Group| {
        let icon = g.launch_id.as_deref().and_then(apps::icon).or_else(|| g.path.as_deref().and_then(icon_for));
        let wins: Vec<Value> = g
            .wins
            .iter()
            .map(|w| json!({ "id": w.id, "title": w.title, "minimized": w.minimized, "active": w.active, "attention": w.attention }))
            .collect();
        json!({ "key": g.key, "name": g.name, "pinned": g.launch_id.is_some(), "icon": icon, "wins": wins })
    };
    Value::Array(groups.into_iter().map(one).collect())
}

/// Sends the dock to every page. Several changes in a row: only the newest result is sent.
pub fn push() {
    static NEWEST: AtomicU64 = AtomicU64::new(0);
    let mine = NEWEST.fetch_add(1, SeqCst) + 1;
    std::thread::spawn(move || {
        let ui = for_ui();
        if NEWEST.load(SeqCst) == mine {
            crate::send_all("overlay:windows", ui);
        }
    });
}

pub fn find(key: &Value) -> Option<Group> {
    let key = key.as_str()?;
    set(&gabay().groups).iter().find(|g| g.key == key).cloned()
}
/// Only windows Gabay listed.
pub fn find_win(id: &Value) -> Option<Win> {
    let id = id.as_str()?;
    set(&gabay().wins).iter().find(|w| w.id == id).cloned()
}

pub fn launch(g: &Group) -> bool {
    match (&g.launch_id, &g.path) {
        (Some(id), _) => apps::launch(id),
        (None, Some(p)) => apps::open_path(p),
        _ => false,
    }
}

enum Do {
    Open,
    Pin(String),
    Move(String, i32),
    Focus(String),
    CloseAll,
}

/// Right-click on a dock icon: a native menu, so it can spill outside the notch. Returns once it has closed.
pub fn menu(g: &Group, from: &crate::notch::Notch) -> bool {
    let mut items: Vec<(String, bool, Option<Do>)> = vec![]; // label, ticked, action (None: a line)
    if g.launch_id.is_some() || g.path.is_some() {
        items.push((if g.wins.is_empty() { "Open" } else { "Open new window" }.into(), false, Some(Do::Open)));
    }
    if let Some(id) = g.launch_id.clone().or_else(|| g.path.as_deref().and_then(apps::find_by_exe)) {
        let pinned = apps::is_starred(&id);
        items.push((if pinned { "Unpin from dock" } else { "Pin to dock" }.into(), false, Some(Do::Pin(id.clone()))));
        if pinned {
            let (first, last) = apps::pin_place(&id);
            if !first {
                items.push(("Move left".into(), false, Some(Do::Move(id.clone(), -1))));
            }
            if !last {
                items.push(("Move right".into(), false, Some(Do::Move(id, 1))));
            }
        }
    }
    // The app's windows, to pick one (what the taskbar's thumbnails are for). The one in front is ticked.
    if g.wins.len() > 1 {
        if !items.is_empty() {
            items.push((String::new(), false, None));
        }
        for w in g.wins.iter().take(12) {
            let t = if w.title.is_empty() { &g.name } else { &w.title };
            let short = if t.chars().count() > 60 { t.chars().take(59).chain(['…']).collect() } else { t.clone() };
            items.push((short.replace('&', "&&"), w.active && !w.minimized, Some(Do::Focus(w.id.clone()))));
        }
    }
    if !g.wins.is_empty() {
        items.push((String::new(), false, None));
        let label = if g.wins.len() > 1 { format!("Close all {} windows", g.wins.len()) } else { "Close window".into() };
        items.push((label, false, Some(Do::CloseAll)));
    }
    if items.is_empty() {
        return false;
    }
    let labels: Vec<(String, bool, bool)> = items.iter().map(|(l, t, d)| (l.clone(), *t, d.is_none())).collect();
    let hwnd = from.hwnd().0 as isize;
    let (tx, rx) = std::sync::mpsc::channel();
    // The menu must belong to the thread that owns the window; its own loop keeps that thread's messages moving.
    let shown = crate::app().run_on_main_thread(move || {
        let _ = tx.send(unsafe { popup(windows::Win32::Foundation::HWND(hwnd as *mut _), &labels) });
    });
    let picked = if shown.is_ok() { rx.recv().unwrap_or(0) } else { 0 };
    match picked.checked_sub(1).and_then(|i| items.get(i)).and_then(|i| i.2.as_ref()) {
        Some(Do::Open) => drop(launch(g)),
        Some(Do::Pin(id)) => {
            apps::toggle_star(id);
            push();
        }
        Some(Do::Move(id, by)) => {
            apps::move_pin(id, *by);
            push();
        }
        Some(Do::Focus(id)) => drop(helper::yes("focus", id)),
        Some(Do::CloseAll) => g.wins.iter().for_each(|w| { helper::yes("close", &w.id); }),
        None => {}
    }
    true
}

unsafe fn popup(owner: windows::Win32::Foundation::HWND, items: &[(String, bool, bool)]) -> usize {
    let Ok(m) = CreatePopupMenu() else { return 0 };
    for (i, (label, ticked, line)) in items.iter().enumerate() {
        let flags = if *line { MF_SEPARATOR } else if *ticked { MF_STRING | MF_CHECKED } else { MF_STRING };
        let _ = AppendMenuW(m, flags, i + 1, &HSTRING::from(label.as_str()));
    }
    let p = crate::screens::cursor().unwrap_or_default();
    let _ = SetForegroundWindow(owner); // or a click elsewhere wouldn't close the menu
    let picked = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, p.x, p.y, owner, None);
    let _ = DestroyMenu(m);
    usize::try_from(picked.0).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn win(id: &str, path: Option<&str>) -> Win {
        Win { id: id.into(), title: format!("t{id}"), path: path.map(Into::into), ..Default::default() }
    }
    #[test]
    fn windows_join_their_pin_whatever_the_case() {
        let pin = apps::Pin { id: "a1".into(), name: "Editor".into(), exe: Some("c:\\x\\ed.exe".into()) };
        let g = group(vec![pin], vec![win("1", Some("C:\\X\\Ed.exe")), win("2", Some("C:\\y\\Other.EXE")), win("3", None), win("4", None)]);
        let shape: Vec<_> = g.iter().map(|g| (g.name.as_str(), g.wins.len())).collect();
        assert_eq!(shape, [("Editor", 1), ("Other", 1), ("t3", 1), ("t4", 1)]);
        assert_eq!(g[0].key, "pa1");
    }
    #[test]
    fn only_listed_shapes_pass() {
        let raw = json!([{ "h": "12", "t": " a ", "min": true }, { "h": "x" }, { "h": 5 }, null, { "h": "123456789012345678901" }]);
        assert_eq!(take_wins(&raw), [Win { id: "12".into(), title: "a".into(), minimized: true, ..Default::default() }]);
        assert!(take_wins(&json!("no")).is_empty());
        let png = "data:image/png;base64,AAAA";
        let ok = json!([
            { "id": "0123456789abcdef0123456789abcdef", "icon": png }, { "id": "-12-3", "icon": png, "tip": "x" },
            { "id": "12-3", "icon": "data:image/svg+xml;base64,AAAA" }, { "id": "a-3", "icon": png }, { "id": "12", "icon": png },
            { "id": "12-3", "icon": "data:image/png;base64,\"><" }
        ]);
        assert_eq!(take_tray(&ok).len(), 2);
    }
}
