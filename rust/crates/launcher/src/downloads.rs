//! Port of electron/downloads.ts.
//! Browser downloads in progress, from the Downloads folder: Chrome, Edge and Brave write "<name>.crdownload", Firefox
//! "<name>.part". While one exists its size is read once a second; when it disappears and the final file is there, the
//! download finished. Nothing runs while no download is active (only the folder watcher, which is event-driven).
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Downloads, KF_FLAG_DEFAULT};

static STOP: AtomicBool = AtomicBool::new(false);
/// The watched folder's handle while the watcher runs (0 otherwise), so stop() can cancel the wait.
static DIR_HANDLE: AtomicIsize = AtomicIsize::new(0);

fn temp_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\.(crdownload|part|partial|download)$").expect("static regex"))
}

fn unconfirmed_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^Unconfirmed [0-9]+$").expect("static regex"))
}

/// The name a temp file will get when it finishes ("" for Chromium's placeholder before the real name is known).
fn final_name(temp: &str) -> String {
    let stem = temp_re().replace(temp, "");
    if unconfirmed_re().is_match(&stem) { String::new() } else { stem.into_owned() }
}

/// Watches the Downloads folder on its own thread. `progress` gets DownloadState or null; `done` the finished file's name.
pub fn start(progress: impl Fn(Value) + Send + 'static, done: impl Fn(String) + Send + 'static) {
    std::thread::spawn(move || {
        if let Some(dir) = downloads_dir() {
            watch(&dir, &progress, &done);
        }
    });
}

pub fn stop() {
    STOP.store(true, SeqCst);
    let h = DIR_HANDLE.load(SeqCst);
    if h != 0 {
        // Ends the pending read with an error, so the watcher's loop exits.
        unsafe { let _ = CancelIoEx(HANDLE(h as *mut c_void), None); }
    }
}

fn downloads_dir() -> Option<PathBuf> {
    unsafe {
        let p: PWSTR = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s.map(PathBuf::from)
    }
}

/// The watcher loop: waits for changes to the folder, and while downloads are active, ticks once a second.
fn watch(dir: &Path, progress: &impl Fn(Value), done: &impl Fn(String)) {
    let handle = unsafe {
        CreateFileW(
            &HSTRING::from(dir.to_string_lossy().as_ref()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    };
    let Ok(handle) = handle else { return }; // No Downloads folder: feature off.
    DIR_HANDLE.store(handle.0 as isize, SeqCst);
    let event = unsafe { CreateEventW(None, true, false, None) };
    let Ok(event) = event else {
        unsafe { let _ = CloseHandle(handle); }
        DIR_HANDLE.store(0, SeqCst);
        return;
    };

    let mut buf = vec![0u32; 16 * 1024 / 4]; // FILE_NOTIFY_INFORMATION records, 4-byte aligned
    let mut overlapped = OVERLAPPED { hEvent: event, ..Default::default() };
    let mut pending = false; // one read at a time: buf and overlapped belong to the kernel until it completes
    let mut active: HashMap<String, u64> = HashMap::new(); // temp file -> bytes so far
    let mut last_tick: Option<Instant> = None; // Some while the 1 s poll runs
    while !STOP.load(SeqCst) {
        if !pending {
            let issued = unsafe {
                ResetEvent(event).ok();
                ReadDirectoryChangesW(
                    handle,
                    buf.as_mut_ptr() as *mut c_void,
                    (buf.len() * 4) as u32,
                    false,
                    FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE,
                    None,
                    Some(&mut overlapped),
                    None,
                )
            };
            // Pending is the normal outcome of an overlapped read; anything else means the folder is gone.
            match issued {
                Ok(()) => pending = true,
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => pending = true,
                Err(_) => break,
            }
        }
        let wait = if last_tick.is_some() { 1000 } else { INFINITE };
        let waited = unsafe { WaitForSingleObject(event, wait) };
        if waited == WAIT_OBJECT_0 {
            pending = false;
            let mut got = 0u32;
            if unsafe { GetOverlappedResult(handle, &overlapped, &mut got, false) }.is_err() {
                break; // cancelled by stop(), or the folder went away
            }
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got as usize) };
            for file in notified_names(bytes) {
                if temp_re().is_match(&file) && !active.contains_key(&file) {
                    active.insert(file, 0);
                    last_tick.get_or_insert_with(Instant::now);
                }
            }
        } else if waited != WAIT_TIMEOUT {
            break;
        }
        if let Some(t) = last_tick {
            if t.elapsed() >= Duration::from_secs(1) {
                let polling = tick(dir, &mut active, progress, done);
                last_tick = polling.then(Instant::now);
            }
        }
    }
    unsafe {
        if pending {
            // Wait for the kernel to let go of buf before it is dropped.
            let _ = CancelIoEx(handle, Some(&overlapped));
            let mut got = 0u32;
            let _ = GetOverlappedResult(handle, &overlapped, &mut got, true);
        }
        DIR_HANDLE.store(0, SeqCst);
        let _ = CloseHandle(event);
        let _ = CloseHandle(handle);
    }
}

/// The file names in one FILE_NOTIFY_INFORMATION buffer (NextEntryOffset, Action, FileNameLength, FileName).
fn notified_names(bytes: &[u8]) -> Vec<String> {
    let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let mut out = Vec::new();
    let mut off = 0usize;
    while let (Some(next), Some(len)) = (u32_at(off), u32_at(off + 8)) {
        let Some(raw) = bytes.get(off + 12..off + 12 + len) else { break };
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        out.push(String::from_utf16_lossy(&units));
        if next == 0 {
            break;
        }
        off += next;
    }
    out
}

/// One poll: sizes of the active downloads, finished ones reported. Returns whether any download is still active.
fn tick(dir: &Path, active: &mut HashMap<String, u64>, progress: &impl Fn(Value), done: &impl Fn(String)) -> bool {
    for f in active.keys().cloned().collect::<Vec<_>>() {
        match std::fs::metadata(dir.join(&f)) {
            Ok(m) => {
                active.insert(f, m.len());
            }
            Err(_) => {
                // Gone: renamed to its final name (done) or cancelled.
                active.remove(&f);
                let name = final_name(&f);
                if !name.is_empty() && std::fs::metadata(dir.join(&name)).is_ok() {
                    done(name);
                }
            }
        }
    }
    if active.is_empty() {
        progress(Value::Null);
        return false;
    }
    // The biggest download in progress is the one shown.
    let (f, bytes) = active.iter().max_by_key(|(_, b)| **b).map(|(f, b)| (f.clone(), *b)).unwrap_or_default();
    let name = final_name(&f);
    progress(json!({ "name": if name.is_empty() { "Download".to_string() } else { name }, "bytes": bytes }));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_names_map_to_final_names() {
        assert_eq!(final_name("report.pdf.crdownload"), "report.pdf");
        assert_eq!(final_name("setup.exe.PART"), "setup.exe");
        assert_eq!(final_name("Unconfirmed 123.crdownload"), "");
        assert!(temp_re().is_match("a.partial"));
        assert!(!temp_re().is_match("a.pdf"));
    }

    #[test]
    fn notify_records_are_parsed() {
        // Two records: "a.part" (with a trailing record) and "b.pdf".
        let rec = |next: u32, name: &str| {
            let units: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
            let mut v = next.to_le_bytes().to_vec();
            v.extend(1u32.to_le_bytes());
            v.extend((units.len() as u32).to_le_bytes());
            v.extend(units);
            while v.len() % 4 != 0 {
                v.push(0);
            }
            v
        };
        let mut bytes = rec(0, "a.part");
        let second_at = bytes.len() as u32;
        bytes[0..4].copy_from_slice(&second_at.to_le_bytes());
        bytes.extend(rec(0, "b.pdf"));
        assert_eq!(notified_names(&bytes), vec!["a.part", "b.pdf"]);
    }
}
