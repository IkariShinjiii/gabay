//! Port of electron/calendar.ts. The address is a secret: stored with DPAPI, never logged, never given to the page.
//! A calendar.bin written by Electron's safeStorage ("v10" + AES-256-GCM, key in "Local State", itself DPAPI-wrapped)
//! still opens; saving a new address writes the DPAPI form.
//! Time zones come from the feed's own VTIMEZONE blocks (no tz database is linked in). A TZID with no block is read as
//! this PC's clock, as the old code did for zones it did not know.
use crate::{civil_from_days, civil_to_utc, civil_ms, data_dir, days_from_civil, http, local_offset_ms, lock};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const CAL_FILE: &str = "calendar.bin";
const DAY: i64 = 86_400_000;
const REFRESH: Duration = Duration::from_secs(10 * 60);
const MAX_FEED: u64 = 8_000_000;
const PER_DAY: usize = 60;
const DAYS: [&str; 7] = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];

/// Today's and tomorrow's events, from the last successful fetch.
static EVENTS: Mutex<Option<(Instant, Vec<Event>)>> = Mutex::new(None);

#[derive(Clone)]
struct Event {
    title: String,
    start: i64,
    end: i64,
    all_day: bool,
    location: String,
}

impl Event {
    fn to_value(&self) -> Value {
        json!({ "title": self.title, "start": self.start, "end": self.end, "allDay": self.all_day, "location": self.location })
    }
}

/// { connected, events: CalEvent[], error }
pub fn agenda(force: bool) -> Value {
    let not_connected = json!({ "connected": false, "events": [], "error": false });
    let Some(dir) = data_dir() else { return not_connected };
    let Some(url) = load(&dir) else { return not_connected };
    if !force {
        if let Some((at, events)) = lock(&EVENTS).as_ref() {
            if at.elapsed() < REFRESH {
                return connected_reply(events, false);
            }
        }
    }
    if let Some(events) = fetch(&url, now_ms()) {
        *lock(&EVENTS) = Some((Instant::now(), events.clone()));
        return connected_reply(&events, false);
    }
    // A failed fetch shows the last events it had, and says so.
    let last = lock(&EVENTS).as_ref().map(|(_, e)| e.clone()).unwrap_or_default();
    connected_reply(&last, true)
}

fn connected_reply(events: &[Event], error: bool) -> Value {
    json!({ "connected": true, "events": events.iter().map(Event::to_value).collect::<Vec<_>>(), "error": error })
}

/// Saves the private iCal address; an empty string forgets it. Only https addresses are accepted.
pub fn set_url(url: &str) -> bool {
    let Some(dir) = data_dir() else { return false };
    set_url_in(&dir, url)
}

fn set_url_in(dir: &Path, raw: &str) -> bool {
    if crate::units(raw) > 2000 {
        return false;
    }
    let trimmed = raw.trim();
    let url = match trimmed.get(..9) {
        Some(p) if p.eq_ignore_ascii_case("webcal://") => format!("https://{}", &trimmed[9..]),
        _ => trimmed.to_string(),
    };
    *lock(&EVENTS) = None;
    if url.is_empty() {
        return match std::fs::remove_file(dir.join(CAL_FILE)) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        };
    }
    let Ok(u) = url::Url::parse(&url) else { return false };
    if u.scheme() != "https" {
        return false;
    }
    save(dir, u.as_str())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

// ---------- the stored address ----------

/// The address, from calendar.bin. An Electron-format file is left as it is, so going back to that build keeps working.
fn load(dir: &Path) -> Option<String> {
    let blob = std::fs::read(dir.join(CAL_FILE)).ok()?;
    if blob.starts_with(b"v10") {
        return decrypt_v10(&blob, &electron_key(dir)?);
    }
    String::from_utf8(dpapi_unprotect(&blob)?).ok()
}

fn save(dir: &Path, url: &str) -> bool {
    let Some(blob) = dpapi_protect(url.as_bytes()) else { return false };
    let tmp = dir.join("calendar.bin.tmp");
    std::fs::write(&tmp, &blob).is_ok() && std::fs::rename(&tmp, dir.join(CAL_FILE)).is_ok()
}

/// The AES key Electron used: "Local State" holds it base64 with a "DPAPI" prefix, wrapped by DPAPI.
fn electron_key(dir: &Path) -> Option<Vec<u8>> {
    let text = std::fs::read_to_string(dir.join("Local State")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let enc = v.get("os_crypt")?.get("encrypted_key")?.as_str()?;
    let blob = base64::engine::general_purpose::STANDARD.decode(enc).ok()?;
    let key = dpapi_unprotect(blob.strip_prefix(&b"DPAPI"[..])?)?;
    (key.len() == 32).then_some(key)
}

/// "v10" + 12-byte nonce + ciphertext with its 16-byte tag at the end (AES-256-GCM).
fn decrypt_v10(blob: &[u8], key: &[u8]) -> Option<String> {
    let body = blob.strip_prefix(b"v10")?;
    if body.len() < 12 + 16 {
        return None;
    }
    let (nonce, ct) = body.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let plain = cipher.decrypt(Nonce::from_slice(nonce), ct).ok()?;
    String::from_utf8(plain).ok()
}

fn dpapi_protect(data: &[u8]) -> Option<Vec<u8>> {
    dpapi(data, true)
}

fn dpapi_unprotect(data: &[u8]) -> Option<Vec<u8>> {
    dpapi(data, false)
}

/// CryptProtectData / CryptUnprotectData for this user, with no entropy and no prompt. The output is copied and freed.
fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(data.len()).ok()?, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points at `data`, which lives through the call; the API writes only `out`.
    let ok = unsafe {
        if protect {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok.is_err() {
        return None;
    }
    let bytes = if out.cbData == 0 || out.pbData.is_null() {
        Vec::new()
    } else {
        // SAFETY: the API returned `cbData` bytes at `pbData`, which are freed right after the copy.
        unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec()
    };
    // SAFETY: the output buffer came from the API and is freed exactly once.
    unsafe { LocalFree(Some(HLOCAL(out.pbData as *mut std::ffi::c_void))) };
    Some(bytes)
}

// ---------- iCal parsing ----------

/// Folded lines joined: a line that starts with a space or tab continues the one before.
fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        match out.last_mut() {
            Some(prev) if line.starts_with(' ') || line.starts_with('\t') => prev.push_str(&line[1..]),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// "NAME;PARAMS:value" -> (NAME upper-cased, PARAMS, value).
fn split_prop(line: &str) -> Option<(String, &str, &str)> {
    let colon = line.find(':')?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    let (name, params) = head.split_once(';').unwrap_or((head, ""));
    Some((name.to_uppercase(), params, value))
}

/// A text value: \n is a line break (shown as a space), \, \; and \\ are the characters themselves. 200 characters at most.
fn text_value(value: &str) -> String {
    static NL: OnceLock<Regex> = OnceLock::new();
    static ESC: OnceLock<Regex> = OnceLock::new();
    let nl = NL.get_or_init(|| Regex::new(r"\\[nN]").expect("constant regex"));
    let esc = ESC.get_or_init(|| Regex::new(r"\\([,;\\])").expect("constant regex"));
    let s = esc.replace_all(&nl.replace_all(value, " "), "$1").into_owned();
    s.chars().take(200).collect()
}

/// Date or date-time digits: (civil ms as if UTC, has a time, is UTC). None when the digits are not a date.
fn parse_civil(value: &str) -> Option<(i64, bool, bool)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^([0-9]{4})([0-9]{2})([0-9]{2})(?:T([0-9]{2})([0-9]{2})([0-9]{2})(Z)?)?$").expect("constant regex")
    });
    let c = re.captures(value.trim())?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<i64>().ok());
    let (y, mo, d) = (n(1)?, n(2)?, n(3)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    match (n(4), n(5), n(6)) {
        (None, _, _) => Some((civil_ms(y, mo, d, 0, 0, 0), false, false)),
        (Some(h), Some(mi), Some(s)) => {
            if h > 23 || mi > 59 || s > 60 {
                return None;
            }
            Some((civil_ms(y, mo, d, h, mi, s), true, c.get(7).is_some()))
        }
        _ => None,
    }
}

/// A DTSTART/DTEND/EXDATE value with its params -> (epoch ms, all-day). Floating times and unknown zones are this PC's clock.
fn parse_date(value: &str, params: &str, zones: &HashMap<String, Zone>) -> Option<(i64, bool)> {
    static TZID: OnceLock<Regex> = OnceLock::new();
    let (civil, has_time, utc) = parse_civil(value)?;
    if !has_time {
        return Some((civil_to_utc(civil, local_offset_ms), true));
    }
    if utc {
        return Some((civil, false));
    }
    let re = TZID.get_or_init(|| Regex::new(r"TZID=([^;:]+)").expect("constant regex"));
    let zone = re.captures(params).and_then(|c| zones.get(&c[1]));
    let t = match zone {
        Some(z) => civil_to_utc(civil, |t| offset_at(z, t)),
        None => civil_to_utc(civil, local_offset_ms),
    };
    Some((t, false))
}

// ---------- time zones (VTIMEZONE) ----------

/// One STANDARD or DAYLIGHT block. `rule` is the yearly RRULE when there is one; without it the block is a single change.
#[derive(Clone)]
struct Observance {
    start: i64,
    from: i64,
    to: i64,
    rule: Option<YearRule>,
}

#[derive(Clone)]
struct YearRule {
    month: Option<i64>,
    /// (n, weekday): the nth weekday of the month; a negative n counts from the end (-1 = last).
    nth: Option<(i64, i64)>,
}

struct Zone {
    obs: Vec<Observance>,
}

/// 0 = Sunday. 1970-01-01 was a Thursday.
fn weekday(day: i64) -> i64 {
    (day + 4).rem_euclid(7)
}

/// The day index of the nth `wd` of a month.
fn nth_weekday(y: i64, m: i64, n: i64, wd: i64) -> i64 {
    let first = days_from_civil(y, m, 1);
    if n > 0 {
        return first + (wd - weekday(first)).rem_euclid(7) + (n - 1) * 7;
    }
    let next = if m == 12 { days_from_civil(y + 1, 1, 1) } else { days_from_civil(y, m + 1, 1) };
    let last = next - 1;
    last - (weekday(last) - wd).rem_euclid(7) + (n + 1) * 7
}

/// When the zone changes in a year: (utc ms, offset after the change).
fn transitions(zone: &Zone, year: i64) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    for o in &zone.obs {
        let (sy, sm, sd) = civil_from_days(o.start.div_euclid(DAY));
        if year < sy {
            continue;
        }
        let Some(rule) = &o.rule else {
            if year == sy {
                out.push((o.start - o.from, o.to));
            }
            continue;
        };
        let month = rule.month.unwrap_or(sm);
        let day = match rule.nth {
            Some((n, wd)) => nth_weekday(year, month, n, wd),
            None => days_from_civil(year, month, 1) + sd - 1,
        };
        let civil = day * DAY + o.start.rem_euclid(DAY);
        if civil >= o.start {
            out.push((civil - o.from, o.to));
        }
    }
    out
}

/// The zone's offset from UTC at an instant. Before its first change, the earliest block's starting offset.
fn offset_at(zone: &Zone, utc: i64) -> i64 {
    let y = civil_from_days(utc.div_euclid(DAY)).0;
    let mut best: Option<(i64, i64)> = None;
    for year in [y - 1, y, y + 1] {
        for (when, off) in transitions(zone, year) {
            if when <= utc && best.is_none_or(|(w, _)| when > w) {
                best = Some((when, off));
            }
        }
    }
    match best {
        Some((_, off)) => off,
        None => zone.obs.iter().min_by_key(|o| o.start).map_or(0, |o| o.from),
    }
}

/// "+0100", "-053000" -> ms.
fn utc_offset(s: &str) -> Option<i64> {
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let d = s.get(1..)?;
    if !(d.len() == 4 || d.len() == 6) || !d.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let p = |i: usize| d.get(i..i + 2).and_then(|x| x.parse::<i64>().ok());
    let secs = p(0)? * 3600 + p(2)? * 60 + if d.len() == 6 { p(4)? } else { 0 };
    Some(sign * secs * 1000)
}

#[derive(Default)]
struct ObsBuilder {
    start: Option<i64>,
    from: Option<i64>,
    to: Option<i64>,
    rule: Option<YearRule>,
}

fn year_rule(rrule: &str) -> Option<YearRule> {
    let map = rule_map(rrule);
    if map.get("FREQ").map(String::as_str) != Some("YEARLY") {
        // shortcut: only yearly zone rules are read; other frequencies count as one change. Upgrade if a feed needs them.
        return None;
    }
    let month = map.get("BYMONTH").and_then(|m| m.trim().parse::<i64>().ok()).filter(|m| (1..=12).contains(m));
    let nth = map.get("BYDAY").and_then(|d| {
        let d = d.split(',').next()?.trim();
        let wd = DAYS.iter().position(|x| d.ends_with(x))? as i64;
        let digits = &d[..d.len() - 2];
        // A day with no count is "every such day"; the zone then uses the block's own start day.
        let n: i64 = digits.parse().ok().filter(|n| *n != 0)?;
        Some((n, wd))
    });
    Some(YearRule { month, nth })
}

/// "FREQ=YEARLY;BYDAY=2SU" -> map. A key repeated later wins, as in the old code.
fn rule_map(rrule: &str) -> HashMap<String, String> {
    rrule
        .split(';')
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_uppercase(), v.to_string())
        })
        .collect()
}

fn parse_zones(lines: &[String]) -> HashMap<String, Zone> {
    let mut zones = HashMap::new();
    let mut name: Option<String> = None;
    let mut obs: Vec<Observance> = Vec::new();
    let mut in_zone = false;
    let mut cur: Option<ObsBuilder> = None;
    for line in lines {
        let Some((prop, _, value)) = split_prop(line) else { continue };
        if prop == "BEGIN" && value == "VTIMEZONE" {
            in_zone = true;
            name = None;
            obs.clear();
        } else if prop == "END" && value == "VTIMEZONE" {
            if let (Some(n), false) = (name.take(), obs.is_empty()) {
                zones.insert(n, Zone { obs: std::mem::take(&mut obs) });
            }
            in_zone = false;
        } else if prop == "BEGIN" && in_zone && matches!(value, "STANDARD" | "DAYLIGHT") {
            cur = Some(ObsBuilder::default());
        } else if prop == "END" && matches!(value, "STANDARD" | "DAYLIGHT") {
            if let Some(b) = cur.take() {
                if let (Some(start), Some(from), Some(to)) = (b.start, b.from, b.to) {
                    obs.push(Observance { start, from, to, rule: b.rule });
                }
            }
        } else if let Some(b) = cur.as_mut() {
            match prop.as_str() {
                "DTSTART" => b.start = parse_civil(value).map(|c| c.0),
                "TZOFFSETFROM" => b.from = utc_offset(value),
                "TZOFFSETTO" => b.to = utc_offset(value),
                "RRULE" => b.rule = year_rule(value),
                _ => {}
            }
        } else if in_zone && prop == "TZID" {
            name = Some(value.to_string());
        }
    }
    zones
}

// ---------- events ----------

#[derive(Default)]
struct RawBuilder {
    uid: String,
    title: String,
    location: String,
    start: Option<i64>,
    end: Option<i64>,
    all_day: bool,
    rrule: Option<String>,
    exdates: HashSet<i64>,
    recurrence_id: Option<i64>,
    cancelled: bool,
}

struct Raw {
    uid: String,
    title: String,
    location: String,
    start: i64,
    end: i64,
    all_day: bool,
    rrule: Option<String>,
    exdates: HashSet<i64>,
    recurrence_id: Option<i64>,
    cancelled: bool,
}

impl RawBuilder {
    fn finish(self) -> Option<Raw> {
        let start = self.start?;
        // No DTEND: a day for an all-day event, else an hour.
        let end = self.end.unwrap_or(start + if self.all_day { DAY } else { 3_600_000 });
        Some(Raw {
            uid: self.uid,
            title: self.title,
            location: self.location,
            start,
            end,
            all_day: self.all_day,
            rrule: self.rrule,
            exdates: self.exdates,
            recurrence_id: self.recurrence_id,
            cancelled: self.cancelled,
        })
    }
}

fn parse_events(lines: &[String], zones: &HashMap<String, Zone>) -> Vec<Raw> {
    let mut out = Vec::new();
    let mut cur: Option<RawBuilder> = None;
    for line in lines {
        if line == "BEGIN:VEVENT" {
            cur = Some(RawBuilder::default());
            continue;
        }
        if line == "END:VEVENT" {
            if let Some(r) = cur.take().and_then(RawBuilder::finish) {
                out.push(r);
            }
            continue;
        }
        let (Some(e), Some((prop, params, value))) = (cur.as_mut(), split_prop(line)) else { continue };
        match prop.as_str() {
            "SUMMARY" => e.title = text_value(value),
            "LOCATION" => e.location = text_value(value),
            "UID" => e.uid = value.to_string(),
            "STATUS" => e.cancelled = value.to_lowercase().contains("cancel"),
            "RRULE" => e.rrule = Some(value.to_string()),
            "DTSTART" => {
                if let Some((t, all_day)) = parse_date(value, params, zones) {
                    e.start = Some(t);
                    e.all_day = all_day;
                }
            }
            "DTEND" => {
                if let Some((t, _)) = parse_date(value, params, zones) {
                    e.end = Some(t);
                }
            }
            "RECURRENCE-ID" => {
                if let Some((t, _)) = parse_date(value, params, zones) {
                    e.recurrence_id = Some(t);
                }
            }
            "EXDATE" => {
                for v in value.split(',') {
                    if let Some((t, _)) = parse_date(v, params, zones) {
                        e.exdates.insert(t);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Occurrence starts of a recurring event inside [from, to). Covers DAILY, WEEKLY (with BYDAY), MONTHLY and YEARLY with
/// INTERVAL, COUNT and UNTIL, as the old code did. Dates move in this PC's calendar, keeping the start's clock time.
fn expand(e: &Raw, from: i64, to: i64, zones: &HashMap<String, Zone>) -> Vec<i64> {
    let rule = rule_map(e.rrule.as_deref().unwrap_or(""));
    let freq = rule.get("FREQ").map_or("", String::as_str).to_string();
    let interval = rule
        .get("INTERVAL")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite() && *x >= 1.0)
        .map_or(1, |x| x.min(10_000.0) as i64); // capped: a feed must not overflow the date arithmetic
    let count = rule.get("COUNT").filter(|v| !v.is_empty()).and_then(|v| v.parse::<f64>().ok()).filter(|x| !x.is_nan()).map(|x| x as i64);
    let until = rule
        .get("UNTIL")
        .filter(|v| !v.is_empty())
        .and_then(|v| parse_date(v, "", zones))
        .map_or(i64::MAX, |(t, _)| t);
    let mut by_day: Vec<i64> = rule
        .get("BYDAY")
        .map(|s| {
            s.split(',')
                .filter_map(|d| {
                    let n = d.chars().count();
                    let tail: String = d.chars().skip(n.saturating_sub(2)).collect();
                    DAYS.iter().position(|x| *x == tail).map(|i| i as i64)
                })
                .collect()
        })
        .unwrap_or_default();
    by_day.sort_unstable();

    let start_local = e.start + local_offset_ms(e.start);
    let day0 = start_local.div_euclid(DAY);
    let tod = start_local.rem_euclid(DAY);
    let (y0, m0, d0) = civil_from_days(day0);
    let to_utc = |day: i64| civil_to_utc(day * DAY + tod, local_offset_ms);
    let dur = e.end - e.start;

    let mut out = Vec::new();
    let mut n = 0i64;
    let mut add = |t: i64| -> bool {
        if t > until || count.is_some_and(|c| n >= c) {
            return false;
        }
        n += 1;
        if t + dur > from && t < to && !e.exdates.contains(&t) {
            out.push(t);
        }
        t < to
    };
    if !matches!(freq.as_str(), "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY") {
        return out;
    }
    for i in 0..20_000i64 {
        let day = match freq.as_str() {
            "DAILY" => day0 + i * interval,
            "WEEKLY" => day0 + i * 7 * interval,
            _ => {
                let months = i * interval * if freq == "YEARLY" { 12 } else { 1 };
                let mi = y0 * 12 + (m0 - 1) + months;
                // A day past the month's end rolls into the next month, as JavaScript's Date does.
                days_from_civil(mi.div_euclid(12), mi.rem_euclid(12) + 1, 1) + d0 - 1
            }
        };
        if freq == "WEEKLY" && !by_day.is_empty() {
            // Each listed weekday of this week, in order, from the week of DTSTART.
            let week_start = day - weekday(day);
            let mut more = true;
            for wd in &by_day {
                let t = to_utc(week_start + wd);
                if t < e.start {
                    continue;
                }
                if !add(t) {
                    more = false;
                }
                if !more {
                    break;
                }
            }
            if !more {
                break;
            }
        } else if !add(to_utc(day)) {
            break;
        }
    }
    out
}

/// The events in [today, the day after tomorrow) on this PC's clock, as the agenda lists them, for the time `now`.
fn events_at(text: &str, now: i64) -> Vec<Event> {
    let lines = unfold(text);
    let zones = parse_zones(&lines);
    let raw = parse_events(&lines, &zones);
    let today = (now + local_offset_ms(now)).div_euclid(DAY);
    let midnight = |day: i64| civil_to_utc(day * DAY, local_offset_ms);
    let (from, to, tomorrow) = (midnight(today), midnight(today + 2), midnight(today + 1));

    // Moved or edited occurrences come as their own events; the series skips those dates.
    let mut moved: HashMap<&str, HashSet<i64>> = HashMap::new();
    for e in &raw {
        if let Some(rid) = e.recurrence_id {
            moved.entry(e.uid.as_str()).or_default().insert(rid);
        }
    }
    let mut events = Vec::new();
    for e in &raw {
        if e.cancelled {
            continue;
        }
        let series = e.rrule.is_some() && e.recurrence_id.is_none();
        let starts = if series {
            expand(e, from, to, &zones)
        } else if e.end > from && e.start < to {
            vec![e.start]
        } else {
            Vec::new()
        };
        for s in starts {
            if e.rrule.is_some() && moved.get(e.uid.as_str()).is_some_and(|m| m.contains(&s)) {
                continue;
            }
            events.push(Event {
                title: if e.title.is_empty() { "(No title)".to_string() } else { e.title.clone() },
                start: s,
                end: s + (e.end - e.start),
                all_day: e.all_day,
                location: e.location.clone(),
            });
        }
    }
    events.sort_by_key(|e| e.start);
    // Each day has its own bound: a busy today must not push tomorrow's events out of the list.
    let mut kept = Vec::new();
    let mut per_day = [0usize; 2];
    for e in events {
        let d = usize::from(e.start >= tomorrow);
        if per_day[d] < PER_DAY {
            per_day[d] += 1;
            kept.push(e);
        }
    }
    kept
}

/// Downloads the feed and parses it for `now`. None on any failure (the old code's error flag).
fn fetch(url: &str, now: i64) -> Option<Vec<Event>> {
    let res = http(true)?.get(url).timeout(Duration::from_secs(15)).send().ok()?;
    if !res.status().is_success() {
        return None;
    }
    // One byte past the limit is read, so an endless feed stops here.
    let mut buf = Vec::new();
    res.take(MAX_FEED + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_FEED {
        return None;
    }
    Some(events_at(&String::from_utf8_lossy(&buf), now))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local clock time as an epoch ms, the way the agenda reads it.
    fn local(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> i64 {
        civil_to_utc(civil_ms(y, mo, d, h, mi, 0), local_offset_ms)
    }

    fn feed(body: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}END:VCALENDAR\r\n")
    }

    /// A zone like Europe/London: +1 from the last Sunday of March, back to +0 at the last Sunday of October.
    const LONDON: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/London\r\n\
BEGIN:STANDARD\r\nDTSTART:19701025T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\n\
BEGIN:DAYLIGHT\r\nDTSTART:19700329T010000\r\nTZOFFSETFROM:+0000\r\nTZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\n\
END:VTIMEZONE\r\n";

    #[test]
    fn folded_lines_are_joined_and_garbage_is_skipped() {
        let lines = unfold("SUMMARY:Lun\r\n ch with\r\n\tDan\r\nnot a property\r\n:::\nX");
        assert_eq!(lines[0], "SUMMARY:Lunch withDan");
        assert_eq!(lines[1], "not a property");
        assert_eq!(parse_events(&lines, &HashMap::new()).len(), 0);
    }

    #[test]
    fn text_escapes_are_undone() {
        assert_eq!(text_value(r"Room 4\, floor 2\; \\ back\nnext\Nlast"), r"Room 4, floor 2; \ back next last");
        assert_eq!(text_value(&"x".repeat(300)).chars().count(), 200);
    }

    #[test]
    fn date_forms_parse() {
        assert_eq!(parse_civil("20260610"), Some((civil_ms(2026, 6, 10, 0, 0, 0), false, false)));
        assert_eq!(parse_civil("20260610T120000Z"), Some((civil_ms(2026, 6, 10, 12, 0, 0), true, true)));
        assert_eq!(parse_civil("20261310"), None);
        assert_eq!(parse_civil("2026-06-10"), None);
        assert_eq!(parse_civil("20260610T256000"), None);
    }

    #[test]
    fn tzid_uses_the_feed_zone_and_utc_offsets_match() {
        let zones = parse_zones(&unfold(&feed(LONDON)));
        assert!(zones.contains_key("Europe/London"));
        let summer = parse_date("20260701T100000", "TZID=Europe/London", &zones).expect("date").0;
        assert_eq!(summer, civil_ms(2026, 7, 1, 9, 0, 0));
        let winter = parse_date("20260110T100000", "TZID=Europe/London", &zones).expect("date").0;
        assert_eq!(winter, civil_ms(2026, 1, 10, 10, 0, 0));
        assert_eq!(utc_offset("+0530"), Some(19_800_000));
        assert_eq!(utc_offset("0100"), None);
    }

    #[test]
    fn nth_weekday_finds_the_last_sunday() {
        // 2026-03-29 and 2026-10-25 are the last Sundays of March and October 2026.
        assert_eq!(nth_weekday(2026, 3, -1, 0), days_from_civil(2026, 3, 29));
        assert_eq!(nth_weekday(2026, 10, -1, 0), days_from_civil(2026, 10, 25));
        assert_eq!(nth_weekday(2026, 6, 2, 1), days_from_civil(2026, 6, 8));
    }

    #[test]
    fn agenda_lists_today_and_tomorrow_only() {
        let now = local(2026, 6, 10, 10, 0);
        let body = concat!(
            "BEGIN:VEVENT\r\nUID:a\r\nSUMMARY:All day\r\nDTSTART;VALUE=DATE:20260610\r\nDTEND;VALUE=DATE:20260611\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:b\r\nSUMMARY:Utc\\, one\r\nDTSTART:20260610T120000Z\r\nDTEND:20260610T130000Z\r\nLOCATION:Café\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:c\r\nSUMMARY:London\r\nDTSTART;TZID=Europe/London:20260611T093000\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:d\r\nSTATUS:CANCELLED\r\nDTSTART:20260610T150000Z\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:e\r\nDTSTART:20260613T090000Z\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:f\r\nSUMMARY:Broken\r\nDTSTART:not-a-date\r\nEND:VEVENT\r\n",
        );
        let text = feed(&format!("{LONDON}{body}"));
        let ev = events_at(&text, now);
        let titles: Vec<&str> = ev.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, vec!["All day", "Utc, one", "London"]);
        assert!(ev[0].all_day && ev[0].start == local(2026, 6, 10, 0, 0));
        assert_eq!(ev[1].start, civil_ms(2026, 6, 10, 12, 0, 0));
        assert_eq!(ev[1].location, "Café");
        assert_eq!(ev[2].start, civil_ms(2026, 6, 11, 8, 30, 0));
    }

    #[test]
    fn daily_count_exdate_and_moved_occurrence() {
        let now = local(2026, 6, 10, 10, 0);
        let body = concat!(
            "BEGIN:VEVENT\r\nUID:s\r\nSUMMARY:Standup\r\nDTSTART:20260608T090000\r\nDTEND:20260608T091500\r\n",
            "RRULE:FREQ=DAILY;COUNT=5\r\nEXDATE:20260611T090000\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:m\r\nSUMMARY:Series\r\nDTSTART:20260608T080000\r\nRRULE:FREQ=DAILY;INTERVAL=1;UNTIL=20260610T235959\r\nEND:VEVENT\r\n",
        );
        let ev = events_at(&feed(body), now);
        let starts: Vec<(&str, i64)> = ev.iter().map(|e| (e.title.as_str(), e.start)).collect();
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert_eq!(starts[0], ("Series", local(2026, 6, 10, 8, 0)));
        assert_eq!(starts[1], ("Standup", local(2026, 6, 10, 9, 0)));
        assert_eq!(ev[1].end - ev[1].start, 15 * 60_000);
    }

    #[test]
    fn weekly_byday_and_a_moved_occurrence() {
        // 2026-06-08 is a Monday. Mondays and Thursdays from there: the 11th (Thursday) is tomorrow.
        let now = local(2026, 6, 10, 10, 0);
        let body = concat!(
            "BEGIN:VEVENT\r\nUID:w\r\nSUMMARY:Gym\r\nDTSTART:20260608T070000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO,TH\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:w\r\nSUMMARY:Gym moved\r\nRECURRENCE-ID:20260611T070000\r\nDTSTART:20260611T150000\r\nEND:VEVENT\r\n",
        );
        let ev = events_at(&feed(body), now);
        let got: Vec<(&str, i64)> = ev.iter().map(|e| (e.title.as_str(), e.start)).collect();
        assert_eq!(got, vec![("Gym moved", local(2026, 6, 11, 15, 0))]);
    }

    #[test]
    fn a_feed_with_no_events_is_empty() {
        assert!(events_at("", 0).is_empty());
        assert!(events_at("BEGIN:VEVENT\r\nEND:VEVENT\r\n", 0).is_empty());
    }

    // ---------- stored address ----------

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = now_ms();
        let dir = std::env::temp_dir().join(format!("gabay-cal-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// Electron's safeStorage layout for `url` with a synthetic key.
    fn electron_files(dir: &Path, url: &str, key: &[u8; 32]) {
        let nonce = [9u8; 12];
        let cipher = Aes256Gcm::new_from_slice(key).expect("key");
        let ct = cipher.encrypt(Nonce::from_slice(&nonce), url.as_bytes()).expect("encrypt");
        let mut blob = b"v10".to_vec();
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ct);
        std::fs::write(dir.join(CAL_FILE), blob).expect("write bin");
        let wrapped = dpapi_protect(key).expect("protect key");
        let mut enc = b"DPAPI".to_vec();
        enc.extend_from_slice(&wrapped);
        let local_state = json!({ "os_crypt": { "encrypted_key": base64::engine::general_purpose::STANDARD.encode(enc) } });
        std::fs::write(dir.join("Local State"), local_state.to_string()).expect("write state");
    }

    #[test]
    fn electron_form_opens_and_is_left_as_it_is() {
        let dir = temp_dir("electron");
        let key = [42u8; 32];
        let url = "https://calendar.example/feed.ics?token=synthetic";
        electron_files(&dir, url, &key);
        assert_eq!(load(&dir).as_deref(), Some(url));
        let kept = std::fs::read(dir.join(CAL_FILE)).expect("read bin");
        assert!(kept.starts_with(b"v10"));
        assert_eq!(load(&dir).as_deref(), Some(url));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_key_or_short_blob_opens_nothing() {
        let dir = temp_dir("wrongkey");
        electron_files(&dir, "https://x.example/a", &[1u8; 32]);
        let blob = std::fs::read(dir.join(CAL_FILE)).expect("read bin");
        assert!(decrypt_v10(&blob, &[2u8; 32]).is_none());
        assert!(decrypt_v10(b"v10short", &[1u8; 32]).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_url_validates_saves_and_forgets() {
        let dir = temp_dir("set");
        assert!(!set_url_in(&dir, "http://plain.example/a.ics"));
        assert!(!set_url_in(&dir, "not a url"));
        assert!(set_url_in(&dir, "  webcal://calendar.example/a.ics  "));
        assert_eq!(load(&dir).as_deref(), Some("https://calendar.example/a.ics"));
        assert!(set_url_in(&dir, ""));
        assert!(load(&dir).is_none());
        assert!(set_url_in(&dir, ""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
