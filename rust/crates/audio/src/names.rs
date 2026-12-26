//! Names for the apps in the mixer: the file's FileDescription, else the file name.
use std::ffi::c_void;
use std::ptr::null_mut;

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

use crate::com::wide_nul;

/// Mixer row name: System sounds for pid 0, "App <pid>" when the path can't be read, else the description or file name.
pub(crate) fn app_name(pid: u32, path: Option<&str>) -> String {
    if pid == 0 {
        return "System sounds".to_string();
    }
    let Some(path) = path else { return format!("App {pid}") };
    if let Some(d) = file_description(path) {
        let d = d.trim();
        if !d.is_empty() {
            return d.to_string();
        }
    }
    file_stem_of(path).to_string()
}

/// The file name without its folder and last extension (as .NET's GetFileNameWithoutExtension).
pub(crate) fn file_stem_of(path: &str) -> &str {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) => &name[..i],
        None => name,
    }
}

/// FileDescription from the first language block of the file's version info, or None.
fn file_description(path: &str) -> Option<String> {
    let file = wide_nul(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(file.as_ptr()), None);
        if size == 0 {
            return None;
        }
        // u32 words so the block is aligned for the lookups below.
        let mut block = vec![0u32; (size as usize).div_ceil(4)];
        GetFileVersionInfoW(PCWSTR(file.as_ptr()), None, size, block.as_mut_ptr() as *mut c_void).ok()?;
        let base = block.as_ptr() as *const c_void;

        let translation = wide_nul("\\VarFileInfo\\Translation");
        let mut p: *mut c_void = null_mut();
        let mut n = 0u32;
        if !VerQueryValueW(base, PCWSTR(translation.as_ptr()), &mut p, &mut n).as_bool() || n < 4 {
            return None;
        }
        let lang = *(p as *const u16);
        let codepage = *(p as *const u16).add(1);

        let key = wide_nul(&format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\FileDescription"));
        let mut s: *mut c_void = null_mut();
        let mut sn = 0u32;
        if !VerQueryValueW(base, PCWSTR(key.as_ptr()), &mut s, &mut sn).as_bool() || sn == 0 {
            return None;
        }
        // sn counts UTF-16 units, the string's zero included; read no further than that.
        let units = std::slice::from_raw_parts(s as *const u16, sn as usize);
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_drop_folder_and_last_extension() {
        assert_eq!(file_stem_of("C:\\apps\\tool.exe"), "tool");
        assert_eq!(file_stem_of("C:/apps/a.b.exe"), "a.b");
        assert_eq!(file_stem_of("noext"), "noext");
        assert_eq!(file_stem_of("C:\\apps\\.exe"), "");
    }

    #[test]
    fn app_names_without_a_description_fall_back() {
        assert_eq!(app_name(0, None), "System sounds");
        assert_eq!(app_name(42, None), "App 42");
    }
}
