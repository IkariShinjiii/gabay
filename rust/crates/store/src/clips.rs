//! Clipboard history. Port of electron/clipboardHistory.ts plus the helper's ClipOk and clipseq (done here, in process).
//! Unpinned history is memory-only; only pinned text is written to disk. Pictures are kept as PNG, never written.
use crate::{diag, file, js_is_space, js_trim, lock, read_json, utf16_cut, utf16_len, write_json_atomic};
use base64::Engine;
use image::{DynamicImage, ImageFormat, ImageReader, RgbaImage};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::ffi::c_void;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HGDIOBJ};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};

const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;

const MAX_IMAGES: usize = 10;
const MAX_IMAGE_BYTES: usize = 60 * 1024 * 1024; // all pictures together
const MAX_IMAGE_PIXELS: u64 = 40_000_000;
const POLL: Duration = Duration::from_secs(1);
const MAX_UNPINNED: usize = 50;
const MAX_PINNED: usize = 50;
const MAX_CHARS: usize = 10_000;
const PREVIEW_CHARS: usize = 160;
const RESULT_LIMIT: usize = 30;
const PINS_FILE: &str = "clipboard-pinned.json";

/// A picture for the history: its PNG, size, thumbnail and hash, all made before the lock is taken.
#[derive(Clone)]
pub(crate) struct Img {
    png: Vec<u8>,
    width: u32,
    height: u32,
    thumb: String,
    hash: String,
}

#[derive(Clone)]
struct Item {
    id: String,
    text: String,
    pinned: bool,
    image: Option<Img>,
}

/// What one look at the clipboard found.
pub(crate) enum Read {
    /// Another app holds the clipboard: try again next tick.
    Busy,
    /// The copying app asked for the copy to be kept out of history.
    Refused,
    Empty,
    Text(String),
    Image(Img),
}

pub(crate) struct Hist {
    items: Vec<Item>, // newest first
    last_seq: Option<u32>,
    last_seen: Option<String>,
    pins_loaded: bool,
}

/// Shared by the poll thread and the commands. Lock order: IO, then STATE.
static STATE: Mutex<Hist> = Mutex::new(Hist::new());
/// Held for a whole poll and for each write, so a copy we make is never read back as a new one.
static IO: Mutex<()> = Mutex::new(());
static STARTED: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

impl Hist {
    const fn new() -> Hist {
        Hist { items: Vec::new(), last_seq: None, last_seen: None, pins_loaded: false }
    }

    /// Records one look at the clipboard. A busy clipboard leaves the sequence unseen, so the next tick asks again.
    fn apply(&mut self, seq: u32, read: Read) {
        match read {
            Read::Busy => return,
            Read::Refused | Read::Empty => {}
            Read::Text(t) => self.record_text(t),
            Read::Image(img) => self.add_image(img),
        }
        self.last_seq = Some(seq);
    }

    fn record_text(&mut self, text: String) {
        if self.last_seen.as_deref() == Some(text.as_str()) {
            return;
        }
        self.last_seen = Some(text.clone());
        if js_trim(&text).is_empty() || utf16_len(&text) > MAX_CHARS {
            return;
        }
        // copying something again moves it to the top without a duplicate
        let entry = match self.items.iter().position(|i| i.image.is_none() && i.text == text) {
            Some(at) => self.items.remove(at),
            None => Item { id: new_id(), text, pinned: false, image: None },
        };
        self.items.insert(0, entry);
        let mut unpinned = 0;
        self.items.retain(|i| {
            if i.pinned {
                return true;
            }
            unpinned += 1;
            unpinned <= MAX_UNPINNED
        });
    }

    fn add_image(&mut self, img: Img) {
        let entry = match self.items.iter().position(|i| i.image.as_ref().is_some_and(|x| x.hash == img.hash)) {
            Some(at) => self.items.remove(at),
            None => Item { id: new_id(), text: String::new(), pinned: false, image: Some(img) },
        };
        self.items.insert(0, entry);
        let sizes: Vec<Option<usize>> = self.items.iter().map(|i| i.image.as_ref().map(|x| x.png.len())).collect();
        let keep = image_keep(&sizes);
        let mut at = 0;
        self.items.retain(|_| {
            let k = keep.get(at).copied().unwrap_or(true);
            at += 1;
            k
        });
    }

    /// The new pinned state, or None when the item is missing, is a picture, or the pins are full.
    fn toggle_pin(&mut self, id: &str) -> Option<bool> {
        let pinned_now = self.items.iter().filter(|i| i.pinned).count();
        let item = self.items.iter_mut().find(|i| i.id == id)?;
        if item.image.is_some() || (!item.pinned && pinned_now >= MAX_PINNED) {
            return None;
        }
        item.pinned = !item.pinned;
        Some(item.pinned)
    }

    fn bump(&mut self, id: &str) {
        if let Some(at) = self.items.iter().position(|i| i.id == id) {
            let item = self.items.remove(at);
            self.items.insert(0, item);
        }
    }

    /// The pinned rows from disk, read once. Loaded before any save, so a save can't overwrite them unseen.
    fn ensure_pins(&mut self, path: &Path) {
        if !self.pins_loaded {
            self.pins_loaded = true;
            self.items.extend(load_pins(path));
        }
    }

    fn pins_json(&self) -> Value {
        Value::Array(
            self.items
                .iter()
                .filter(|i| i.pinned && i.image.is_none())
                .map(|i| json!({ "id": i.id, "text": i.text }))
                .collect(),
        )
    }

    /// Pinned first, then newest. Optional case-insensitive substring filter.
    fn list(&self, query: &str) -> Value {
        let q = utf16_cut(&js_trim(query).to_lowercase(), 100).to_string();
        let ordered = self.items.iter().filter(|i| i.pinned).chain(self.items.iter().filter(|i| !i.pinned));
        let rows: Vec<Value> = ordered
            .filter(|i| {
                q.is_empty()
                    || match &i.image {
                        None => i.text.to_lowercase().contains(q.as_str()),
                        Some(_) => "image".contains(q.as_str()),
                    }
            })
            .take(RESULT_LIMIT)
            .map(|i| match &i.image {
                Some(img) => json!({
                    "id": i.id,
                    "preview": format!("Image \u{b7} {}\u{d7}{}", img.width, img.height),
                    "pinned": false,
                    "image": img.thumb,
                }),
                None => json!({ "id": i.id, "preview": preview(&i.text), "pinned": i.pinned }),
            })
            .collect();
        Value::Array(rows)
    }
}

/// Which pictures to keep, newest first: at most MAX_IMAGES, and at most MAX_IMAGE_BYTES in all. Text rows are always kept.
fn image_keep(sizes: &[Option<usize>]) -> Vec<bool> {
    let (mut count, mut bytes) = (0usize, 0usize);
    sizes
        .iter()
        .map(|s| match s {
            None => true,
            Some(len) => {
                count += 1;
                bytes += *len;
                count <= MAX_IMAGES && bytes <= MAX_IMAGE_BYTES
            }
        })
        .collect()
}

/// Single line, trimmed, cut to 160 units: the page never gets the full text.
fn preview(t: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in t.chars() {
        if js_is_space(c) {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.push(c);
    }
    utf16_cut(&out, PREVIEW_CHARS).to_string()
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Pinned rows: text up to 10,000 units, at most 50. Rows of the wrong shape are skipped one by one.
fn load_pins(path: &Path) -> Vec<Item> {
    let Some(Value::Array(rows)) = read_json(path) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|r| {
            let o = r.as_object()?;
            let id = o.get("id")?.as_str()?;
            let text = o.get("text")?.as_str()?;
            (utf16_len(text) <= MAX_CHARS).then(|| Item { id: id.to_string(), text: text.to_string(), pinned: true, image: None })
        })
        .take(MAX_PINNED)
        .collect()
}

/// Starts watching for copies (a thread). Loads pinned clips; what is on the clipboard at start is not a new copy.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    {
        let mut h = lock(&STATE);
        h.ensure_pins(&file(PINS_FILE));
        h.last_seq = Some(seq_number());
    }
    STOP.store(false, Ordering::SeqCst);
    std::thread::spawn(|| {
        while !STOP.load(Ordering::SeqCst) {
            std::thread::sleep(POLL);
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            poll();
        }
        STARTED.store(false, Ordering::SeqCst);
    });
}

pub fn stop() {
    STOP.store(true, Ordering::SeqCst);
}

/// One poll: a sequence number that changed means a copy happened. Read it, unless it is the one we just wrote.
fn poll() {
    let _io = lock(&IO);
    tick(&STATE, seq_number(), read_clipboard);
}

fn tick(state: &Mutex<Hist>, seq: u32, read: impl FnOnce() -> Read) {
    if lock(state).last_seq == Some(seq) {
        return;
    }
    let found = read();
    lock(state).apply(seq, found);
}

/// ClipItem[]: pinned first, then newest.
pub fn list(query: &str) -> Value {
    lock(&STATE).list(query)
}

pub fn copy_back(id: &str) -> bool {
    let _io = lock(&IO);
    let Some(item) = lock(&STATE).items.iter().find(|i| i.id == id).cloned() else {
        return false;
    };
    let wrote = match &item.image {
        Some(img) => write_png_now(&img.png),
        None => write_text_now(&item.text),
    };
    if !wrote {
        return false;
    }
    // our own copy: its sequence number is seen, and the text is not a new copy
    let seq = seq_number();
    let mut h = lock(&STATE);
    h.last_seq = Some(seq);
    if item.image.is_none() {
        h.last_seen = Some(item.text.clone());
    }
    h.bump(id);
    true
}

/// The new pinned state.
pub fn toggle_pin(id: &str) -> bool {
    let mut h = lock(&STATE);
    h.ensure_pins(&file(PINS_FILE));
    let Some(pinned) = h.toggle_pin(id) else {
        return false;
    };
    if let Err(e) = write_json_atomic(&file(PINS_FILE), &h.pins_json()) {
        diag::log_error("clipboard pin save", &format!("{:?}", e.kind()));
    }
    pinned
}

pub fn clear() {
    lock(&STATE).items.retain(|i| i.pinned);
}

pub fn write_text(text: &str) -> bool {
    let _io = lock(&IO);
    write_text_now(text)
}

/// Puts a PNG on the clipboard as an image (PNG format and CF_DIB, so every program can paste it).
pub fn write_image(png: &[u8]) -> bool {
    let _io = lock(&IO);
    write_png_now(png)
}

fn write_text_now(text: &str) -> bool {
    write_clipboard(&[(CF_UNICODETEXT, utf16_bytes(text))])
}

fn write_png_now(png: &[u8]) -> bool {
    image_formats(png).is_some_and(|items| write_clipboard(&items))
}

fn utf16_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect()
}

/// The PNG and a 32-bit CF_DIB of the same picture. Decoded here, so a PNG that won't decode is never written.
fn image_formats(png: &[u8]) -> Option<Vec<(u32, Vec<u8>)>> {
    let img = image::load_from_memory_with_format(png, ImageFormat::Png).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    if !within_pixels(w, h) {
        return None;
    }
    Some(vec![(CF_DIB, dib(w, h, img.as_raw())), (png_format(), png.to_vec())])
}

/// A bottom-up 32-bit BGRA DIB, alpha forced opaque.
fn dib(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(40 + rgba.len());
    out.extend(40u32.to_le_bytes());
    out.extend((w as i32).to_le_bytes());
    out.extend((h as i32).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend([0u8; 20]); // BI_RGB, image size, resolution, colours: all zero
    out.extend(((w as usize * h as usize * 4) as u32).to_le_bytes());
    let row = w as usize * 4;
    for line in rgba.chunks_exact(row).rev() {
        for px in line.as_chunks::<4>().0 {
            out.extend([px[2], px[1], px[0], 255]);
        }
    }
    out
}

/// Pixel count within the history limit, and not empty.
fn within_pixels(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_IMAGE_PIXELS
}

/// A picture for the history. None when it is too big, not a PNG, or empty.
fn prepare(png: Vec<u8>) -> Option<Img> {
    if png.len() > MAX_IMAGE_BYTES {
        return None;
    }
    // the header is read before any decoding, so a huge picture is refused cheaply
    let (width, height) = ImageReader::with_format(Cursor::new(&png), ImageFormat::Png).into_dimensions().ok()?;
    if !within_pixels(width, height) {
        return None;
    }
    let decoded = image::load_from_memory_with_format(&png, ImageFormat::Png).ok()?;
    let thumb = thumbnail(&decoded)?;
    let hash = format!("{:x}", Sha1::digest(&png));
    Some(Img { png, width, height, thumb, hash })
}

/// A PNG data URL, 160 px wide at most (the page only shows small previews).
fn thumbnail(img: &DynamicImage) -> Option<String> {
    let (w, h) = (img.width(), img.height());
    let tw = w.min(160);
    let th = ((f64::from(h) * f64::from(tw) / f64::from(w)).round() as u32).max(1);
    let small = img.resize_exact(tw, th, image::imageops::FilterType::Triangle);
    Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(encode_png(&small)?)))
}

fn encode_png(img: &DynamicImage) -> Option<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).ok()?;
    Some(buf.into_inner())
}

/// Reads the clipboard once. The copying app's privacy flags are checked before any data is read.
fn read_clipboard() -> Read {
    match read_raw() {
        Raw::Busy => Read::Busy,
        Raw::Refused => Read::Refused,
        Raw::Text(t) => Read::Text(t),
        Raw::Png(bytes) => prepare(bytes).map_or(Read::Empty, Read::Image),
        Raw::Bitmap(w, h, px) => RgbaImage::from_raw(w, h, px)
            .and_then(|img| encode_png(&DynamicImage::ImageRgba8(img)))
            .and_then(prepare)
            .map_or(Read::Empty, Read::Image),
        Raw::Nothing => Read::Empty,
    }
}

/// What the clipboard held, copied out while it was open. Nothing is encoded while it is open.
enum Raw {
    Busy,
    Refused,
    Text(String),
    Png(Vec<u8>),
    Bitmap(u32, u32, Vec<u8>),
    Nothing,
}

fn read_raw() -> Raw {
    let Some(_open) = Open::new() else {
        return Raw::Busy;
    };
    if !keepable() {
        return Raw::Refused;
    }
    // SAFETY: the clipboard is open for this scope.
    let text = unsafe { read_text() };
    if !text.is_empty() {
        return Raw::Text(text);
    }
    // SAFETY: as above.
    unsafe {
        if IsClipboardFormatAvailable(png_format()).is_ok() {
            return read_png().map_or(Raw::Nothing, Raw::Png);
        }
        if IsClipboardFormatAvailable(CF_BITMAP).is_ok() {
            return read_bitmap().map_or(Raw::Nothing, |(w, h, px)| Raw::Bitmap(w, h, px));
        }
    }
    Raw::Nothing
}

/// The clipboard, open for reading. Closed on drop.
struct Open;

impl Open {
    fn new() -> Option<Open> {
        for attempt in 0..5 {
            // SAFETY: no owner window: this only reads.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Open);
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: this instance opened the clipboard.
        let _ = unsafe { CloseClipboard() };
    }
}

/// Password managers set ExcludeClipboardContentFromMonitorProcessing; private windows set CanIncludeInClipboardHistory = 0.
/// Fails closed: a flag that can't be read counts as "do not keep".
fn keepable() -> bool {
    // SAFETY: called with the clipboard open.
    unsafe {
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if IsClipboardFormatAvailable(exclude).is_ok() {
            return false;
        }
        let can_include = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if IsClipboardFormatAvailable(can_include).is_err() {
            return true;
        }
        matches!(dword_flag(can_include), Some(v) if v != 0)
    }
}

/// The DWORD an app stored under a clipboard format, or None when it can't be read.
unsafe fn dword_flag(format: u32) -> Option<u32> {
    let h = GetClipboardData(format).ok()?;
    let g = HGLOBAL(h.0);
    if GlobalSize(g) < 4 {
        return None;
    }
    let p = GlobalLock(g) as *const u32;
    if p.is_null() {
        return None;
    }
    let v = p.read_unaligned();
    let _ = GlobalUnlock(g);
    Some(v)
}

fn png_format() -> u32 {
    // SAFETY: a plain registration with a constant name.
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// The text, cut at MAX_CHARS + 1 units: enough to know it is too long, and never more is copied.
unsafe fn read_text() -> String {
    let Ok(h) = GetClipboardData(CF_UNICODETEXT) else {
        return String::new();
    };
    let g = HGLOBAL(h.0);
    let p = GlobalLock(g) as *const u16;
    if p.is_null() {
        return String::new();
    }
    let units = (GlobalSize(g) / 2).min(MAX_CHARS + 1);
    let text = {
        let slice = std::slice::from_raw_parts(p, units);
        let end = slice.iter().position(|&u| u == 0).unwrap_or(units);
        String::from_utf16_lossy(&slice[..end])
    };
    let _ = GlobalUnlock(g);
    text
}

/// The registered PNG bytes, unless they are too big to keep.
unsafe fn read_png() -> Option<Vec<u8>> {
    let h = GetClipboardData(png_format()).ok()?;
    let g = HGLOBAL(h.0);
    let size = GlobalSize(g);
    if size == 0 || size > MAX_IMAGE_BYTES {
        return None;
    }
    let p = GlobalLock(g) as *const u8;
    if p.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(p, size).to_vec();
    let _ = GlobalUnlock(g);
    Some(bytes)
}

/// CF_BITMAP as 8-bit RGBA, top row first. Windows makes the bitmap from a DIB when the copier gave only that.
/// The bitmap belongs to the clipboard, so it is not deleted.
unsafe fn read_bitmap() -> Option<(u32, u32, Vec<u8>)> {
    let h = GetClipboardData(CF_BITMAP).ok()?;
    let mut info = BITMAP::default();
    let size = std::mem::size_of::<BITMAP>() as i32;
    if GetObjectW(HGDIOBJ(h.0), size, Some(&mut info as *mut BITMAP as *mut c_void)) == 0 {
        return None;
    }
    let (w, h_px) = (info.bmWidth, info.bmHeight);
    if w <= 0 || h_px <= 0 || i64::from(w) * i64::from(h_px) > MAX_IMAGE_PIXELS as i64 {
        return None;
    }
    let (w, h_px) = (w as u32, h_px as u32);
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h_px as i32), // negative: top row first
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; w as usize * h_px as usize * 4];
    let hdc = GetDC(None);
    let lines = GetDIBits(hdc, HBITMAP(h.0), 0, h_px, Some(px.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
    ReleaseDC(None, hdc);
    if lines != h_px as i32 {
        return None;
    }
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2); // BGRA to RGBA
        p[3] = 255;
    }
    Some((w, h_px, px))
}

fn seq_number() -> u32 {
    // SAFETY: no arguments and no handles.
    unsafe { GetClipboardSequenceNumber() }
}

/// Writes formats in one go. A temporary message-only window owns the clipboard while it is open: with no owner,
/// SetClipboardData fails.
fn write_clipboard(items: &[(u32, Vec<u8>)]) -> bool {
    // SAFETY: a STATIC window under HWND_MESSAGE, destroyed below.
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
    }) else {
        return false;
    };
    let ok = write_with_owner(hwnd, items);
    // SAFETY: the window was created above and is not used again.
    let _ = unsafe { DestroyWindow(hwnd) };
    ok
}

fn write_with_owner(hwnd: HWND, items: &[(u32, Vec<u8>)]) -> bool {
    let mut opened = false;
    for attempt in 0..5 {
        // SAFETY: the owner is our own window.
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            opened = true;
            break;
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if !opened {
        return false;
    }
    // SAFETY: the clipboard is open here and closed below.
    let ok = unsafe { EmptyClipboard().is_ok() } && items.iter().all(|(fmt, bytes)| unsafe { put(*fmt, bytes) });
    // SAFETY: closes what was opened above.
    let _ = unsafe { CloseClipboard() };
    ok
}

/// Copies bytes into a movable block and gives it to the clipboard. The block is freed only if the clipboard refuses it.
unsafe fn put(format: u32, bytes: &[u8]) -> bool {
    let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else {
        return false;
    };
    let p = GlobalLock(g) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(g));
        return false;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    let _ = GlobalUnlock(g);
    if SetClipboardData(format, Some(HANDLE(g.0))).is_ok() {
        return true;
    }
    let _ = GlobalFree(Some(g));
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Read {
        Read::Text(t.to_string())
    }

    /// A small real PNG, made in memory: the picture's colour is `seed`.
    fn picture(seed: u8) -> Img {
        let mut img = RgbaImage::new(2, 3);
        for px in img.pixels_mut() {
            *px = image::Rgba([seed, 0, 0, 255]);
        }
        let png = encode_png(&DynamicImage::ImageRgba8(img)).expect("png");
        prepare(png).expect("prepared")
    }

    fn texts(h: &Hist) -> Vec<String> {
        h.items.iter().filter(|i| i.image.is_none()).map(|i| i.text.clone()).collect()
    }

    #[test]
    fn a_copy_is_recorded_once_and_its_sequence_is_not_read_again() {
        let state = Mutex::new(Hist::new());
        tick(&state, 1, || text("hello"));
        tick(&state, 1, || panic!("sequence already seen"));
        assert_eq!(texts(&lock(&state)), vec!["hello".to_string()]);
    }

    #[test]
    fn a_busy_clipboard_is_asked_again_on_the_next_tick() {
        let state = Mutex::new(Hist::new());
        tick(&state, 5, || Read::Busy);
        assert_eq!(lock(&state).last_seq, None);
        tick(&state, 5, || text("later"));
        assert_eq!(texts(&lock(&state)), vec!["later".to_string()]);
    }

    #[test]
    fn a_refused_copy_is_never_kept_and_not_retried() {
        let state = Mutex::new(Hist::new());
        tick(&state, 2, || Read::Refused);
        assert!(texts(&lock(&state)).is_empty());
        assert_eq!(lock(&state).last_seq, Some(2));
        tick(&state, 2, || panic!("refused sequence read again"));
    }

    #[test]
    fn blank_and_too_long_text_is_not_kept() {
        let mut h = Hist::new();
        h.apply(1, text(" \n\t \u{3000}"));
        h.apply(2, text(&"a".repeat(MAX_CHARS + 1)));
        assert!(texts(&h).is_empty());
        h.apply(3, text(&"a".repeat(MAX_CHARS)));
        assert_eq!(texts(&h).len(), 1);
    }

    #[test]
    fn text_is_kept_once_and_moves_to_the_top() {
        let mut h = Hist::new();
        h.apply(1, text("a"));
        h.apply(2, text("a"));
        assert_eq!(texts(&h), vec!["a"]);
        h.apply(3, text("b"));
        h.apply(4, text("a"));
        assert_eq!(texts(&h), vec!["a", "b"]);
    }

    #[test]
    fn copying_the_last_text_again_is_ignored_while_it_is_the_last_seen() {
        let mut h = Hist::new();
        h.apply(1, text("x"));
        h.apply(2, text("y"));
        h.apply(3, text("y"));
        assert_eq!(texts(&h), vec!["y", "x"]);
    }

    #[test]
    fn unpinned_history_keeps_the_newest_50_and_pins_are_never_dropped() {
        let mut h = Hist::new();
        h.apply(1, text("pinned one"));
        h.items[0].pinned = true;
        for i in 0..60 {
            h.apply(i + 2, text(&format!("item {i}")));
        }
        let unpinned: Vec<String> = h.items.iter().filter(|i| !i.pinned).map(|i| i.text.clone()).collect();
        assert_eq!(unpinned.len(), MAX_UNPINNED);
        assert_eq!(unpinned[0], "item 59");
        assert!(h.items.iter().any(|i| i.pinned && i.text == "pinned one"));
    }

    #[test]
    fn copy_back_moves_an_item_to_the_top() {
        let mut h = Hist::new();
        h.apply(1, text("first"));
        h.apply(2, text("second"));
        let id = h.items[1].id.clone();
        h.bump(&id);
        assert_eq!(texts(&h), vec!["first", "second"]);
    }

    #[test]
    fn list_puts_pins_first_filters_and_previews() {
        let mut h = Hist::new();
        h.apply(1, text("Alpha   beta\n\tgamma"));
        h.apply(2, text("delta"));
        h.items[1].pinned = true;
        let rows = h.list("");
        assert_eq!(rows[0]["pinned"], true);
        assert_eq!(rows[0]["preview"], "Alpha beta gamma");
        assert_eq!(rows[1]["preview"], "delta");
        assert_eq!(h.list("ALPHA").as_array().map(Vec::len), Some(1));
        assert_eq!(h.list("  zzz ").as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn preview_is_cut_to_160_units() {
        let p = preview(&"\u{1F600}".repeat(100));
        assert_eq!(utf16_len(&p), 160);
    }

    #[test]
    fn a_picture_is_kept_once_per_hash_and_listed_with_its_size() {
        let mut h = Hist::new();
        h.apply(1, Read::Image(picture(9)));
        h.apply(2, Read::Image(picture(9)));
        h.apply(3, Read::Image(picture(7)));
        assert_eq!(h.items.iter().filter(|i| i.image.is_some()).count(), 2);
        let rows = h.list("");
        assert_eq!(rows[0]["preview"], "Image \u{b7} 2\u{d7}3");
        assert!(rows[0]["image"].as_str().is_some_and(|s| s.starts_with("data:image/png;base64,")));
        assert_eq!(h.list("ima").as_array().map(Vec::len), Some(2));
        assert_eq!(h.list("img").as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn picture_caps_are_by_count_and_by_total_bytes() {
        let eleven: Vec<Option<usize>> = (0..11).map(|_| Some(1)).collect();
        let keep = image_keep(&eleven);
        assert_eq!(keep.iter().filter(|k| **k).count(), MAX_IMAGES);
        assert!(!keep[10]);
        let mb = 1024 * 1024;
        assert_eq!(image_keep(&[Some(30 * mb), Some(30 * mb), Some(mb)]), vec![true, true, false]);
        assert_eq!(image_keep(&[None, Some(mb)]), vec![true, true]);
    }

    #[test]
    fn picture_pixel_limit() {
        assert!(!within_pixels(0, 5));
        assert!(within_pixels(10_000, 4_000));
        assert!(!within_pixels(10_000, 4_001));
    }

    #[test]
    fn pins_load_skips_bad_rows_and_stops_at_50() {
        let dir = std::env::temp_dir().join(format!("gabay-store-pins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PINS_FILE);
        let long = "a".repeat(MAX_CHARS + 1);
        let raw = format!(r#"[null, 3, {{"id":"a"}}, {{"id":"b","text":"{long}"}}, {{"id":"c","text":"keep"}}]"#);
        std::fs::write(&path, raw).expect("write");
        let items = load_pins(&path);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "keep");
        let many: Vec<String> = (0..60).map(|i| format!(r#"{{"id":"{i}","text":"t"}}"#)).collect();
        std::fs::write(&path, format!("[{}]", many.join(","))).expect("write");
        assert_eq!(load_pins(&path).len(), MAX_PINNED);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_text_pins_are_saved_and_pin_limit_holds() {
        let mut h = Hist::new();
        h.apply(1, Read::Image(picture(1)));
        h.apply(2, text("one"));
        let (text_id, picture_id) = (h.items[0].id.clone(), h.items[1].id.clone());
        assert_eq!(h.toggle_pin(&text_id), Some(true));
        assert_eq!(h.toggle_pin(&picture_id), None, "pictures can't be pinned");
        let saved = h.pins_json();
        assert_eq!(saved.as_array().map(Vec::len), Some(1));
        assert_eq!(saved[0]["text"], "one");
        for i in 0..MAX_PINNED {
            h.apply(10 + i as u32, text(&format!("p{i}")));
        }
        let ids: Vec<String> = h.items.iter().filter(|i| !i.pinned && i.image.is_none()).map(|i| i.id.clone()).collect();
        for id in ids.iter().take(MAX_PINNED - 1) {
            assert_eq!(h.toggle_pin(id), Some(true));
        }
        assert_eq!(h.toggle_pin(&ids[MAX_PINNED - 1]), None, "the pins are full");
    }

    #[test]
    fn dib_is_bottom_up_bgra_and_opaque() {
        let rgba = vec![1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0];
        let out = dib(2, 2, &rgba);
        assert_eq!(out.len(), 40 + 16);
        assert_eq!(&out[40..48], &[9, 8, 7, 255, 12, 11, 10, 255], "bottom row first");
        assert_eq!(&out[48..56], &[3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn text_is_written_as_utf16_with_a_terminator() {
        assert_eq!(utf16_bytes("A\u{1F600}"), vec![0x41, 0, 0x3D, 0xD8, 0x00, 0xDE, 0, 0]);
    }
}
