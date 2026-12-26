//! The displays, in physical pixels, and the few facts Gabay needs about each.
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, MONITORINFOF_PRIMARY};
use windows_core::BOOL;

#[derive(Clone, PartialEq, Debug)]
pub struct Screen {
    /// From the display's device name, so it stays the same between runs (and fits a JavaScript number).
    pub id: i64,
    pub rect: RECT,
    pub scale: f64,
    pub primary: bool,
    pub internal: bool,
}

impl Screen {
    pub fn width(&self) -> i32 {
        self.rect.right - self.rect.left
    }
    pub fn height(&self) -> i32 {
        self.rect.bottom - self.rect.top
    }
    pub fn px(&self, dip: i32) -> i32 {
        (f64::from(dip) * self.scale).round() as i32
    }
    pub fn holds(&self, x: i32, y: i32) -> bool {
        x >= self.rect.left && x < self.rect.right && y >= self.rect.top && y < self.rect.bottom
    }
    /// Top-centre, at the display's true top edge (not the usable area), wherever the taskbar sits.
    pub fn top_centre(&self, w: i32, h: i32) -> RECT {
        let (w, h) = (self.px(w), self.px(h));
        let left = self.rect.left + (self.width() - w) / 2;
        RECT { left, top: self.rect.top, right: left + w, bottom: self.rect.top + h }
    }
}

pub fn all() -> Vec<Screen> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let out = &mut *(out.0 as *mut Vec<HMONITOR>);
        out.push(m);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut handles as *mut _ as isize));
    }
    let internal = internal_names();
    let mut out: Vec<Screen> = handles
        .into_iter()
        .filter_map(|m| {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if !unsafe { GetMonitorInfoW(m, &mut mi.monitorInfo) }.as_bool() {
                return None;
            }
            let (mut dx, mut dy) = (96, 96);
            let _ = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            let name = wide(&mi.szDevice);
            let hash = Sha1::digest(name.as_bytes());
            Some(Screen {
                id: i64::from(u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]])),
                rect: mi.monitorInfo.rcMonitor,
                scale: f64::from(dx) / 96.0,
                primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                internal: internal.contains(&name),
            })
        })
        .collect();
    out.sort_by_key(|s| !s.primary);
    out
}

fn wide(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

/// Device names of a laptop's own screen.
fn internal_names() -> HashSet<String> {
    let mut found = HashSet::new();
    let (mut np, mut nm) = (0, 0);
    unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return found;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return found;
        }
        for p in paths.iter().take(np as usize) {
            let tech = p.targetInfo.outputTechnology;
            if tech != DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                && tech != DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                && tech != DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
            {
                continue;
            }
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            name.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            name.header.adapterId = p.sourceInfo.adapterId;
            name.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut name.header) == 0 {
                found.insert(wide(&name.viewGdiDeviceName));
            }
        }
    }
    found
}

pub fn cursor() -> Option<POINT> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|()| p)
}

/// The display the notch belongs on: under the pointer when following the mouse, else the chosen one, else the main one.
pub fn target(all: &[Screen], chosen: Option<i64>, follow: bool) -> Option<Screen> {
    let under = || cursor().and_then(|p| all.iter().find(|s| s.holds(p.x, p.y)));
    let picked = if follow { under() } else { all.iter().find(|s| Some(s.id) == chosen) };
    picked.or_else(|| all.iter().find(|s| s.primary)).or(all.first()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn screen(id: i64, left: i32, scale: f64, primary: bool) -> Screen {
        Screen { id, rect: RECT { left, top: 0, right: left + 1920, bottom: 1080 }, scale, primary, internal: false }
    }
    #[test]
    fn placed_at_the_top_centre_in_physical_pixels() {
        let r = screen(1, 1920, 1.25, false).top_centre(560, 700);
        assert_eq!((r.left, r.top, r.right - r.left, r.bottom - r.top), (1920 + (1920 - 700) / 2, 0, 700, 875));
    }
    #[test]
    fn a_missing_display_falls_back_to_the_main_one() {
        let all = [screen(1, 0, 1.0, true), screen(2, 1920, 1.0, false)];
        assert_eq!(target(&all, Some(2), false).unwrap().id, 2);
        assert_eq!(target(&all, Some(9), false).unwrap().id, 1);
        assert!(target(&[], None, false).is_none());
    }
    #[test]
    fn edges_belong_to_one_display() {
        assert!(!screen(1, 0, 1.0, true).holds(1920, 5) && screen(2, 1920, 1.0, false).holds(1920, 5));
    }
}
