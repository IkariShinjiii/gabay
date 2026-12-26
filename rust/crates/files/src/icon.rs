//! Port of ShellIcon in electron/nativeSource.ts: the shell's picture for a path, as PNG bytes.
use std::ffi::c_void;
use std::io::Cursor;

use image::{imageops::FilterType, DynamicImage, ImageFormat, RgbaImage};
use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, GetObjectW, DIBSECTION, HBITMAP, HGDIOBJ};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF};

use crate::Com;

const SIIGBF_BIGGERSIZEOK: i32 = 0x1;
const SIIGBF_ICONONLY: i32 = 0x4;

/// Runs on its own thread: the shell wants a single-threaded apartment.
pub(crate) fn render(path: &str, px: i32) -> Option<Vec<u8>> {
    let _com = Com::new();
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let hbm = factory
            .GetImage(SIZE { cx: px, cy: px }, SIIGBF(SIIGBF_BIGGERSIZEOK | SIIGBF_ICONONLY))
            .ok()?;
        let png = png_of(hbm, px);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        png
    }
}

/// Reads the 32-bit pixels of a DIB section and encodes them; `hbm` stays owned by the caller.
unsafe fn png_of(hbm: HBITMAP, px: i32) -> Option<Vec<u8>> {
    let mut ds = DIBSECTION::default();
    let size = std::mem::size_of::<DIBSECTION>() as i32;
    if GetObjectW(HGDIOBJ(hbm.0), size, Some(&mut ds as *mut DIBSECTION as *mut c_void)) == 0 {
        return None;
    }
    let (w, h, stride) = (ds.dsBm.bmWidth, ds.dsBm.bmHeight, ds.dsBm.bmWidthBytes);
    if ds.dsBm.bmBits.is_null() || ds.dsBm.bmBitsPixel != 32 || w <= 0 || h <= 0 || w > 512 || h > 512 {
        return None;
    }
    let bottom_up = ds.dsBmih.biHeight > 0;
    let raw = std::slice::from_raw_parts(ds.dsBm.bmBits as *const u8, (stride * h) as usize);

    // Old icons carry no alpha at all: then every pixel is solid.
    let any_alpha = raw.iter().skip(3).step_by(4).any(|&a| a != 0);
    let (w, h, stride) = (w as usize, h as usize, stride as usize);
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_row = if bottom_up { h - 1 - y } else { y } * stride;
        for x in 0..w {
            let s = src_row + x * 4;
            let d = (y * w + x) * 4;
            let a = if any_alpha { raw[s + 3] } else { 255 };
            // The shell hands premultiplied BGR; PNG wants straight RGB.
            for c in 0..3 {
                out[d + c] = if a == 0 { 0 } else { (raw[s + 2 - c] as u32 * 255 / a as u32).min(255) as u8 };
            }
            out[d + 3] = a;
        }
    }
    let mut img = RgbaImage::from_raw(w as u32, h as u32, out)?;
    if w > px as usize || h > px as usize {
        // Up to 256 px can come back; keep what goes over IPC small.
        img = image::imageops::resize(&img, px as u32, px as u32, FilterType::CatmullRom);
    }
    let mut png = Vec::new();
    DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut png), ImageFormat::Png).ok()?;
    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS};

    #[test]
    fn red_stays_red() {
        let bmi_header = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: 1,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let info = BITMAPINFO { bmiHeader: bmi_header, ..Default::default() };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: a 1x1 32-bit bitmap: four bytes at `bits`, freed below.
        let png = unsafe {
            let hbm = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            std::ptr::copy_nonoverlapping([0u8, 64, 128, 128].as_ptr(), bits as *mut u8, 4); // premultiplied B, G, R, A
            let png = png_of(hbm, 48);
            let _ = DeleteObject(HGDIOBJ(hbm.0));
            png.unwrap()
        };
        assert_eq!(image::load_from_memory(&png).unwrap().to_rgba8().get_pixel(0, 0).0, [255, 127, 0, 128]);
    }
}
