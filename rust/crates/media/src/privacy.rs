//! Camera and microphone in use, and by which apps. The registry's consent records are watched and read on a timer;
//! the microphone is also checked live, and the camera comes from Media Foundation's sensor reports. Nearly idle: the
//! waits below are the helper's own.
use crate::util::{self, json_str};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{s, w, Interface, HSTRING, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::IMMDeviceEnumerator;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, MMDeviceEnumerator, DEVICE_STATE_ACTIVE, eCapture,
};
use windows::Win32::Media::MediaFoundation::{
    IMFSensorActivitiesReport, IMFSensorActivitiesReportCallback, IMFSensorActivitiesReportCallback_Impl,
    IMFSensorActivityMonitor,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::RemoteDesktop::{WTSEnumerateProcessesW, WTSFreeMemory, WTS_PROCESS_INFOW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_QWORD,
};
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::core::implement;

const CONSENT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";

/// The loop behind the `priv` lines. Sends a line when the lists change.
pub fn run_loop() {
    util::init_thread();
    // Without an event (or a key to watch) the loop just reads on its timer.
    let changed = unsafe { CreateEventW(None, false, false, None) }.map(|h| h.0 as isize).unwrap_or(0);
    let store = open_key(HKEY_CURRENT_USER, CONSENT);
    let mut watching = store.is_some() && changed != 0;
    let streaming = Arc::new(Mutex::new(Vec::new()));
    // Kept alive for as long as the loop runs (the camera reports stop with it).
    let _camera = camera_monitor(changed, streaming.clone());
    let mut armed = false; // the registry change notification is one-shot: re-armed after each signal
    let mut dirty = true;
    let (mut reg_mic, mut reg_cam): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut next_read = Instant::now();
    let mut last: Option<String> = None;
    loop {
        if dirty || Instant::now() >= next_read {
            // Arm the notification before reading, so a change during the read still wakes the next wait.
            if let (true, false, Some(key)) = (watching, armed, store.as_ref()) {
                let filter = REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET;
                let event = HANDLE(changed as *mut c_void);
                let ok = unsafe { RegNotifyChangeKeyValue(key.0, true, filter, Some(event), true) } == ERROR_SUCCESS;
                if ok {
                    armed = true;
                } else {
                    watching = false;
                }
            }
            reg_mic = in_use("microphone");
            reg_cam = in_use("webcam");
            dirty = false;
            next_read = Instant::now() + Duration::from_secs(if watching { 60 } else { 2 });
        }
        let mut mic = reg_mic.clone();
        for name in recording() {
            if !mic.contains(&name) {
                mic.push(name);
            }
        }
        let mut cam = reg_cam.clone();
        // A process that quit mid-stream may never send a closing report: live_proc_name drops it once it is gone.
        let pids = streaming.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for pid in pids {
            if pid == 0 {
                continue;
            }
            if let Some(name) = live_proc_name(pid) {
                if !cam.contains(&name) {
                    cam.push(name);
                }
            }
        }
        let now = format!("{{\"mic\":{},\"cam\":{}}}", names_json(&mic), names_json(&cam));
        if last.as_deref() != Some(now.as_str()) {
            common::send(&format!("priv {now}"));
            last = Some(now);
        }
        let wait_ms = if common::FS_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) || util::idle_ms() > 60_000 {
            5000
        } else {
            1500
        };
        if watching {
            // The wait is the loop's sleep: it returns early on a registry change or a camera report.
            if unsafe { WaitForSingleObject(HANDLE(changed as *mut c_void), wait_ms) } == WAIT_OBJECT_0 {
                armed = false;
                dirty = true;
                std::thread::sleep(Duration::from_millis(150)); // let a burst of writes settle before reading
            }
        } else {
            std::thread::sleep(Duration::from_millis(u64::from(wait_ms)));
        }
    }
}

/// Apps that have the camera or microphone open, by the names the helper has always shown.
fn in_use(cap: &str) -> Vec<String> {
    let mut found = Vec::new();
    let Some(root) = open_key(HKEY_CURRENT_USER, &format!(r"{CONSENT}\{cap}")) else { return found };
    for name in subkeys(root.0) {
        let Some(sub) = open_key(root.0, &name) else { continue };
        if name == "NonPackaged" {
            for app in subkeys(sub.0) {
                if let Some(a) = open_key(sub.0, &app) {
                    if active(a.0) {
                        found.push(app_name(&app));
                    }
                }
            }
        } else if active(sub.0) {
            found.push(account_name(&name));
        }
    }
    found
}

/// A program's name from its consent key: the path, with '#' for '\', as the file name without extension.
fn app_name(key: &str) -> String {
    file_stem(&key.replace('#', "\\"))
}

/// A packaged app's name from its consent key: the part before the first '_' (the whole name if that is first).
fn account_name(key: &str) -> String {
    match key.find('_') {
        Some(u) if u > 0 => key[..u].to_owned(),
        _ => key.to_owned(),
    }
}

/// An open registry key, closed when it goes out of scope.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn open_key(parent: HKEY, sub: &str) -> Option<Key> {
    let mut key = HKEY::default();
    let name = HSTRING::from(sub);
    let ok = unsafe { RegOpenKeyExW(parent, &name, Some(0), KEY_READ, &mut key) } == ERROR_SUCCESS;
    ok.then_some(Key(key))
}

fn subkeys(key: HKEY) -> Vec<String> {
    let mut names = Vec::new();
    for i in 0u32.. {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let r = unsafe { RegEnumKeyExW(key, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        if r != ERROR_SUCCESS {
            break;
        }
        names.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    names
}

/// A QWORD value of the key, or None when it is missing or another type.
fn qword(key: HKEY, name: &str) -> Option<u64> {
    let mut value = 0u64;
    let mut len = std::mem::size_of::<u64>() as u32;
    let name = HSTRING::from(name);
    let r = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            &name,
            RRF_RT_REG_QWORD,
            None,
            Some(&mut value as *mut u64 as *mut c_void),
            Some(&mut len),
        )
    };
    (r == ERROR_SUCCESS && len == 8).then_some(value)
}

fn active(key: HKEY) -> bool {
    is_active(qword(key, "LastUsedTimeStart"), qword(key, "LastUsedTimeStop"), boot_filetime())
}

/// Started and not stopped since this boot. A start from before the boot with no stop is a leftover (the app was killed
/// or the PC shut down mid-use), not use.
fn is_active(start: Option<u64>, stop: Option<u64>, booted_at: i64) -> bool {
    matches!((start, stop), (Some(s), Some(0)) if s as i64 >= booted_at)
}

/// The moment the PC booted, as a FILETIME (100 ns ticks since 1601).
fn boot_filetime() -> i64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    let now = (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime);
    let up = unsafe { GetTickCount64() } as i64;
    now - up * 10_000
}

/// Apps recording from an input device right now, by name.
fn recording() -> Vec<String> {
    let mut found = Vec::new();
    let Ok(en) = (unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None::<&windows::core::IUnknown>, CLSCTX_ALL) })
    else {
        return found;
    };
    let Ok(devices) = (unsafe { en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }) else { return found };
    let count = unsafe { devices.GetCount() }.unwrap_or(0);
    for i in 0..count {
        let Ok(device) = (unsafe { devices.Item(i) }) else { continue };
        let Ok(manager) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else { continue };
        let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else { continue };
        let n = unsafe { sessions.GetCount() }.unwrap_or(0);
        for j in 0..n {
            let Ok(control) = (unsafe { sessions.GetSession(j) }) else { continue };
            let Ok(control) = control.cast::<IAudioSessionControl2>() else { continue };
            if unsafe { control.GetState() }.ok() != Some(AudioSessionStateActive) {
                continue;
            }
            let pid = unsafe { control.GetProcessId() }.unwrap_or(0);
            if pid == 0 {
                continue;
            }
            if let Some(name) = live_proc_name(pid) {
                if !found.contains(&name) {
                    found.push(name);
                }
            }
        }
    }
    found
}

/// The name shown for a running process: its program file's name, else the name Windows lists for it, else "An app".
/// None when no such process is running.
fn live_proc_name(pid: u32) -> Option<String> {
    if let Some(path) = common::proc_path(pid) {
        return Some(file_stem(&path));
    }
    match listed_name(pid) {
        Ok(Some(name)) if !name.is_empty() => Some(name),
        Ok(None) => None,
        _ => Some("An app".to_owned()),
    }
}

/// The name Windows lists for a process (without .exe). Ok(None) when the process isn't in the list.
fn listed_name(pid: u32) -> Result<Option<String>, ()> {
    let mut list: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe { WTSEnumerateProcessesW(None, 0, 1, &mut list, &mut count) }.map_err(|_| ())?;
    if list.is_null() {
        return Ok(None);
    }
    let procs = unsafe { std::slice::from_raw_parts(list, count as usize) };
    let name = procs
        .iter()
        .find(|p| p.ProcessId == pid)
        .map(|p| unsafe { p.pProcessName.to_string() }.unwrap_or_default());
    unsafe { WTSFreeMemory(list.cast()) };
    Ok(name.map(|n| strip_exe(&n)))
}

fn strip_exe(name: &str) -> String {
    match name.len().checked_sub(4) {
        Some(i) if name.is_char_boundary(i) && name[i..].eq_ignore_ascii_case(".exe") => name[..i].to_owned(),
        _ => name.to_owned(),
    }
}

/// The file name without its extension, as .NET's Path.GetFileNameWithoutExtension gives it for a Windows path.
fn file_stem(path: &str) -> String {
    let name = path.rsplit(['\\', '/', ':']).next().unwrap_or_default();
    name.rfind('.').map_or(name, |i| &name[..i]).to_owned()
}

fn names_json(names: &[String]) -> String {
    let items: Vec<String> = names.iter().map(|n| json_str(Some(n))).collect();
    format!("[{}]", items.join(","))
}

/// Receives the camera's activity reports: the pids streaming now, and a wake-up for the loop.
#[implement(IMFSensorActivitiesReportCallback)]
struct CameraWatch {
    streaming: Arc<Mutex<Vec<u32>>>,
    changed: isize, // the loop's event
}

impl IMFSensorActivitiesReportCallback_Impl for CameraWatch_Impl {
    fn OnActivitiesReport(&self, report: windows::core::Ref<IMFSensorActivitiesReport>) -> windows::core::Result<()> {
        // The list is replaced only when the whole report read. Nothing is returned as an error.
        if let Ok(pids) = report.ok().and_then(read_streams) {
            *self.streaming.lock().unwrap_or_else(|e| e.into_inner()) = pids;
            let _ = unsafe { SetEvent(HANDLE(self.changed as *mut c_void)) };
        }
        Ok(())
    }
}

/// The pids streaming from the camera in one report, each once.
fn read_streams(report: &IMFSensorActivitiesReport) -> windows::core::Result<Vec<u32>> {
    let mut pids = Vec::new();
    let count = unsafe { report.GetCount() }?;
    for i in 0..count {
        let activity = unsafe { report.GetActivityReport(i) }?;
        let processes = unsafe { activity.GetProcessCount() }?;
        for j in 0..processes {
            let process = unsafe { activity.GetProcessActivity(j) }?;
            let on = unsafe { process.GetStreamingState() }?.as_bool();
            let pid = unsafe { process.GetProcessId() }?;
            if on && !pids.contains(&pid) {
                pids.push(pid);
            }
        }
    }
    Ok(pids)
}

/// Media Foundation is looked up when needed, not linked: a PC without it must still run the helper.
fn proc_addr<F: Copy>(module: PCWSTR, name: PCSTR) -> Option<F> {
    type ProcFn = unsafe extern "system" fn() -> isize;
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<ProcFn>());
    let lib = unsafe { LoadLibraryExW(module, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
    let f: ProcFn = unsafe { GetProcAddress(lib, name) }?;
    // Both are one pointer wide (asserted above), and the callers name the function's real type.
    Some(unsafe { std::mem::transmute_copy::<ProcFn, F>(&f) })
}

/// Starts Media Foundation and the camera's sensor monitor. None when either is missing: camera use then comes from the
/// registry only.
fn camera_monitor(changed: isize, streaming: Arc<Mutex<Vec<u32>>>) -> Option<IMFSensorActivityMonitor> {
    type Startup = unsafe extern "system" fn(u32, u32) -> windows::core::HRESULT;
    type Create = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> windows::core::HRESULT;
    let startup: Startup = proc_addr(w!("mfplat.dll"), s!("MFStartup"))?;
    let _ = unsafe { startup(0x0002_0070, 0) }; // MF_VERSION; the helper never checked the result
    let create: Create = proc_addr(w!("mfsensorgroup.dll"), s!("MFCreateSensorActivityMonitor"))?;
    let callback: IMFSensorActivitiesReportCallback = CameraWatch { streaming, changed }.into();
    let mut raw = std::ptr::null_mut();
    if unsafe { create(callback.as_raw(), &mut raw) }.is_err() || raw.is_null() {
        return None;
    }
    let monitor = unsafe { IMFSensorActivityMonitor::from_raw(raw) };
    unsafe { monitor.Start() }.ok()?;
    Some(monitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_needs_a_start_after_boot_and_no_stop() {
        assert!(is_active(Some(200), Some(0), 100));
        assert!(!is_active(Some(50), Some(0), 100)); // from before this boot
        assert!(!is_active(Some(200), Some(5), 100)); // stopped
        assert!(!is_active(Some(200), None, 100)); // no stop value
        assert!(!is_active(None, Some(0), 100));
    }

    #[test]
    fn names_come_out_as_the_helper_showed_them() {
        assert_eq!(file_stem(r"C:\Program Files\App\app.exe"), "app");
        assert_eq!(file_stem(r"C:\dir.x\noext"), "noext");
        assert_eq!(file_stem(".hidden"), "");
        assert_eq!(app_name("C#Program Files#tool.exe"), "tool");
        assert_eq!(account_name("Some.App_8wekyb3d8bbwe"), "Some.App");
        assert_eq!(account_name("_odd"), "_odd");
        assert_eq!(strip_exe("Chrome.EXE"), "Chrome");
        assert_eq!(strip_exe("svc"), "svc");
    }

    #[test]
    fn lists_are_json_arrays_of_strings() {
        assert_eq!(names_json(&[]), "[]");
        assert_eq!(names_json(&["a\"b".to_owned(), "c".to_owned()]), r#"["a\"b","c"]"#);
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Read-only: prints how many entries each list has, never a name.
    #[test]
    #[ignore]
    fn privacy_lists_counts() {
        crate::util::init_thread();
        println!("mic {} cam {} recording {}", in_use("microphone").len(), in_use("webcam").len(), recording().len());
    }
}
