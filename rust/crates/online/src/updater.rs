//! Port of electron/updater.ts and electron/download.ts. Updates come only from this repository's GitHub releases.
//! Nothing downloads or runs until install() is called. The installer must match the SHA-512 in the release's latest.yml.
use crate::download::{self, Opts};
use crate::{http, lock};
use base64::Engine;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha512};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const DOWNLOADS: &str = "https://github.com/IkariShinjiii/gabay/releases/download/";
const MAX_INSTALLER: u64 = 400_000_000;
const STALL: Duration = Duration::from_secs(60);
const INSTALL_TOTAL: Duration = Duration::from_secs(60 * 60);
const WINDOWS_NO_WINDOW: u32 = 0x0800_0000; // CREATE_NO_WINDOW
const WINDOWS_DETACHED: u32 = 0x0000_0008; // DETACHED_PROCESS

/// What check() found, for install().
#[derive(Clone)]
struct Found {
    version: String,
    yml: String,
    exe: String,
}

/// The offer check() made, kept for install().
static FOUND: Mutex<Option<Found>> = Mutex::new(None);
/// The last progress step of an install.
static PROGRESS: Mutex<Option<Value>> = Mutex::new(None);
/// The install running now, if any. A second caller waits on it.
static FLIGHT: Mutex<Option<Arc<Flight>>> = Mutex::new(None);

/// Tag or version: v1.2.3 or 1.2.3 (digits only).
fn tag_ok(tag: &str) -> bool {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^v?[0-9]+\.[0-9]+\.[0-9]+$").expect("constant regex")).is_match(tag)
}

fn installer_name_ok(name: &str) -> bool {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^Gabay[ .-]Setup[ .-][0-9]+\.[0-9]+\.[0-9]+\.exe$").expect("constant regex")).is_match(name)
}

/// [major, minor, patch] of a version; anything missing or not a number is 0.
fn parts(v: &str) -> [u64; 3] {
    let v = v.strip_prefix('v').unwrap_or(v);
    let mut out = [0u64; 3];
    for (i, p) in v.split('.').take(3).enumerate() {
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        out[i] = digits.parse().unwrap_or(0);
    }
    out
}

/// True when version a is newer than b.
fn newer(a: &str, b: &str) -> bool {
    parts(a) > parts(b)
}

/// The release check() acts on, and what it offers. `body` is the API reply: one release, or (preview) a list.
fn decide(body: &Value, preview: bool, current: &str) -> Option<(Found, String)> {
    let rel = if preview {
        let mut list: Vec<&Value> = body
            .as_array()?
            .iter()
            .filter(|r| r.get("draft") != Some(&Value::Bool(true)) && r.get("tag_name").and_then(Value::as_str).is_some_and(tag_ok))
            .collect();
        list.sort_by(|a, b| {
            let (x, y) = (a["tag_name"].as_str().unwrap_or(""), b["tag_name"].as_str().unwrap_or(""));
            if newer(x, y) {
                std::cmp::Ordering::Less
            } else if newer(y, x) {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        });
        *list.first()?
    } else {
        body
    };
    let tag = rel.get("tag_name").and_then(Value::as_str)?;
    if !tag_ok(tag) || !newer(tag, current) {
        return None;
    }
    let assets = rel.get("assets").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let url_of = |a: &Value| a.get("browser_download_url").and_then(Value::as_str).filter(|u| u.starts_with(DOWNLOADS)).map(str::to_string);
    let named = |f: &dyn Fn(&str) -> bool| assets.iter().find(|a| a.get("name").and_then(Value::as_str).is_some_and(f));
    let yml = named(&|n| n == "latest.yml").and_then(url_of)?;
    let exe = named(&installer_name_ok).and_then(url_of)?;
    let notes: String = rel.get("body").and_then(Value::as_str).unwrap_or("").chars().take(600).collect();
    let found = Found { version: tag.strip_prefix('v').unwrap_or(tag).to_string(), yml, exe };
    Some((found, notes))
}

/// UpdateInfo { version, notes } or null when up to date or offline. Remembers what it found for install().
pub fn check(channel: &str, current: &str) -> Value {
    let preview = channel == "preview";
    let url = if preview {
        "https://api.github.com/repos/IkariShinjiii/gabay/releases?per_page=10".to_string()
    } else {
        "https://api.github.com/repos/IkariShinjiii/gabay/releases/latest".to_string()
    };
    let Some(client) = http(true) else { return Value::Null };
    let Ok(res) = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Gabay")
        .timeout(Duration::from_secs(15))
        .send()
    else {
        return Value::Null;
    };
    if !res.status().is_success() {
        return Value::Null;
    }
    let Ok(body) = res.json::<Value>() else { return Value::Null };
    match decide(&body, preview, current) {
        Some((found, notes)) => {
            let version = found.version.clone();
            *lock(&FOUND) = Some(found);
            json!({ "version": version, "notes": notes })
        }
        None => Value::Null,
    }
}

/// Where an install is: downloading (bytes so far of the total, 0 if unknown), checking the file, starting it, or failed.
fn report(tell: &dyn Fn(Value), version: &str, phase: &str, received: u64, total: u64) {
    let p = json!({ "version": version, "phase": phase, "received": received, "total": total });
    *lock(&PROGRESS) = Some(p.clone());
    tell(p);
}

/// latest.yml -> (sha512 in base64, size in bytes or 0). None when there is no sha512.
fn parse_yml(yml: &str) -> Option<(String, u64)> {
    static SHA: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SIZE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let sha = SHA.get_or_init(|| Regex::new(r"(?m)^sha512:\s*(\S+)").expect("constant regex"));
    let size = SIZE.get_or_init(|| Regex::new(r"(?m)^\s*size:\s*([0-9]+)").expect("constant regex"));
    let sha = sha.captures(yml)?[1].to_string();
    let size = size.captures(yml).and_then(|c| c[1].parse().ok()).unwrap_or(0);
    Some((sha, size))
}

fn sha512_matches(data: &[u8], expected_b64: &str) -> bool {
    base64::engine::general_purpose::STANDARD.encode(Sha512::digest(data)) == expected_b64
}

/// A fresh, empty folder in the temp area for the installer.
fn temp_dir() -> Option<std::path::PathBuf> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let dir = std::env::temp_dir().join(format!("gabay-update-{}-{nanos}", std::process::id()));
    std::fs::create_dir(&dir).ok()?;
    Some(dir)
}

/// Downloads, checks the SHA-512 and starts the installer. None when anything is off.
/// The caller quits the app when this returns true.
fn attempt(f: &Found, tell: &dyn Fn(Value)) -> Option<()> {
    let step = |phase: &str, received: u64, total: u64| report(tell, &f.version, phase, received, total);
    step("downloading", 0, 0);
    let client = http(true)?;
    let res = client.get(&f.yml).timeout(Duration::from_secs(30)).send().ok()?;
    if !res.status().is_success() {
        return None;
    }
    let (sha, size) = parse_yml(&res.text().ok()?)?;
    let opts = Opts { size, max_bytes: MAX_INSTALLER, stall: STALL, total: INSTALL_TOTAL };
    let data = download::download(&client, &f.exe, &opts, &|r, t| step("downloading", r, t))?;
    let n = data.len() as u64;
    step("verifying", n, n);
    if !sha512_matches(&data, &sha) {
        return None;
    }
    let exe = temp_dir()?.join(format!("Gabay-Setup-{}.exe", f.version));
    std::fs::write(&exe, &data).ok()?;
    step("installing", n, n);
    // Silent install over the current one, then the new version starts by itself.
    use std::os::windows::process::CommandExt;
    std::process::Command::new(&exe)
        .args(["/S", "--updated", "--force-run"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(WINDOWS_DETACHED | WINDOWS_NO_WINDOW)
        .spawn()
        .ok()?;
    Some(())
}

fn run_install(tell: &dyn Fn(Value)) -> bool {
    let Some(f) = lock(&FOUND).clone() else { return false };
    if attempt(&f, tell).is_some() {
        return true;
    }
    // A failed install reports its last size, as the old code did.
    let (received, total) = lock(&PROGRESS)
        .as_ref()
        .map_or((0, 0), |p| (p["received"].as_u64().unwrap_or(0), p["total"].as_u64().unwrap_or(0)));
    report(tell, &f.version, "failed", received, total);
    false
}

/// Downloads, verifies and starts the installer, then the caller quits so it can replace the app. True: started.
/// One at a time: a second call waits for the running one and returns its result. `tell` gets each UpdateProgress.
pub fn install(tell: impl Fn(Value)) -> bool {
    single_flight(&FLIGHT, || run_install(&tell))
}

/// The install in progress, or the last one if it failed; null when none has run.
pub fn progress() -> Value {
    lock(&PROGRESS).clone().unwrap_or(Value::Null)
}

/// Someone is running `run` now; its result, for everyone who asked meanwhile.
struct Flight {
    done: Mutex<Option<bool>>,
    cv: Condvar,
}

fn single_flight(slot: &Mutex<Option<Arc<Flight>>>, run: impl FnOnce() -> bool) -> bool {
    let (flight, owner) = {
        let mut s = lock(slot);
        match s.as_ref() {
            Some(f) => (f.clone(), false),
            None => {
                let f = Arc::new(Flight { done: Mutex::new(None), cv: Condvar::new() });
                *s = Some(f.clone());
                (f, true)
            }
        }
    };
    if !owner {
        let mut done = lock(&flight.done);
        while done.is_none() {
            done = flight.cv.wait(done).unwrap_or_else(|e| e.into_inner());
        }
        return done.unwrap_or(false);
    }
    let result = run();
    *lock(&flight.done) = Some(result);
    flight.cv.notify_all();
    *lock(slot) = None;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number_not_text() {
        assert!(newer("1.10.0", "1.9.9"));
        assert!(newer("v1.6.10", "1.6.9"));
        assert!(!newer("1.6.9", "1.6.9"));
        assert!(!newer("1.6.0", "1.6.9"));
        assert!(newer("2", "1.99.99"));
    }

    #[test]
    fn tags_and_installer_names_are_strict() {
        assert!(tag_ok("v1.6.10") && tag_ok("1.6.10"));
        assert!(!tag_ok("1.6") && !tag_ok("v1.6.10-beta") && !tag_ok("1.6.10 "));
        assert!(installer_name_ok("Gabay-Setup-1.6.10.exe") && installer_name_ok("Gabay Setup 1.6.10.exe"));
        assert!(!installer_name_ok("Gabay-Setup-1.6.10.msi") && !installer_name_ok("Other-Setup-1.6.10.exe"));
    }

    #[test]
    fn yml_gives_sha_and_size() {
        let yml = "version: 1.6.10\nfiles:\n  - url: Gabay-Setup-1.6.10.exe\n    size: 123456\npath: Gabay-Setup-1.6.10.exe\nsha512: AbC+/==\n";
        assert_eq!(parse_yml(yml), Some(("AbC+/==".to_string(), 123_456)));
        assert_eq!(parse_yml("version: 1\n"), None);
        assert_eq!(parse_yml("sha512: X\n").map(|p| p.1), Some(0));
    }

    #[test]
    fn checksum_must_match_exactly() {
        let data = b"installer bytes";
        let good = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(data));
        assert!(sha512_matches(data, &good));
        assert!(!sha512_matches(b"other", &good));
        assert!(!sha512_matches(data, ""));
    }

    fn release(tag: &str, draft: bool, base: &str) -> Value {
        json!({
            "tag_name": tag,
            "draft": draft,
            "body": "notes",
            "assets": [
                { "name": "latest.yml", "browser_download_url": format!("{base}{tag}/latest.yml") },
                { "name": format!("Gabay-Setup-{}.exe", tag.trim_start_matches('v')), "browser_download_url": format!("{base}{tag}/x.exe") }
            ]
        })
    }

    #[test]
    fn stable_offers_only_a_newer_release_from_this_repo() {
        let base = DOWNLOADS;
        let rel = release("v1.7.0", false, base);
        let (f, notes) = decide(&rel, false, "1.6.9").expect("offer");
        assert_eq!(f.version, "1.7.0");
        assert_eq!(notes, "notes");
        assert!(decide(&rel, false, "1.7.0").is_none());
        let foreign = release("v1.7.0", false, "https://example.com/");
        assert!(decide(&foreign, false, "1.6.9").is_none());
    }

    #[test]
    fn preview_takes_the_newest_non_draft() {
        let base = DOWNLOADS;
        let list = json!([release("v1.6.9", false, base), release("v1.8.0", true, base), release("v1.7.1", false, base)]);
        let (f, _) = decide(&list, true, "1.6.9").expect("offer");
        assert_eq!(f.version, "1.7.1");
        assert!(decide(&json!([]), true, "1.6.9").is_none());
    }

    #[test]
    fn single_flight_runs_once_and_shares_the_result() {
        let slot = Mutex::new(None);
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let gate = Mutex::new(false);
        let cv = Condvar::new();
        std::thread::scope(|s| {
            let first = s.spawn(|| {
                single_flight(&slot, || {
                    runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let mut open = lock(&gate);
                    while !*open {
                        open = cv.wait(open).unwrap_or_else(|e| e.into_inner());
                    }
                    true
                })
            });
            while runs.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            let second = s.spawn(|| single_flight(&slot, || false));
            std::thread::sleep(Duration::from_millis(50));
            *lock(&gate) = true;
            cv.notify_all();
            assert!(first.join().unwrap_or(false));
            assert!(second.join().unwrap_or(false));
        });
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Read-only, one request to the GitHub releases API. Nothing is downloaded. Run with --ignored.
    #[test]
    #[ignore]
    fn live_release_check_does_not_download() {
        let v = check("stable", "0.0.1");
        assert!(v.is_null() || v.get("version").is_some_and(Value::is_string), "{v}");
    }
}
