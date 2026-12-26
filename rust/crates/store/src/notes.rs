//! Port of electron/notes.ts. Quick notes: one scratchpad, plain text on this PC only.
use crate::{file, lock, read_json, utf16_cut, utf16_len, write_json_atomic};
use serde_json::json;
use std::path::Path;
use std::sync::Mutex;

const MAX_CHARS: usize = 100_000;

/// The note, loaded on first use. The lock is held across the save, so an older text can't land after a newer one.
static CACHE: Mutex<Option<String>> = Mutex::new(None);

pub fn get() -> String {
    let path = file("notes.json");
    lock(&CACHE).get_or_insert_with(|| read_note(&path)).clone()
}

/// Saves the whole note. Returns false for anything that isn't text within the size limit, or when the save fails.
pub fn set(text: &str) -> bool {
    if utf16_len(text) > MAX_CHARS {
        return false;
    }
    let mut slot = lock(&CACHE);
    *slot = Some(text.to_string());
    match write_json_atomic(&file("notes.json"), &json!({ "text": text })) {
        Ok(()) => true,
        Err(e) => {
            crate::diag::log_error("notes save", &format!("{:?}", e.kind()));
            false
        }
    }
}

fn read_note(path: &Path) -> String {
    match read_json(path).as_ref().and_then(|v| v.get("text")).and_then(|t| t.as_str()) {
        Some(t) => utf16_cut(t, MAX_CHARS).to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_text_and_cuts_to_the_limit() {
        let dir = std::env::temp_dir().join(format!("gabay-store-notes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("notes.json");
        std::fs::write(&path, r#"{"text":"hi there"}"#).expect("write");
        assert_eq!(read_note(&path), "hi there");
        std::fs::write(&path, r#"{"text":5}"#).expect("write");
        assert_eq!(read_note(&path), "");
        std::fs::write(&path, r#"[1]"#).expect("write");
        assert_eq!(read_note(&path), "");
        std::fs::write(&path, format!("{{\"text\":\"{}\"}}", "a".repeat(MAX_CHARS + 5))).expect("write");
        assert_eq!(utf16_len(&read_note(&path)), MAX_CHARS);
        std::fs::remove_dir_all(&dir).ok();
    }
}
