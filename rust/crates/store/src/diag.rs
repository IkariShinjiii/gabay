//! Port of electron/diagnostics.ts: a short scrubbed error log in memory, and the bug report text.
//! Only messages are logged, never content like clipboard text, notifications or calendar data.
use crate::settings::Settings;
use crate::{clips, js_trim, lock, utf16_cut, utf16_len};
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::w;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};

const REPO_ISSUES: &str = "https://github.com/IkariShinjiii/gabay/issues/new";
const MAX_LOG: usize = 30;
/// Newest first, already scrubbed.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn log_error(place: &str, message: &str) {
    let (home, name) = scrub_names();
    let text = scrub(message, home.as_deref(), name.as_deref());
    let line = format!("{} {place}: {}", hms(), utf16_cut(&text, 300));
    let mut log = lock(&LOG);
    log.insert(0, line);
    log.truncate(MAX_LOG);
}

pub struct ReportInfo<'a> {
    pub version: &'a str,
    pub webview: &'a str,
    /// e.g. "1920x1080@1x (built-in)"
    pub displays: Vec<String>,
    pub helper_running: bool,
    pub settings: &'a Settings,
}

/// 'copy': puts the report on the clipboard, Some(None). 'github': Some(Some(url)) for the app to open. None: refused.
pub fn report(description: &str, how: &str, info: &ReportInfo) -> Option<Option<String>> {
    if utf16_len(description) > 4000 || (how != "github" && how != "copy") {
        return None;
    }
    let (home, name) = scrub_names();
    let clean = |t: &str| scrub(t, home.as_deref(), name.as_deref());
    let body = report_body(description, info, &clean);
    if how == "copy" {
        return clips::write_text(&format!("Gabay bug report\n\n{body}")).then_some(None);
    }
    let first = js_trim(description).split('\n').next().unwrap_or("");
    let first = first.strip_suffix('\r').unwrap_or(first);
    let title = clean(first);
    let title = match utf16_cut(&title, 80) {
        "" => "Bug report",
        t => t,
    };
    Some(Some(github_url(title, &body)))
}

fn report_body(description: &str, info: &ReportInfo, clean: &dyn Fn(&str) -> String) -> String {
    let s = info.settings;
    let described = clean(js_trim(description));
    let described = match utf16_cut(&described, 2000) {
        "" => "(no description)",
        d => d,
    };
    let errors = {
        let log = lock(&LOG);
        if log.is_empty() {
            "(none)".to_string()
        } else {
            log.iter().take(15).map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
        }
    };
    [
        "### What happened".to_string(),
        described.to_string(),
        String::new(),
        "### Details".to_string(),
        format!("- Gabay {} ({}), Windows {} {}", info.version, info.webview, windows_release(), arch()),
        format!("- Displays: {}", info.displays.join(", ")),
        format!("- Helper running: {}", if info.helper_running { "yes" } else { "no" }),
        format!(
            "- Settings: visibility={}, reserveTop={}, followMouse={}, notifications={}, accent={}, lyrics={}, weather={}",
            s.visibility,
            s.reserve_top,
            s.follow_mouse,
            s.notifications,
            s.accent,
            s.lyrics,
            if s.place.is_some() { "on" } else { "off" }
        ),
        String::new(),
        "### Recent errors".to_string(),
        errors,
    ]
    .join("\n")
}

/// The issue URL, with the body shortened until the URL is at most 7500 characters (20 rounds at most).
fn github_url(title: &str, body: &str) -> String {
    let mut b = body.to_string();
    let mut url = String::new();
    for _ in 0..20 {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("title", title)
            .append_pair("body", &b)
            .append_pair("labels", "bug")
            .finish();
        url = format!("{REPO_ISSUES}?{query}");
        if url.len() <= 7500 {
            break;
        }
        let keep = (utf16_len(&b) as f64 * 0.85).floor() as usize;
        b = format!("{}\n\u{2026}", utf16_cut(&b, keep));
    }
    url
}

fn scrub_names() -> (Option<String>, Option<String>) {
    (std::env::var("USERPROFILE").ok(), std::env::var("USERNAME").ok())
}

/// Takes the home folder and the user name out of a text. Home first, so C:\Users\name\x becomes ~\x.
fn scrub(text: &str, home: Option<&str>, name: Option<&str>) -> String {
    let mut t = text.to_string();
    if let Some(h) = home.filter(|h| !h.is_empty()) {
        t = t.replace(h, "~");
    }
    if let Some(n) = name.filter(|n| utf16_len(n) > 2) {
        if let Ok(re) = regex::RegexBuilder::new(&regex::escape(n)).case_insensitive(true).build() {
            t = re.replace_all(&t, "<user>").into_owned();
        }
    }
    t
}

/// UTC HH:MM:SS, like the JS toISOString().slice(11, 19).
fn hms() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() % 86_400);
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

/// "10.0.26200" as os.release() gives it. Read from the registry: GetVersionEx lies without a manifest.
fn windows_release() -> String {
    let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let mut major: u32 = 0;
    let mut minor: u32 = 0;
    let mut size = 4u32;
    let dword = |name, out: &mut u32, size: &mut u32| {
        *size = 4;
        // SAFETY: the buffer is one u32 and the size says so.
        unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_DWORD, None, Some(out as *mut u32 as *mut c_void), Some(size))
                == ERROR_SUCCESS
        }
    };
    let ok_major = dword(w!("CurrentMajorVersionNumber"), &mut major, &mut size);
    let ok_minor = dword(w!("CurrentMinorVersionNumber"), &mut minor, &mut size);
    let mut buf = [0u16; 32];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: the buffer and its byte size are passed together.
    let ok_build = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key, w!("CurrentBuildNumber"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut bytes))
            == ERROR_SUCCESS
    };
    if !(ok_major && ok_minor && ok_build) {
        return "unknown".to_string();
    }
    let units = (bytes as usize / 2).min(buf.len());
    let build = String::from_utf16_lossy(&buf[..units]);
    format!("{major}.{minor}.{}", build.trim_end_matches('\0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_takes_home_then_name_case_insensitively() {
        let t = scrub(r"C:\Users\Someone\a.txt someone SOMEONE", Some(r"C:\Users\Someone"), Some("Someone"));
        assert_eq!(t, r"~\a.txt <user> <user>");
    }

    #[test]
    fn scrub_skips_short_names_and_empty_home() {
        assert_eq!(scrub("ab ab", Some(""), Some("ab")), "ab ab");
        assert_eq!(scrub("x", None, None), "x");
    }

    #[test]
    fn scrub_escapes_regex_characters_in_the_name() {
        assert_eq!(scrub("a.b*c a.b*c", None, Some("a.b*c")), "<user> <user>");
        assert_eq!(scrub("axbbc", None, Some("a.b*c")), "axbbc");
    }

    #[test]
    fn github_url_shrinks_to_the_limit() {
        let body = "line of text\n".repeat(2000);
        let url = github_url("Title here", &body);
        assert!(url.len() <= 7500, "{}", url.len());
        assert!(url.starts_with(REPO_ISSUES));
        assert!(url.contains("labels=bug"));
        assert!(url.contains("title=Title+here"));
    }

    #[test]
    fn github_url_keeps_a_short_body_whole() {
        let url = github_url("t", "a b\nc");
        assert!(url.contains("body=a+b%0Ac"));
    }

    #[test]
    fn github_path_builds_a_url_without_touching_the_clipboard() {
        let s = Settings::default();
        let info = ReportInfo { version: "1.6.9", webview: "WebView2 1", displays: vec!["1920x1080@1x (built-in)".into()], helper_running: true, settings: &s };
        assert!(report("x".repeat(4001).as_str(), "github", &info).is_none());
        assert!(report("x", "email", &info).is_none());
        let Some(Some(url)) = report("First line\nsecond", "github", &info) else {
            panic!("expected a url");
        };
        assert!(url.contains("title=First+line"));
        assert!(url.contains("body="));
    }

    #[test]
    fn report_body_has_the_sections() {
        let s = Settings::default();
        let info = ReportInfo { version: "1.6.9", webview: "WebView2 1", displays: vec![], helper_running: false, settings: &s };
        let body = report_body("   ", &info, &|t: &str| t.to_string());
        assert!(body.starts_with("### What happened\n(no description)\n"));
        assert!(body.contains("- Gabay 1.6.9 (WebView2 1), Windows "));
        assert!(body.contains("- Helper running: no"));
        assert!(body.contains("weather=off"));
        assert!(body.contains("### Recent errors\n"));
    }

    #[test]
    fn utc_clock_has_two_digits_each() {
        let t = hms();
        assert_eq!(t.len(), 8);
        assert_eq!(t.as_bytes()[2], b':');
        assert_eq!(t.as_bytes()[5], b':');
    }
}
