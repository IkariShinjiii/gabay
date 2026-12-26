//! Port of electron/recentFiles.ts (read the registry directly instead of reg.exe).
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use windows::core::HSTRING;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{HKEY, RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_VALUE_TYPE};

use crate::lnk;

pub struct RecentFile {
    pub path: String,
    pub name: String,
    pub folder: String,
}

const ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";

/// One registry DWORD, or None when it isn't set (or isn't a DWORD).
fn reg_dword(root: HKEY, key: &str, value: &str) -> Option<u32> {
    unsafe {
        let mut h = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(key), None, KEY_READ, &mut h) != ERROR_SUCCESS {
            return None;
        }
        let mut data = 0u32;
        let mut size = 4u32;
        let mut kind = REG_VALUE_TYPE(0);
        let r = RegQueryValueExW(h, &HSTRING::from(value), None, Some(&mut kind), Some(&mut data as *mut u32 as *mut u8), Some(&mut size));
        let _ = RegCloseKey(h);
        (r == ERROR_SUCCESS && kind == REG_DWORD).then_some(data)
    }
}

/// Whether Windows keeps the recent-items list: its Settings switch is on (on when unset) and no policy turns it off.
/// Reading three values is quick, so nothing is cached.
fn windows_keeps_recent() -> bool {
    let track = reg_dword(HKEY_CURRENT_USER, ADVANCED, "Start_TrackDocs");
    let user = reg_dword(HKEY_CURRENT_USER, POLICIES, "NoRecentDocsHistory");
    let machine = reg_dword(HKEY_LOCAL_MACHINE, POLICIES, "NoRecentDocsHistory");
    track != Some(0) && user != Some(1) && machine != Some(1)
}

fn is_local_drive_path(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// Up to `max` files opened recently, newest first. Only files on a local drive that still exist (no folders, no
/// network paths, which can stall while a share is offline, and no shortcuts).
pub fn recent(max: usize) -> Vec<RecentFile> {
    if !windows_keeps_recent() {
        return Vec::new();
    }
    let Ok(appdata) = std::env::var("APPDATA") else { return Vec::new() };
    let dir = PathBuf::from(appdata).join("Microsoft").join("Windows").join("Recent");
    let Ok(items) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut stamped: Vec<(PathBuf, u128)> = items
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".lnk"))
        .map(|e| {
            let t = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis());
            (e.path(), t)
        })
        .collect();
    stamped.sort_by_key(|a| std::cmp::Reverse(a.1));

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (p, t) in stamped.into_iter().take(40) {
        if out.len() >= max || t == 0 {
            break;
        }
        let Some((target, _)) = lnk::read(&p.to_string_lossy()) else { continue };
        let lower = target.to_lowercase();
        if !is_local_drive_path(&target) || lower.ends_with(".lnk") || lower.ends_with(".url") || seen.contains(&lower) {
            continue;
        }
        if !std::fs::metadata(&target).is_ok_and(|m| m.is_file()) {
            continue; // gone, or on a drive that isn't there now
        }
        seen.insert(lower);
        let path = Path::new(&target);
        let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let folder = path.parent().and_then(|d| d.file_name()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        out.push(RecentFile { path: target.clone(), name: name.chars().take(200).collect(), folder: folder.chars().take(80).collect() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_drive_paths() {
        assert!(is_local_drive_path(r"C:\Users\x\a.txt"));
        assert!(is_local_drive_path(r"d:\a"));
        assert!(!is_local_drive_path(r"\\server\share\a.txt"));
        assert!(!is_local_drive_path(r"C:relative"));
    }
}
