//! COM for the request thread, and the small string helpers the audio calls need.
use windows::core::{Result, GUID};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::Foundation::PROPERTYKEY;

/// Starts COM on this thread and stops it again on drop. A thread that already has COM in another mode keeps it.
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Com(hr.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// A UTF-16 string with a terminating zero, for a call that takes PCWSTR.
pub(crate) fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads a zero-terminated UTF-16 string (lossy, like the C# marshaller's read).
///
/// # Safety
/// `p` must point at a zero-terminated UTF-16 string that stays valid for the call.
pub(crate) unsafe fn wide_to_string(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

pub(crate) fn prop_key(fmtid: u128, pid: u32) -> PROPERTYKEY {
    PROPERTYKEY { fmtid: GUID::from_u128(fmtid), pid }
}

/// A string property, or None when the property holds something else.
pub(crate) fn prop_string(ps: &IPropertyStore, key: &PROPERTYKEY) -> Result<Option<String>> {
    let pv: PROPVARIANT = unsafe { ps.GetValue(key)? };
    unsafe {
        let v = &pv.Anonymous.Anonymous;
        if v.vt != VT_LPWSTR {
            return Ok(None);
        }
        Ok(Some(wide_to_string(v.Anonymous.pwszVal.0)))
    }
}

/// A 32-bit unsigned property, or None when the property holds something else.
pub(crate) fn prop_u32(ps: &IPropertyStore, key: &PROPERTYKEY) -> Result<Option<u32>> {
    let pv: PROPVARIANT = unsafe { ps.GetValue(key)? };
    unsafe {
        let v = &pv.Anonymous.Anonymous;
        if v.vt != VT_UI4 {
            return Ok(None);
        }
        Ok(Some(v.Anonymous.ulVal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_nul_ends_with_zero() {
        assert_eq!(wide_nul("ab"), vec![97, 98, 0]);
        assert_eq!(wide_nul(""), vec![0]);
    }
}
