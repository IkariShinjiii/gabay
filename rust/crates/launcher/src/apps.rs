//! Port of electron/launcher.ts and electron/search.ts. Ids must hash the same way, so saved pins keep working.
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine;
use regex::Regex;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use windows::core::{w, HSTRING, PCWSTR};
use std::os::windows::process::CommandExt;
use windows::Win32::Globalization::{CompareStringEx, COMPARE_STRING_FLAGS, CSTR_LESS_THAN, CSTR_GREATER_THAN, LINGUISTIC_IGNORECASE, LINGUISTIC_IGNOREDIACRITIC, SORT_DIGITSASNUMBERS};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, SHParseDisplayName};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::{expand_env, file, lnk, startapps, system_path, Com};

pub struct Pin {
    pub id: String,
    pub name: String,
    /// Lowercase path of the program, None for Store apps.
    pub exe: Option<String>,
}

const MAX_RESULTS: usize = 8;
const MAX_RECENT: usize = 12;
const MAX_PINS_SHOWN: usize = 12;
const INDEX_TTL: Duration = Duration::from_secs(5 * 60);
const ICON_PX: i32 = 48;
/// Start Menu entries that are noise when searching for apps.
const NOISE_PATTERN: &str = r"(?i)uninstall|readme|release notes|license|documentation|^help(?-u:\b)";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A Start menu shortcut: `target` is its path.
    Lnk,
    /// A shell:AppsFolder item: `target` is its AppUserModelID.
    AppsFolder,
}

#[derive(Clone)]
struct Entry {
    id: String,
    name: String,
    kind: Kind,
    target: String,
}

#[derive(Default)]
struct Store {
    starred: Vec<String>,
    /// Most recent first.
    recent: Vec<String>,
}

struct State {
    entries: Vec<Entry>,
    indexed_at: Option<Instant>,
    store: Option<Store>,
    /// The program a shortcut runs, by entry id (None for Store apps and unreadable shortcuts).
    exe: BTreeMap<String, Option<String>>,
}

static STATE: Mutex<State> = Mutex::new(State { entries: Vec::new(), indexed_at: None, store: None, exe: BTreeMap::new() });
/// One index build at a time; a caller that waits finds the index fresh and returns.
static BUILD: Mutex<()> = Mutex::new(());
static ICONS: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ids are a hash of the shortcut path or AppID: stable across runs, and the renderer never sees (or sends) a path.
fn id_of(s: &str) -> String {
    let digest = Sha1::digest(s.to_lowercase().as_bytes());
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

fn noise() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(NOISE_PATTERN).expect("static regex"))
}

fn walk(dir: &Path, out: &mut Vec<Entry>) {
    let Ok(items) = std::fs::read_dir(dir) else { return }; // folder missing or unreadable
    for it in items.flatten() {
        let p = it.path();
        let Ok(kind) = it.file_type() else { continue };
        if kind.is_dir() {
            walk(&p, out);
            continue;
        }
        let name = it.file_name().to_string_lossy().into_owned();
        if name.to_lowercase().ends_with(".lnk") {
            let stem = &name[..name.len() - 4];
            if !noise().is_match(stem) {
                let target = p.to_string_lossy().into_owned();
                out.push(Entry { id: id_of(&target), name: stem.to_string(), kind: Kind::Lnk, target });
            }
        }
    }
}

fn build_index() -> Vec<Entry> {
    let mut found = Vec::new();
    for var in ["ProgramData", "APPDATA"] {
        if let Ok(root) = std::env::var(var) {
            walk(&PathBuf::from(root).join("Microsoft").join("Windows").join("Start Menu").join("Programs"), &mut found);
        }
    }
    for app in startapps::list() {
        if !noise().is_match(&app.name) {
            found.push(Entry { id: id_of(&app.app_id), name: app.name, kind: Kind::AppsFolder, target: app.app_id });
        }
    }
    // Same app name in both the all-users and per-user menus: keep the first.
    let mut seen = std::collections::HashSet::new();
    found.retain(|e| seen.insert(e.name.to_lowercase()));
    found
}

/// Builds the index unless it is fresh (under 5 minutes).
pub fn ensure_index() {
    let _build = BUILD.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = state().indexed_at.is_some_and(|t| t.elapsed() < INDEX_TTL);
    if fresh {
        return;
    }
    let entries = build_index();
    let mut st = state();
    st.entries = entries;
    st.indexed_at = Some(Instant::now());
}

fn store_of(st: &mut State) -> &mut Store {
    st.store.get_or_insert_with(|| {
        let raw: Value = std::fs::read_to_string(file("launcher.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        let strings = |key: &str| -> Vec<String> {
            raw.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
        };
        Store { starred: strings("starred"), recent: strings("recent") }
    })
}

/// Written via a temp file and a rename, so a crash mid-write never leaves a half-written store.
fn save_store(st: &mut State) {
    let Some(s) = &st.store else { return };
    let body = json!({ "starred": s.starred, "recent": s.recent }).to_string();
    let path = file("launcher.json");
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn item_json(e: &Entry, s: &Store) -> Value {
    json!({ "id": e.id, "name": e.name, "starred": s.starred.contains(&e.id) })
}

/// JS-style score: prefix, then a word start, then a substring, then an in-order subsequence. None = no match.
pub(crate) fn fuzzy_score(query: &str, name: &str) -> Option<i64> {
    let q: Vec<char> = query.trim().to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (ql, nl) = (q.len(), n.len());
    let is_word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if n.starts_with(&q) {
        return Some(1000 - (nl - ql).min(100) as i64);
    }
    // A match after a non-letter-or-digit: the score counts from that separator.
    if nl >= ql {
        if let Some(k) = (1..=nl - ql).find(|&k| n[k..k + ql] == q[..] && !is_word(n[k - 1])) {
            return Some(800 - (k - 1).min(100) as i64);
        }
        if let Some(k) = (1..=nl - ql).find(|&k| n[k..k + ql] == q[..]) {
            return Some(600 - k.min(100) as i64);
        }
    }
    // Subsequence ("vsc" -> "Visual Studio Code"): reward matches at word starts and consecutive runs.
    let mut qi = 0;
    let mut score = 0i64;
    let mut prev: isize = -2;
    for (i, &c) in n.iter().enumerate() {
        if qi >= ql {
            break;
        }
        if c != q[qi] {
            continue;
        }
        let at_word_start = i == 0 || !is_word(n[i - 1]);
        score += if at_word_start { 30 } else { 10 };
        if i as isize == prev + 1 {
            score += 15;
        }
        prev = i as isize;
        qi += 1;
    }
    (qi == ql).then(|| (100 + score).min(400))
}

/// localeCompare: the default locale, or with `flags` (sensitivity "base", numeric) for All.
fn locale_cmp(a: &str, b: &str, flags: COMPARE_STRING_FLAGS) -> std::cmp::Ordering {
    let (wa, wb): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    match unsafe { CompareStringEx(PCWSTR::null(), flags, &wa, &wb, None, None, None) } {
        CSTR_LESS_THAN => std::cmp::Ordering::Less,
        CSTR_GREATER_THAN => std::cmp::Ordering::Greater,
        _ => std::cmp::Ordering::Equal,
    }
}

/// LauncherItem[]
pub fn search(query: &str) -> Value {
    ensure_index();
    let q: String = query.trim().chars().take(100).collect();
    let mut guard = state();
    let st = &mut *guard;
    let entries = st.entries.clone();
    let s = store_of(st);
    if q.is_empty() {
        // The pinned apps fill the tile grid (two rows at most), then the recents, however many are pinned.
        let items = |ids: &[String]| -> Vec<Value> { ids.iter().filter_map(|id| entries.iter().find(|e| &e.id == id)).map(|e| item_json(e, s)).collect() };
        let recent: Vec<String> = s.recent.iter().filter(|id| !s.starred.contains(id)).cloned().collect();
        let mut out: Vec<Value> = items(&s.starred).into_iter().take(MAX_PINS_SHOWN).collect();
        out.extend(items(&recent).into_iter().take(MAX_RESULTS));
        return Value::Array(out);
    }
    let mut scored: Vec<(&Entry, i64)> = Vec::new();
    for e in &entries {
        let Some(base) = fuzzy_score(&q, &e.name) else { continue };
        let ri = s.recent.iter().position(|x| x == &e.id);
        let bonus = (if s.starred.contains(&e.id) { 60 } else { 0 }) + ri.map_or(0, |ri| 40 - ri as i64 * 3);
        scored.push((e, base + bonus));
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| locale_cmp(&a.0.name, &b.0.name, COMPARE_STRING_FLAGS(0))));
    Value::Array(scored.iter().take(MAX_RESULTS).map(|(e, _)| item_json(e, s)).collect())
}

/// LauncherItem[], A to Z (the way the Start menu's All list reads), each with its star.
pub fn all() -> Value {
    ensure_index();
    let mut guard = state();
    let st = &mut *guard;
    let mut entries = st.entries.clone();
    // sensitivity "base" (case and accents ignored), numeric
    let flags = COMPARE_STRING_FLAGS(SORT_DIGITSASNUMBERS.0 | LINGUISTIC_IGNORECASE.0 | LINGUISTIC_IGNOREDIACRITIC.0);
    entries.sort_by(|a, b| locale_cmp(&a.name, &b.name, flags));
    let s = store_of(st);
    Value::Array(entries.iter().map(|e| item_json(e, s)).collect())
}

/// The shell's picture for a path at the icon size.
fn shell_png(path: &str) -> Option<Vec<u8>> {
    files::shell_icon(path, ICON_PX)
}

fn data_url(png: Option<Vec<u8>>) -> Option<String> {
    png.map(|p| format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(p)))
}

/// PNG data URL of an app's icon.
pub fn icon(id: &str) -> Option<String> {
    if let Some(hit) = ICONS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(id) {
        return hit.clone();
    }
    let entry = state().entries.iter().find(|e| e.id == id).cloned()?;
    // The shell's own picture first: it gets right what reading the shortcut here misses (an icon file, a place inside
    // a dll, Steam and other launcher links, Windows tools that only exist in the Apps folder).
    let icon = match entry.kind {
        Kind::Lnk => data_url(shell_png(&entry.target)).or_else(|| lnk_icon(&entry.target)),
        Kind::AppsFolder => data_url(shell_png(&format!("shell:AppsFolder\\{}", entry.target))),
    };
    ICONS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(id.to_string(), icon.clone());
    icon
}

/// For a shortcut the shell can't draw: its icon file if it names one, else its target. The shortcut itself is
/// already tried by the caller.
fn lnk_icon(path: &str) -> Option<String> {
    let (target, icon) = lnk::read(path)?;
    let src = expand_env(if !icon.is_empty() { &icon } else if !target.is_empty() { &target } else { path });
    if src == path {
        return None;
    }
    data_url(shell_png(&src))
}

/// PNG data URL of any file's or program's icon (files::shell_icon).
pub fn file_icon(path: &str) -> Option<String> {
    data_url(shell_png(path))
}

/// Opens a file or program with its default handler (ShellExecute "open").
pub fn open_path(path: &str) -> bool {
    let _com = Com::new();
    let file = HSTRING::from(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // This thread has no message loop and may end right away: without NOASYNC some launches would end with it.
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.is_ok()
}

/// Opens the folder with the file selected.
pub fn reveal(path: &str) -> bool {
    let _com = Com::new();
    unsafe {
        let mut pidl = std::ptr::null_mut();
        if SHParseDisplayName(&HSTRING::from(path), None, &mut pidl, 0, None).is_err() {
            return false;
        }
        let ok = SHOpenFolderAndSelectItems(pidl, None, 0).is_ok();
        CoTaskMemFree(Some(pidl as *const c_void));
        ok
    }
}

/// The entry's id, or None for an unknown one.
fn lookup(id: &str) -> Option<Entry> {
    state().entries.iter().find(|e| e.id == id).cloned()
}

pub fn launch(id: &str) -> bool {
    let Some(e) = lookup(id) else { return false };
    let ok = match e.kind {
        Kind::Lnk => open_path(&e.target),
        // Argument array, no shell: the AppID is data, never parsed as a command line.
        Kind::AppsFolder => Command::new(system_path("explorer.exe"))
            .arg(format!("shell:AppsFolder\\{}", e.target))
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status()
            .is_ok(),
    };
    if !ok {
        return false;
    }
    let mut guard = state();
    let st = &mut *guard;
    let s = store_of(st);
    s.recent = std::iter::once(id.to_string()).chain(s.recent.iter().filter(|x| x.as_str() != id).cloned()).take(MAX_RECENT).collect();
    save_store(st);
    true
}

pub fn toggle_star(id: &str) -> bool {
    if lookup(id).is_none() {
        return false;
    }
    let mut guard = state();
    let st = &mut *guard;
    let s = store_of(st);
    if let Some(at) = s.starred.iter().position(|x| x == id) {
        s.starred.remove(at);
    } else {
        s.starred.push(id.to_string());
    }
    let now = s.starred.iter().any(|x| x == id);
    save_store(st);
    now
}

/// Moves a starred app one place earlier (-1) or later (1) in the dock; false if it isn't starred or is already at that end.
pub fn move_pin(id: &str, delta: i32) -> bool {
    if delta != -1 && delta != 1 {
        return false;
    }
    ensure_index();
    let mut guard = state();
    let st = &mut *guard;
    let entries = st.entries.clone();
    let s = store_of(st);
    // Swap with the next pin the dock shows: a pin whose app is missing right now (uninstalled, or on a drive that isn't
    // connected) is skipped, not taken as the neighbour, and stays in the list.
    let shown: Vec<usize> = s.starred.iter().enumerate().filter(|(_, x)| entries.iter().any(|e| &e.id == *x)).map(|(k, _)| k).collect();
    let Some(at) = s.starred.iter().position(|x| x == id).and_then(|k| shown.iter().position(|&j| j == k)) else { return false };
    let to = at as i64 + delta as i64;
    if to < 0 || to >= shown.len() as i64 {
        return false;
    }
    let (i, j) = (shown[at], shown[to as usize]);
    s.starred.swap(i, j);
    save_store(st);
    true
}

/// Starred apps, in the order they were starred.
pub fn pinned() -> Vec<Pin> {
    ensure_index();
    let mut guard = state();
    let st = &mut *guard;
    let starred = store_of(st).starred.clone();
    starred
        .into_iter()
        .filter_map(|id| {
            let e = st.entries.iter().find(|e| e.id == id).cloned()?;
            let exe = exe_of(st, &e);
            Some(Pin { id, name: e.name, exe })
        })
        .collect()
}

/// A new order for the pins the dock shows (from a drag). Pins it doesn't show keep their place in the list.
pub fn set_pin_order(ids: &[String]) -> bool {
    ensure_index();
    let mut guard = state();
    let st = &mut *guard;
    let entries = st.entries.clone();
    let s = store_of(st);
    let slots: Vec<usize> = s.starred.iter().enumerate().filter(|(_, x)| entries.iter().any(|e| &e.id == *x)).map(|(k, _)| k).collect();
    let shown: Vec<String> = slots.iter().map(|&k| s.starred[k].clone()).collect();
    // must be exactly the shown pins, each once, in some order
    let mut seen = std::collections::HashSet::new();
    if ids.len() != shown.len() || !ids.iter().all(|id| seen.insert(id) && shown.contains(id)) {
        return false;
    }
    for (k, id) in slots.iter().zip(ids) {
        s.starred[*k] = id.clone();
    }
    save_store(st);
    true
}

/// (is first, is last) among the pins the dock shows, to offer only the moves that do something.
pub fn pin_place(id: &str) -> (bool, bool) {
    let shown: Vec<String> = pinned().into_iter().map(|p| p.id).collect();
    let i = shown.iter().position(|x| x == id);
    (i.is_none_or(|i| i == 0), i.is_none_or(|i| i + 1 == shown.len()))
}

/// The Start menu entry that runs this program, if any (so an open app can be pinned).
pub fn find_by_exe(exe: &str) -> Option<String> {
    ensure_index();
    let want = exe.to_lowercase();
    let mut guard = state();
    let st = &mut *guard;
    let entries = st.entries.clone();
    entries.into_iter().find(|e| exe_of(st, e).as_deref() == Some(want.as_str())).map(|e| e.id)
}

pub fn is_starred(id: &str) -> bool {
    store_of(&mut state()).starred.iter().any(|x| x == id)
}

/// The program a Start menu shortcut runs (lowercase), or None for Store apps and unreadable shortcuts.
fn exe_of(st: &mut State, e: &Entry) -> Option<String> {
    if e.kind != Kind::Lnk {
        return None;
    }
    if let Some(hit) = st.exe.get(&e.id) {
        return hit.clone();
    }
    let exe = lnk::read(&e.target).and_then(|(t, _)| {
        (!t.is_empty() && t.to_lowercase().ends_with(".exe")).then(|| expand_env(&t).to_lowercase())
    });
    st.exe.insert(e.id.clone(), exe.clone());
    exe
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_the_lowercase_hash_prefix() {
        // Same value the JS side gives: sha1 of the lowercase path, first 12 hex characters.
        assert_eq!(id_of(r"C:\A\B.lnk"), "759a5c5cb19d");
        assert_eq!(id_of(r"C:\A\B.lnk"), id_of(r"c:\a\b.lnk"));
    }

    #[test]
    fn fuzzy_tiers_match_the_js_scores() {
        assert_eq!(fuzzy_score("vis", "Visual"), Some(997)); // prefix
        assert_eq!(fuzzy_score("code", "Visual Studio Code"), Some(787)); // word start
        assert_eq!(fuzzy_score("ual", "Visual"), Some(597)); // substring
        assert_eq!(fuzzy_score("vsc", "Visual Studio Code"), Some(170)); // subsequence
        assert_eq!(fuzzy_score("xyz", "Visual Studio Code"), None);
        assert_eq!(fuzzy_score("  ", "Visual"), Some(0));
    }

    #[test]
    fn noise_names_are_skipped() {
        assert!(noise().is_match("Uninstall Foo"));
        assert!(noise().is_match("Help"));
        assert!(!noise().is_match("Helpdesk"));
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// Read-only. Prints counts only: how many indexed apps and shortcuts get no shell picture.
    #[test]
    #[ignore]
    fn icon_counts() {
        ensure_index();
        let entries = state().entries.clone();
        let (mut lnk_none, mut store_none) = (0, 0);
        let (mut lnk_total, mut store_total) = (0, 0);
        for e in &entries {
            let none = icon(&e.id).is_none();
            match e.kind {
                Kind::Lnk => { lnk_total += 1; lnk_none += none as usize; }
                Kind::AppsFolder => { store_total += 1; store_none += none as usize; }
            }
        }
        eprintln!("shortcuts: {lnk_total} ({lnk_none} without icon); apps folder: {store_total} ({store_none} without icon)");
    }
}
