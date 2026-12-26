//! Ports of electron/power.ts, electron/project.ts and electron/stats.ts.
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::core::{BOOL, HSTRING};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{FILETIME, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{HDC, HMONITOR};
use windows::Win32::Graphics::Gdi::EnumDisplayMonitors;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::system_path;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// lock, sleep, restart or shutdown; anything else is refused. With GABAY_DRY_RUN=1 in a debug build it only logs.
pub fn power(action: &str) -> bool {
    if cfg!(debug_assertions) && std::env::var("GABAY_DRY_RUN").as_deref() == Ok("1") && matches!(action, "lock" | "sleep" | "restart" | "shutdown") {
        eprintln!("[gabay] dry-run power action: {action}");
        return true;
    }
    match action {
        "lock" => unsafe { LockWorkStation().is_ok() },
        // SetSuspendState(Suspend): not hibernate, as the old Application.SetSuspendState call was.
        "sleep" => unsafe { SetSuspendState(false, false, false) },
        "restart" => run_fixed(&["/r", "/t", "0"]),
        "shutdown" => run_fixed(&["/s", "/t", "0"]),
        _ => false,
    }
}

/// shutdown.exe from %SystemRoot%, with fixed arguments; true when it exits with 0.
fn run_fixed(args: &[&str]) -> bool {
    Command::new(system_path(r"System32\shutdown.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// internal, clone, extend or external.
pub fn project_mode() -> &'static str {
    let monitors = monitor_rects();
    if monitors.len() >= 2 {
        let (a, b) = (monitors[0], monitors[1]);
        return if a.left == b.left && a.top == b.top { "clone" } else { "extend" };
    }
    // With no display, or one the config says is the built-in panel, the old code said "internal".
    if single_is_internal() {
        "internal"
    } else {
        "external"
    }
}

/// Switch with Windows' own DisplaySwitch.exe (what Win+P uses). Fixed path, argument from a fixed list, no shell.
pub fn set_project_mode(mode: &str) -> bool {
    if !matches!(mode, "internal" | "clone" | "extend" | "external") {
        return false;
    }
    let Ok(mut child) = Command::new(system_path(r"System32\DisplaySwitch.exe"))
        .arg(format!("/{mode}"))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => sleep(Duration::from_millis(50)),
            _ => {
                // Our own child, past its timeout.
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

unsafe extern "system" fn collect_monitor(_: HMONITOR, _: HDC, rect: *mut RECT, data: LPARAM) -> BOOL {
    let out = &mut *(data.0 as *mut Vec<RECT>);
    out.push(*rect);
    BOOL(1)
}

/// The bounds of every display, in the order Windows lists them.
fn monitor_rects() -> Vec<RECT> {
    let mut out: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut out as *mut Vec<RECT> as isize));
    }
    out
}

/// Whether the one active display is the built-in panel. Unknown counts as internal, as Electron's unknown did.
fn single_is_internal() -> bool {
    unsafe {
        let (mut n_paths, mut n_modes) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes).0 != 0 {
            return true;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, paths.as_mut_ptr(), &mut n_modes, modes.as_mut_ptr(), None).0 != 0 {
            return true;
        }
        let mut internal = n_paths == 0;
        for p in &paths[..n_paths as usize] {
            let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut name.header) == 0 {
                let tech = name.outputTechnology;
                internal |= tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED;
            }
        }
        internal
    }
}

/// SystemStats
pub fn stats() -> Value {
    static LAST: Mutex<Option<(Snap, Instant)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    // A snapshot older than 3 s is too stale to average over (the panel was closed meanwhile): measure a fresh one.
    let base = match *last {
        Some((snap, at)) if at.elapsed() <= Duration::from_secs(3) => snap,
        _ => {
            let snap = cpu_snapshot();
            sleep(Duration::from_millis(250));
            snap
        }
    };
    let now = cpu_snapshot();
    let (d_total, d_idle) = (now.total.saturating_sub(base.total), now.idle.saturating_sub(base.idle));
    let cpu = if d_total > 0 { ((1.0 - d_idle as f64 / d_total as f64) * 100.0).clamp(0.0, 100.0) } else { 0.0 };
    *last = Some((now, Instant::now()));

    let (ram_total, ram_free) = unsafe {
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if GlobalMemoryStatusEx(&mut m).is_ok() { (m.ullTotalPhys, m.ullAvailPhys) } else { (0, 0) }
    };
    let (disk_total, disk_used) = system_disk();
    json!({
        "cpuPercent": cpu,
        "ramUsedBytes": ram_total.saturating_sub(ram_free),
        "ramTotalBytes": ram_total,
        "diskUsedBytes": disk_used,
        "diskTotalBytes": disk_total,
    })
}

#[derive(Clone, Copy)]
struct Snap {
    idle: u64,
    /// Kernel time includes idle time, so this is all the time.
    total: u64,
}

fn filetime(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

fn cpu_snapshot() -> Snap {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
    }
    Snap { idle: filetime(idle), total: filetime(kernel) + filetime(user) }
}

/// System drive (total, used) in bytes; (0, 0) if it can't be read. Cheap, and the figure barely moves.
fn system_disk() -> (u64, u64) {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let (mut free_to_caller, mut total) = (0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(&HSTRING::from(format!("{drive}\\")), Some(&mut free_to_caller), Some(&mut total), None).is_ok() };
    if ok { (total, total.saturating_sub(free_to_caller)) } else { (0, 0) }
}
