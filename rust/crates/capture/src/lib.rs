//! Screenshots, window previews and the recording file. Port of electron/capture.ts and main.ts's windowShots.
//! The app keeps Gabay's own windows out of captures (SetWindowDisplayAffinity) before calling these.
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine;
use image::imageops::{self, FilterType};
use image::RgbaImage;
use time::OffsetDateTime;
use windows::core::GUID;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, ROP_CODE, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Pictures, FOLDERID_Videos, KF_FLAG_DEFAULT};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsHungAppWindow, IsIconic, PW_RENDERFULLCONTENT};

pub struct Shot {
    /// The full picture, for the clipboard.
    pub png: Vec<u8>,
    /// A small data URL (160 px wide).
    pub thumb: String,
}
/// One screen (physical pixels), saved to Pictures\Screenshots.
pub fn screenshot(screen: RECT) -> Option<Shot> {
    let img = capture_rect(screen)?;
    shot_in(&known_folder(&FOLDERID_Pictures)?.join("Screenshots"), img)
}
/// A window's picture as a PNG data URL, fitted in 320x200. None for a minimized window or one that can't be read.
pub fn window_thumb(hwnd: isize) -> Option<String> {
    // PrintWindow can block on a window whose app has stopped answering, so it runs on its own thread with a time limit.
    // A thread that is still stuck finishes on its own later; it holds nothing the app needs.
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(print_window(hwnd));
        })
        .ok()?;
    rx.recv_timeout(Duration::from_millis(1500)).ok().flatten()
}

fn shot_in(dir: &Path, img: RgbaImage) -> Option<Shot> {
    let png = encode_png(&img)?;
    let thumb = thumb_of(&img, 160, u32::MAX)?;
    save(dir, &file_name("Gabay", "png", now()), &png)?;
    Some(Shot { png, thumb })
}

fn print_window(hwnd: isize) -> Option<String> {
    let h = HWND(hwnd as *mut c_void);
    // A hung app is not asked for a picture at all.
    if unsafe { IsIconic(h) }.as_bool() || unsafe { IsHungAppWindow(h) }.as_bool() {
        return None;
    }
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.ok()?;
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || ht <= 0 {
        return None;
    }
    let c = Canvas::new(None, w, ht)?;
    if !unsafe { PrintWindow(h, c.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }.as_bool() {
        return None;
    }
    let bgra = c.pixels();
    if is_blank(bgra) {
        return None;
    }
    let img = RgbaImage::from_raw(w as u32, ht as u32, bgra_to_rgba(bgra))?;
    thumb_of(&img, 320, 200)
}

/// A screen rectangle as RGBA. None for an empty or unreadable rectangle.
fn capture_rect(r: RECT) -> Option<RgbaImage> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    let screen = unsafe { GetDC(None) };
    if screen.0.is_null() {
        return None;
    }
    let img = Canvas::new(Some(screen), w, h).and_then(|c| {
        let rop = ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0);
        unsafe { BitBlt(c.dc, 0, 0, w, h, Some(screen), r.left, r.top, rop) }.ok()?;
        RgbaImage::from_raw(w as u32, h as u32, bgra_to_rgba(c.pixels()))
    });
    unsafe { ReleaseDC(None, screen) };
    img
}

/// A 32-bit top-down DIB with a memory DC that selects it. Freed on drop, so every return path releases it.
struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl Canvas {
    /// `screen` is the DC the memory DC is compatible with; None means the current screen.
    fn new(screen: Option<HDC>, w: i32, h: i32) -> Option<Canvas> {
        let dc = unsafe { CreateCompatibleDC(screen) };
        if dc.0.is_null() {
            return None;
        }
        // From here on the Canvas owns the DC, so the early return below still frees it.
        let mut c = Canvas { dc, bmp: HBITMAP(null_mut()), old: HGDIOBJ(null_mut()), bits: null_mut(), w, h };
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = null_mut();
        c.bmp = unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
        c.bits = bits.cast();
        c.old = unsafe { SelectObject(dc, HGDIOBJ(c.bmp.0)) };
        Some(c)
    }

    /// The pixels as BGRA, top row first. Valid until the Canvas is dropped.
    fn pixels(&self) -> &[u8] {
        // The DIB holds w * h 32-bit pixels and lives as long as self (Drop deletes it).
        unsafe { std::slice::from_raw_parts(self.bits, self.w as usize * self.h as usize * 4) }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        if !self.bmp.0.is_null() {
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
        }
        let _ = unsafe { DeleteDC(self.dc) };
    }
}

/// A folder Windows keeps for the user (Pictures, Videos), or None when it won't say.
fn known_folder(id: &GUID) -> Option<PathBuf> {
    let p = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
    let path = unsafe { p.to_string() }.ok().map(PathBuf::from);
    unsafe { CoTaskMemFree(Some(p.0.cast())) };
    path
}

fn now() -> OffsetDateTime {
    OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc())
}

/// "Gabay 2026-03-05 07.08.09.png": the same stamp the old code made, in local time.
fn file_name(prefix: &str, ext: &str, t: OffsetDateTime) -> String {
    format!(
        "{prefix} {:04}-{:02}-{:02} {:02}.{:02}.{:02}.{ext}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Writes a file into `dir`, creating the folder first. None when Windows refuses.
fn save(dir: &Path, name: &str, bytes: &[u8]) -> Option<()> {
    fs::create_dir_all(dir).ok()?;
    fs::write(dir.join(name), bytes).ok()
}

/// BGRA (as Windows gives it) to RGBA, opaque: the capture has no alpha.
fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = bgra.to_vec();
    for px in out.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    out
}

/// True when every pixel has the same colour, as a window that drew nothing does. An empty picture counts as blank.
fn is_blank(bgra: &[u8]) -> bool {
    let Some(first) = bgra.get(..3) else { return true };
    bgra.as_chunks::<4>().0.iter().all(|px| px[..3] == *first)
}

/// The size that fits w x h inside max_w x max_h, keeping the shape. Never enlarges.
fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

fn encode_png(img: &RgbaImage) -> Option<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).ok()?;
    Some(buf.into_inner())
}

/// A PNG data URL of the picture, fitted inside max_w x max_h.
fn thumb_of(img: &RgbaImage, max_w: u32, max_h: u32) -> Option<String> {
    let (w, h) = fit(img.width(), img.height(), max_w, max_h);
    let small = imageops::resize(img, w, h, FilterType::Triangle);
    let png = encode_png(&small)?;
    Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png)))
}

pub mod recording {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static OUT: Mutex<Option<File>> = Mutex::new(None);
    /// A bigger chunk is dropped and the recording goes on, as before.
    const MAX_CHUNK: usize = 64 * 1024 * 1024;

    fn lock() -> MutexGuard<'static, Option<File>> {
        OUT.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens a new file in Videos\Gabay. False when one is already being written.
    pub fn start() -> bool {
        let Some(videos) = known_folder(&FOLDERID_Videos) else { return false };
        start_in(&mut lock(), &videos.join("Gabay"))
    }
    pub fn chunk(data: &[u8]) {
        chunk_in(&mut lock(), data);
    }
    /// Closes the file. False when nothing was recording.
    pub fn stop() -> bool {
        stop_in(&mut lock())
    }
    pub fn is_on() -> bool {
        lock().is_some()
    }

    fn start_in(out: &mut Option<File>, dir: &Path) -> bool {
        if out.is_some() {
            return false;
        }
        let opened = fs::create_dir_all(dir)
            .ok()
            .and_then(|()| File::create(dir.join(file_name("Recording", "webm", now()))).ok());
        match opened {
            Some(f) => {
                *out = Some(f);
                true
            }
            None => false,
        }
    }

    fn accepts(len: usize) -> bool {
        len <= MAX_CHUNK
    }

    fn chunk_in(out: &mut Option<File>, data: &[u8]) {
        if !accepts(data.len()) {
            return;
        }
        let Some(f) = out.as_mut() else { return };
        // Disk full or the folder went away: stop writing and let the file close. Gabay keeps running.
        if f.write_all(data).is_err() {
            *out = None;
        }
    }

    fn stop_in(out: &mut Option<File>) -> bool {
        out.take().is_some()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use time::macros::datetime;

        fn temp(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("gabay-capture-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            d
        }

        #[test]
        fn file_is_written_in_chunks_then_closed() {
            let dir = temp("rec");
            let mut st = None;
            assert!(start_in(&mut st, &dir));
            assert!(!start_in(&mut st, &dir), "a second start while one is open");
            chunk_in(&mut st, b"abc");
            chunk_in(&mut st, b"def");
            assert!(stop_in(&mut st));
            assert!(!stop_in(&mut st), "nothing left to stop");
            let files: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
            assert_eq!(files.len(), 1);
            assert!(files[0].file_name().unwrap().to_string_lossy().starts_with("Recording "));
            assert_eq!(fs::read(&files[0]).unwrap(), b"abcdef");
            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn write_error_stops_the_recording_without_panic() {
            let dir = temp("rec-err");
            let mut st = None;
            assert!(start_in(&mut st, &dir));
            let path = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
            // A read-only handle: the next write fails.
            st = Some(File::open(&path).unwrap());
            chunk_in(&mut st, b"x");
            assert!(st.is_none());
            assert!(!stop_in(&mut st));
            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn chunk_cap_is_64_mb() {
            assert!(accepts(MAX_CHUNK));
            assert!(!accepts(MAX_CHUNK + 1));
        }

        #[test]
        fn names_use_the_same_stamp_as_before() {
            let t = datetime!(2026-03-05 07:08:09 +0);
            assert_eq!(file_name("Recording", "webm", t), "Recording 2026-03-05 07.08.09.webm");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gabay-capture-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn fit_keeps_the_shape_and_never_enlarges() {
        assert_eq!(fit(1920, 1080, 320, 200), (320, 180));
        assert_eq!(fit(100, 50, 320, 200), (100, 50));
        assert_eq!(fit(1920, 1080, 160, u32::MAX), (160, 90));
        assert_eq!(fit(1000, 10, 320, 200), (320, 3));
        assert_eq!(fit(3000, 1, 320, 200), (320, 1));
    }

    #[test]
    fn name_is_prefix_stamp_extension() {
        let t = datetime!(2026-03-05 07:08:09 +0);
        assert_eq!(file_name("Gabay", "png", t), "Gabay 2026-03-05 07.08.09.png");
    }

    #[test]
    fn bgra_becomes_opaque_rgba() {
        assert_eq!(bgra_to_rgba(&[1, 2, 3, 0, 9, 8, 7, 5]), vec![3, 2, 1, 255, 7, 8, 9, 255]);
    }

    #[test]
    fn uniform_pictures_are_blank() {
        assert!(is_blank(&[]));
        assert!(is_blank(&[5, 5, 5, 0, 5, 5, 5, 0]));
        assert!(!is_blank(&[5, 5, 5, 0, 6, 5, 5, 0]));
    }

    #[test]
    fn a_shot_is_saved_as_png_in_the_folder() {
        let dir = temp("shot");
        let img = RgbaImage::from_pixel(40, 20, image::Rgba([10, 20, 30, 255]));
        let shot = shot_in(&dir, img).expect("shot");
        assert!(shot.png.starts_with(&[0x89, b'P', b'N', b'G']));
        assert!(shot.thumb.starts_with("data:image/png;base64,"));
        let files: Vec<_> =
            fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].starts_with("Gabay ") && files[0].ends_with(".png"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_window_has_no_thumb() {
        assert_eq!(window_thumb(0), None);
    }

    /// Captures 16x16 pixels in memory only; prints the size and whether it is blank, never the pixels.
    #[test]
    #[ignore]
    fn live_small_capture_stays_in_memory() {
        let img = capture_rect(RECT { left: 0, top: 0, right: 16, bottom: 16 }).expect("capture");
        println!("capture {}x{} blank={}", img.width(), img.height(), is_blank(img.as_raw()));
    }
}
