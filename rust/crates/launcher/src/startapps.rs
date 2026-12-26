//! The apps the Start menu lists, from the shell's Apps folder: what PowerShell's Get-StartApps reads.
use std::ffi::c_void;

use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    IEnumShellItems, IShellItem, IShellItem2, SHGetKnownFolderItem, BHID_EnumItems, FOLDERID_AppsFolder, KF_FLAG_DEFAULT,
    SIGDN_NORMALDISPLAY,
};

use crate::Com;

/// System.AppUserModel.ID, the key the Apps folder gives each app.
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

pub(crate) struct StartApp {
    pub name: String,
    pub app_id: String,
}

/// Apps with an AppUserModelID, in the shell's order. Empty if the shell can't be asked.
pub(crate) fn list() -> Vec<StartApp> {
    let _com = Com::new();
    unsafe { enumerate().unwrap_or_default() }
}

unsafe fn enumerate() -> windows::core::Result<Vec<StartApp>> {
    let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
    let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
    let mut out = Vec::new();
    loop {
        let mut slot = [None];
        let mut fetched = 0u32;
        // S_FALSE with nothing fetched is the end of the list.
        if items.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
            break;
        }
        let Some(item) = slot[0].take() else { break };
        let Ok(item2) = item.cast::<IShellItem2>() else { continue };
        let Ok(app_id) = item2.GetString(&PKEY_APP_USER_MODEL_ID) else { continue };
        let app_id = take_pwstr(app_id);
        if app_id.is_empty() {
            continue;
        }
        let name = match item.GetDisplayName(SIGDN_NORMALDISPLAY) {
            Ok(p) => take_pwstr(p),
            Err(_) => continue,
        };
        out.push(StartApp { name, app_id });
    }
    Ok(out)
}

/// Copies a shell-allocated string and frees it.
unsafe fn take_pwstr(p: PWSTR) -> String {
    let s = if p.is_null() { String::new() } else { p.to_string().unwrap_or_default() };
    CoTaskMemFree(Some(p.0 as *const c_void));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read-only. Prints counts and whether the AppIDs are the same set as PowerShell's Get-StartApps (no names).
    #[test]
    #[ignore]
    fn same_apps_as_get_startapps() {
        let mine = list();
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Get-StartApps | ForEach-Object { $_.AppID }"])
            .output()
            .expect("powershell");
        let theirs: std::collections::HashSet<String> =
            String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
        let ours: std::collections::HashSet<String> = mine.iter().map(|a| a.app_id.clone()).collect();
        eprintln!("shell: {} apps ({} unique AppIDs), Get-StartApps: {} AppIDs, same set: {}", mine.len(), ours.len(), theirs.len(), ours == theirs);
    }
}
