//! Port of electron/todos.ts. Each call returns the updated Todo[].
use crate::{file, js_trim, lock, read_json, utf16_cut, write_json_atomic};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Todo {
    pub id: String,
    pub text: String,
    pub done: bool,
}

const MAX_TODOS: usize = 100;
const MAX_CHARS: usize = 200;

/// The list, loaded on first use. Held across each save, so an older snapshot can't land after a newer one.
static LIST: Mutex<Option<Vec<Todo>>> = Mutex::new(None);

pub fn list() -> Value {
    op(|_| false)
}
pub fn add(text: &str) -> Value {
    op(|list| add_in(list, text, uuid::Uuid::new_v4().to_string()))
}
pub fn toggle(id: &str) -> Value {
    op(|list| toggle_in(list, id))
}
pub fn remove(id: &str) -> Value {
    op(|list| remove_in(list, id))
}

/// Runs one change on the list; saves when it reports one. Save errors are logged, the list still updates.
fn op(change: impl FnOnce(&mut Vec<Todo>) -> bool) -> Value {
    let path = file("todos.json");
    let mut slot = lock(&LIST);
    let list = slot.get_or_insert_with(|| read_todos(&path));
    if change(list) {
        if let Err(e) = save_todos(&path, list) {
            crate::diag::log_error("todos save", &format!("{:?}", e.kind()));
        }
    }
    json!(list)
}

/// Keeps the entries that have the right shape; anything else is skipped one by one.
fn read_todos(path: &Path) -> Vec<Todo> {
    let Some(Value::Array(rows)) = read_json(path) else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|r| {
            let o = r.as_object()?;
            Some(Todo {
                id: o.get("id")?.as_str()?.to_string(),
                text: utf16_cut(o.get("text")?.as_str()?, MAX_CHARS).to_string(),
                done: o.get("done")?.as_bool()?,
            })
        })
        .collect()
}

fn save_todos(path: &Path, list: &[Todo]) -> std::io::Result<()> {
    write_json_atomic(path, &json!(list))
}

/// Adds at the top. Returns whether the list changed.
fn add_in(list: &mut Vec<Todo>, text: &str, id: String) -> bool {
    let clean = utf16_cut(js_trim(text), MAX_CHARS);
    if clean.is_empty() || list.len() >= MAX_TODOS {
        return false;
    }
    list.insert(0, Todo { id, text: clean.to_string(), done: false });
    true
}

fn toggle_in(list: &mut [Todo], id: &str) -> bool {
    match list.iter_mut().find(|t| t.id == id) {
        Some(t) => {
            t.done = !t.done;
            true
        }
        None => false,
    }
}

fn remove_in(list: &mut Vec<Todo>, id: &str) -> bool {
    match list.iter().position(|t| t.id == id) {
        Some(i) => {
            list.remove(i);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(id: &str, text: &str, done: bool) -> Todo {
        Todo { id: id.into(), text: text.into(), done }
    }

    #[test]
    fn add_trims_cuts_and_puts_new_first() {
        let mut l = vec![todo("a", "old", false)];
        assert!(add_in(&mut l, "  buy milk \n", "b".into()));
        assert_eq!(l[0], todo("b", "buy milk", false));
        assert!(!add_in(&mut l, " \u{3000} \u{FEFF}", "c".into()));
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn add_cuts_to_200_units_without_splitting_a_pair() {
        let mut l = Vec::new();
        let text = format!("{}\u{1F600}", "a".repeat(199));
        assert!(add_in(&mut l, &text, "x".into()));
        assert_eq!(crate::utf16_len(&l[0].text), 199);
    }

    #[test]
    fn add_stops_at_100() {
        let mut l: Vec<Todo> = (0..100).map(|i| todo(&i.to_string(), "t", false)).collect();
        assert!(!add_in(&mut l, "more", "n".into()));
        assert_eq!(l.len(), 100);
    }

    #[test]
    fn toggle_and_remove_by_id() {
        let mut l = vec![todo("a", "x", false), todo("b", "y", true)];
        assert!(toggle_in(&mut l, "b"));
        assert!(!l[1].done);
        assert!(!toggle_in(&mut l, "zzz"));
        assert!(remove_in(&mut l, "a"));
        assert_eq!(l, vec![todo("b", "y", false)]);
        assert!(!remove_in(&mut l, "a"));
    }

    #[test]
    fn read_skips_wrong_entries_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("gabay-store-todos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("todos.json");
        // a null, a number, a missing done, a wrong text type, a lone surrogate (cut emoji) and a good row
        let raw = r#"[null, 5, {"id":"a","text":"x"}, {"id":"b","text":7,"done":false},
            {"id":"c","text":"cut \ud83d","done":true}, {"id":"d","text":"ok","done":false}]"#;
        std::fs::write(&path, raw).expect("write");
        let l = read_todos(&path);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], todo("c", "cut \u{FFFD}", true));
        assert_eq!(l[1], todo("d", "ok", false));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_array_file_reads_as_empty() {
        let dir = std::env::temp_dir().join(format!("gabay-store-todos-obj-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("todos.json");
        std::fs::write(&path, br#"{"id":"a"}"#).expect("write");
        assert!(read_todos(&path).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }
}
