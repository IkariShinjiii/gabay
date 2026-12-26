//! Sound for the helper: the default speaker and mic, the output list, the volume mixer and per-app volume.
//! Replies are the same JSON text the C# helper wrote; a failure is "null", as its catch-all was.
use windows::core::Error;
use windows::Win32::Foundation::E_INVALIDARG;

mod com;
mod endpoint;
mod names;
mod output;
mod sessions;

pub fn start() {}

/// Answers one helper command with its JSON reply, or None when the command isn't one of this crate's.
pub fn run(cmd: &str, arg: &str) -> Option<String> {
    if !matches!(cmd, "vol" | "volget" | "micget" | "micset" | "outlist" | "outset" | "mixer" | "appvol") {
        return None;
    }
    let _com = com::Com::new();
    Some(match cmd {
        "vol" => reply(endpoint::set_volume(arg)),
        "volget" => reply(endpoint::volume_get()),
        "micget" => endpoint::mic_get(),
        "micset" => endpoint::mic_set(arg),
        "outlist" => reply(output::out_list()),
        "outset" => reply(output::out_set(arg).map(|ok| ok.to_string())),
        "mixer" => reply(sessions::mixer()),
        _ => reply(sessions::app_volume(arg).map(|ok| ok.to_string())),
    })
}

/// Gabay is gone or quitting: put back whatever this crate changed in Windows.
pub fn stop() {}

fn reply(r: windows::core::Result<String>) -> String {
    r.unwrap_or_else(|_| "null".to_string())
}

/// A bad argument: the C# helper threw here, so the reply is "null".
fn bad_arg() -> Error {
    Error::from_hresult(E_INVALIDARG)
}

/// A percentage argument as the helper read it: int.Parse, then clamped to 0-100.
fn percent_arg(s: &str) -> Option<i32> {
    s.trim().parse::<i32>().ok().map(|v| v.clamp(0, 100))
}

/// Windows' level (0-1) as the whole percent the helper printed: Math.Round, which rounds halves to even.
fn percent(level: f32) -> i64 {
    (level * 100.0).round_ties_even() as i64
}

/// JSON string as the helper wrote it (only quote, backslash and control characters escaped).
fn json_str(s: Option<&str>) -> String {
    use std::fmt::Write;
    let Some(s) = s else { return "null".to_string() };
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_strings_escape_like_the_helper() {
        assert_eq!(json_str(None), "null");
        assert_eq!(json_str(Some("a\"b\\c")), r#""a\"b\\c""#);
        assert_eq!(json_str(Some("x\ny\u{1}")), "\"x\\u000ay\\u0001\"");
        assert_eq!(json_str(Some("")), "\"\"");
    }

    #[test]
    fn percent_arguments_are_clamped_and_strict() {
        assert_eq!(percent_arg(" 50 "), Some(50));
        assert_eq!(percent_arg("-5"), Some(0));
        assert_eq!(percent_arg("150"), Some(100));
        assert_eq!(percent_arg("abc"), None);
        assert_eq!(percent_arg(""), None);
    }

    #[test]
    fn percent_rounds_halves_to_even() {
        assert_eq!(percent(0.5), 50);
        assert_eq!(percent(0.125), 12);
        assert_eq!(percent(0.375), 38);
    }

    #[test]
    fn unknown_commands_are_not_ours() {
        assert!(run("bt", "").is_none());
        assert!(run("", "").is_none());
    }

    // Read-only live checks: they print counts and shapes only, never names, paths or levels.
    #[test]
    #[ignore]
    fn live_volget_shape() {
        let v: serde_json::Value = serde_json::from_str(&run("volget", "").unwrap()).unwrap_or_default();
        println!("volget: object={} has_volume={} has_muted={}", v.is_object(), v["volume"].is_number(), v["muted"].is_boolean());
    }

    #[test]
    #[ignore]
    fn live_micget_shape() {
        let r = run("micget", "").unwrap();
        println!("micget: reply_kind={}", if r == "true" || r == "false" { "bool" } else { "null" });
    }

    #[test]
    #[ignore]
    fn live_outlist_counts() {
        let v: serde_json::Value = serde_json::from_str(&run("outlist", "").unwrap()).unwrap_or_default();
        let rows = v.as_array().map(Vec::as_slice).unwrap_or(&[]);
        let current = rows.iter().filter(|d| d["current"] == true).count();
        println!("outlist: devices={} current={}", rows.len(), current);
    }

    #[test]
    #[ignore]
    fn live_mixer_counts() {
        let v: serde_json::Value = serde_json::from_str(&run("mixer", "").unwrap()).unwrap_or_default();
        println!("mixer: array={} rows={}", v.is_array(), v.as_array().map_or(0, Vec::len));
    }
}
