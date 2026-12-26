//! Gabay's own data on this PC: settings, to-dos, notes, clipboard history and the short error log.
//! Same files and JSON as the Electron version, in the same folder, so nothing has to be converted.
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

pub mod clips;
pub mod diag;
pub mod notes;
pub mod settings;
pub mod todos;

static DIR: OnceLock<PathBuf> = OnceLock::new();
/// The data folder. Called once, before anything else here.
pub fn init(dir: PathBuf) {
    let _ = DIR.set(dir);
}
pub(crate) fn file(name: &str) -> PathBuf {
    DIR.get().expect("store::init first").join(name)
}

/// Writes JSON through a temp file and a rename, so a crash never leaves a half-written file. Saves run one at a time.
/// An existing file that does not parse, or has the other top-level shape, is copied to `.json.broken` first.
pub fn write_json_atomic(path: &Path, data: &Value) -> std::io::Result<()> {
    static ONE: Mutex<()> = Mutex::new(());
    let _held = lock(&ONE);
    match std::fs::read(path) {
        Ok(bytes) => {
            let kept = parse_json(&bytes).is_some_and(|old| old.is_array() == data.is_array());
            if !kept {
                std::fs::copy(path, path.with_extension("json.broken"))?;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(data)?)?;
    std::fs::rename(tmp, path)
}

/// Reads a store file. None when it is missing, unreadable or not JSON. Never writes.
pub(crate) fn read_json(path: &Path) -> Option<Value> {
    parse_json(&std::fs::read(path).ok()?)
}

/// JS JSON.parse accepts lone surrogate escapes (a cut emoji saved by the old app); serde_json rejects them.
/// Each lone one becomes U+FFFD, so the rest of the file still loads.
fn parse_json(bytes: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(bytes);
    serde_json::from_str(&fix_lone_surrogates(&text)).ok()
}

fn fix_lone_surrogates(src: &str) -> String {
    let b = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut last = 0; // bytes before this index are already copied
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            i += 1;
            continue;
        }
        // \uXXXX is 6 ASCII bytes; every cut is at an ASCII byte, so the output stays UTF-8
        let Some(u) = b.get(i + 1..i + 6).and_then(hex4) else {
            i += 2; // any other escape, e.g. \\ or \"
            continue;
        };
        let high = (0xD800..0xDC00).contains(&u);
        let low_follows = b
            .get(i + 6..i + 12)
            .and_then(hex4_escape)
            .is_some_and(|l| (0xDC00..0xE000).contains(&l));
        if high && low_follows {
            i += 12;
        } else if high || (0xDC00..0xE000).contains(&u) {
            out.extend_from_slice(&b[last..i]);
            out.extend_from_slice(b"\\ufffd");
            i += 6;
            last = i;
        } else {
            i += 6;
        }
    }
    out.extend_from_slice(&b[last..]);
    String::from_utf8_lossy(&out).into_owned()
}

/// `s` is "uXXXX": a u and four hex digits.
fn hex4(s: &[u8]) -> Option<u32> {
    if s.first() != Some(&b'u') {
        return None;
    }
    let digits = s.get(1..5)?;
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// `s` is "\uXXXX".
fn hex4_escape(s: &[u8]) -> Option<u32> {
    if s.first() != Some(&b'\\') {
        return None;
    }
    hex4(&s[1..])
}

/// JS string length: UTF-16 code units.
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The longest prefix of at most `n` UTF-16 units. A character that would be cut in half is dropped whole.
pub(crate) fn utf16_cut(s: &str, n: usize) -> &str {
    let mut units = 0;
    for (idx, ch) in s.char_indices() {
        units += ch.len_utf16();
        if units > n {
            return &s[..idx];
        }
    }
    s
}

/// What JS calls whitespace (`\s`, trim). Rust's sets differ: U+FEFF counts here, U+0085 does not.
pub(crate) fn js_is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}'
            | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(js_is_space)
}

/// Locks, ignoring poison: a panic elsewhere must not stop saves.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_surrogates_are_replaced_and_pairs_kept() {
        let fixed = fix_lone_surrogates(r#"["\ud83d", "\ud83d\ude00", "\\ud83d", "\udc00x"]"#);
        let v: Value = serde_json::from_str(&fixed).expect("valid after fix");
        assert_eq!(v[0], "\u{FFFD}");
        assert_eq!(v[1], "\u{1F600}");
        assert_eq!(v[2], "\\ud83d");
        assert_eq!(v[3], "\u{FFFD}x");
    }

    #[test]
    fn cut_never_splits_a_pair() {
        assert_eq!(utf16_cut("ab\u{1F600}", 3), "ab");
        assert_eq!(utf16_cut("ab\u{1F600}", 4), "ab\u{1F600}");
        assert_eq!(utf16_len("\u{1F600}"), 2);
    }

    #[test]
    fn js_whitespace_matches_js() {
        assert_eq!(js_trim("\u{FEFF} a \u{3000}"), "a");
        assert_eq!(js_trim("\u{85}a"), "\u{85}a");
    }

    #[test]
    fn broken_file_is_not_parsed() {
        assert!(parse_json(b"{").is_none());
        assert!(parse_json(b"[]").is_some());
    }
}
