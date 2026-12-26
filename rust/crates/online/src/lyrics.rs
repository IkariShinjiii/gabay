//! Port of electron/lyrics.ts. Synced lyrics from LRCLIB; only the song's title, artist and length leave this PC.
use crate::{http, js_round, lock};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const UA: &str = "Gabay (https://github.com/IkariShinjiii/gabay)";

#[derive(Clone)]
struct Line {
    t: f64,
    text: String,
}

/// Results for the session. None = LRCLIB has no synced lyrics for it (also cached).
static CACHE: Mutex<Option<HashMap<String, Option<Vec<Line>>>>> = Mutex::new(None);

fn parse_lrc(lrc: &str) -> Vec<Line> {
    static TAGS: OnceLock<Regex> = OnceLock::new();
    static TIME: OnceLock<Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| Regex::new(r"\[[^\]]*\]").expect("constant regex"));
    let time = TIME.get_or_init(|| Regex::new(r"\[([0-9]+):([0-9]+(?:\.[0-9]+)?)\]").expect("constant regex"));
    let mut out = Vec::new();
    for line in lrc.lines() {
        let text = tags.replace_all(line, "").trim().to_string();
        for m in time.captures_iter(line) {
            let min: f64 = m[1].parse().unwrap_or(0.0);
            let sec: f64 = m[2].parse().unwrap_or(0.0);
            out.push(Line { t: min * 60.0 + sec, text: text.clone() });
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out.truncate(2000);
    out
}

/// LyricLine[] or null.
pub fn get(title: &str, artist: &str, duration: f64) -> Value {
    if title.trim().is_empty() {
        return Value::Null;
    }
    let t: String = title.trim().chars().take(200).collect();
    let a: String = artist.trim().chars().take(200).collect();
    let d = if duration.is_finite() && duration > 0.0 { js_round(duration) } else { 0 };
    let key = format!("{t}|{a}|{d}");
    if let Some(hit) = lock(&CACHE).get_or_insert_with(HashMap::new).get(&key) {
        return hit.as_ref().map_or(Value::Null, |v| to_value(v));
    }
    let mut pairs = vec![("track_name", t.clone()), ("artist_name", a.clone())];
    if d > 0 {
        pairs.push(("duration", d.to_string()));
    }
    let Some(url) = url::Url::parse_with_params("https://lrclib.net/api/get", &pairs).ok() else {
        return Value::Null;
    };
    let Some(client) = http(true) else {
        return Value::Null;
    };
    let Ok(res) = client.get(url.as_str()).header("User-Agent", UA).timeout(Duration::from_secs(10)).send() else {
        return Value::Null; // network trouble: try again next time
    };
    let body: Option<Value> = if res.status().is_success() {
        match res.json::<Value>() {
            Ok(v) => Some(v),
            Err(_) => return Value::Null,
        }
    } else {
        None
    };
    let lines = body
        .as_ref()
        .and_then(|b| b.get("syncedLyrics"))
        .and_then(Value::as_str)
        .map(parse_lrc)
        .filter(|l| !l.is_empty());
    let out = lines.as_ref().map_or(Value::Null, |l| to_value(l));
    lock(&CACHE).get_or_insert_with(HashMap::new).insert(key, lines);
    out
}

fn to_value(lines: &[Line]) -> Value {
    json!(lines.iter().map(|l| json!({ "t": l.t, "text": l.text })).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stamps_sorts_and_strips_tags() {
        let lrc = "[00:12.50]Second line\r\n[ti:Song]\r\n[00:03.00][01:00.00]Third\n[00:01]Plain\n";
        let lines = parse_lrc(lrc);
        let got: Vec<(f64, &str)> = lines.iter().map(|l| (l.t, l.text.as_str())).collect();
        assert_eq!(got, vec![(1.0, "Plain"), (3.0, "Third"), (12.5, "Second line"), (60.0, "Third")]);
    }

    #[test]
    fn empty_input_gives_no_lines() {
        assert!(parse_lrc("no stamps here").is_empty());
        assert!(get("   ", "x", 0.0).is_null());
    }
}
