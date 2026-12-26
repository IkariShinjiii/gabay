//! Starting with Windows: the person's own Run entry. Electron's had another name, which is taken over once.
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Registry::*;

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("Gabay");
const ELECTRON: PCWSTR = w!("electron.app.Gabay");

fn has(name: PCWSTR) -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, name, RRF_RT_REG_SZ, None, None, None) }.is_ok()
}
/// Task Manager's own switch: it keeps the Run entry and records an odd first byte for "off".
fn switched_off(name: PCWSTR) -> bool {
    let mut record = [0u8; 64];
    let mut size = record.len() as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, APPROVED, name, RRF_RT_REG_BINARY, None, Some(record.as_mut_ptr() as *mut _), Some(&mut size)) };
    r.is_ok() && size > 0 && record[0] & 1 == 1
}
pub fn is_on() -> bool {
    has(NAME)
}
fn remove(name: PCWSTR) {
    let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, name) };
}
pub fn turn(on: bool) {
    if !crate::PACKAGED {
        return; // a developer's build must not start with Windows
    }
    if !on {
        return remove(NAME);
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let line = HSTRING::from(format!("\"{}\"", exe.display()));
    let bytes = (line.len() as u32 + 1) * 2;
    let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(line.as_ptr() as *const _), bytes) };
    if r.is_err() {
        crate::log("login item", "not saved");
    }
}
/// On by default, once. Someone who had turned it off in the Electron version (in Gabay, which its marker shows, or in
/// Task Manager) keeps it off.
pub fn first_run() {
    let marker = crate::data_dir().join("login-default-applied");
    let had = has(ELECTRON);
    if had || !marker.exists() {
        turn(!switched_off(ELECTRON));
        remove(ELECTRON);
        let _ = std::fs::write(marker, "");
    }
}
