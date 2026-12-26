//! Port of electron/weather.ts. Open-Meteo: only the typed city and its coordinates leave this PC.
use crate::{civil_ms, http, js_round, local_offset_ms, lock, units};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REFRESH_MS: i64 = 15 * 60_000; // shorter than the app's 20-minute tick
const TEN_S: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct Weather {
    place: String,
    temp: i64,
    code: i64,
    day: bool,
    high: i64,
    low: i64,
    rise: Option<i64>,
    set: Option<i64>,
    at: i64,
}

/// The last forecast, for one place only: another place's weather is never shown.
static CACHE: Mutex<Option<(String, Weather)>> = Mutex::new(None);

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// { name, lat, lon } or null.
pub fn find_place(city: &str) -> Value {
    place(city).unwrap_or(Value::Null)
}

fn place(city: &str) -> Option<Value> {
    let q = city.trim();
    if q.is_empty() || units(city) > 100 {
        return None;
    }
    let url = url::Url::parse_with_params(
        "https://geocoding-api.open-meteo.com/v1/search",
        &[("count", "1"), ("language", "en"), ("format", "json"), ("name", q)],
    )
    .ok()?;
    let res = http(true)?.get(url.as_str()).timeout(TEN_S).send().ok()?;
    if !res.status().is_success() {
        return None;
    }
    let r: Value = res.json().ok()?;
    let p = r.get("results")?.get(0)?;
    let lat = p.get("latitude")?.as_f64()?;
    let lon = p.get("longitude")?.as_f64()?;
    let name: Vec<&str> = ["name", "country"]
        .iter()
        .filter_map(|k| p.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .collect();
    let name: String = name.join(", ").chars().take(80).collect();
    Some(json!({ "name": name, "lat": lat, "lon": lon }))
}

/// "2026-11-14T05:42" in the place's clock (offset from Open-Meteo) -> minutes since midnight on this PC's clock.
fn clock_minutes(iso: &str, offset_sec: i64) -> Option<i64> {
    let b = iso.as_bytes();
    if b.len() < 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| iso.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 {
        return None;
    }
    let at = civil_ms(y, mo, d, h, mi, 0) - offset_sec * 1000;
    Some((at + local_offset_ms(at)).rem_euclid(DAY_MS) / 60_000)
}
const DAY_MS: i64 = 86_400_000;

fn to_value(w: &Weather) -> Value {
    let mut v = json!({
        "place": w.place, "temp": w.temp, "code": w.code, "day": w.day,
        "high": w.high, "low": w.low, "at": w.at
    });
    if let Some(r) = w.rise {
        v["rise"] = json!(r);
    }
    if let Some(s) = w.set {
        v["set"] = json!(s);
    }
    v
}

fn fetch(place_name: &str, lat: f64, lon: f64) -> Option<Weather> {
    let url = url::Url::parse_with_params(
        "https://api.open-meteo.com/v1/forecast",
        &[
            ("latitude", lat.to_string()),
            ("longitude", lon.to_string()),
            ("current", "temperature_2m,weather_code,is_day".to_string()),
            ("daily", "temperature_2m_max,temperature_2m_min,sunrise,sunset".to_string()),
            ("timezone", "auto".to_string()),
            ("forecast_days", "1".to_string()),
        ],
    )
    .ok()?;
    let res = http(true)?.get(url.as_str()).timeout(TEN_S).send().ok()?;
    if !res.status().is_success() {
        return None;
    }
    let r: Value = res.json().ok()?;
    let cur = r.get("current")?;
    let temp = cur.get("temperature_2m")?.as_f64()?;
    let daily = r.get("daily");
    let day_num = |k: &str| daily.and_then(|d| d.get(k)).and_then(|a| a.get(0)).and_then(Value::as_f64);
    let day_str = |k: &str| daily.and_then(|d| d.get(k)).and_then(|a| a.get(0)).and_then(Value::as_str);
    // Without an offset in the answer, assume the place is on this PC's clock.
    let offset = match r.get("utc_offset_seconds").and_then(Value::as_f64) {
        Some(o) => o as i64,
        None => local_offset_ms(now_ms()) / 1000,
    };
    Some(Weather {
        place: place_name.to_string(),
        temp: js_round(temp),
        code: cur.get("weather_code").and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(0.0) as i64,
        // Only an explicit 0 means night, as in the old code.
        day: cur.get("is_day").and_then(Value::as_f64) != Some(0.0),
        high: js_round(day_num("temperature_2m_max").unwrap_or(temp)),
        low: js_round(day_num("temperature_2m_min").unwrap_or(temp)),
        rise: day_str("sunrise").and_then(|s| clock_minutes(s, offset)),
        set: day_str("sunset").and_then(|s| clock_minutes(s, offset)),
        at: now_ms(),
    })
}

/// Weather or null. Cached for 15 minutes; on a failed fetch the last forecast for this same place is shown again.
pub fn get(name: &str, lat: f64, lon: f64) -> Value {
    if !(lat.is_finite() && lon.is_finite()) {
        return Value::Null;
    }
    let key = format!("{lat},{lon}");
    let mut cache = lock(&CACHE);
    let same = cache.as_ref().filter(|(k, _)| *k == key).map(|(_, w)| w.clone());
    if let Some(w) = &same {
        if now_ms() - w.at < REFRESH_MS {
            return to_value(w);
        }
    }
    match fetch(name, lat, lon) {
        Some(w) => {
            let v = to_value(&w);
            *cache = Some((key, w));
            v
        }
        None => same.as_ref().map_or(Value::Null, to_value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_minutes_moves_the_place_clock_to_this_pc() {
        // 05:42 at UTC+0 is 05:42 UTC; the minutes come out in this PC's clock.
        let utc = clock_minutes("2026-11-14T05:42", 0).unwrap();
        let shifted = clock_minutes("2026-11-14T05:42", 3600).unwrap();
        assert_eq!((utc - shifted).rem_euclid(1440), 60);
        assert!(clock_minutes("2026-11-14", 0).is_none());
        assert!(clock_minutes("2026-13-14T05:42", 0).is_none());
        assert!(clock_minutes("garbage that is long enough", 0).is_none());
    }

    #[test]
    fn value_keeps_sun_times_only_when_present() {
        let w = Weather { place: "X".into(), temp: 3, code: 0, day: true, high: 4, low: 1, rise: None, set: Some(1000), at: 5 };
        let v = to_value(&w);
        assert!(v.get("rise").is_none());
        assert_eq!(v["set"], 1000);
    }

    /// Read-only, one request each to Open-Meteo, with a generic city. Run with --ignored.
    #[test]
    #[ignore]
    fn live_london_forecast() {
        let p = find_place("London");
        assert!(p.get("lat").is_some_and(Value::is_f64), "no place: {p}");
        let w = get(p["name"].as_str().unwrap_or(""), p["lat"].as_f64().unwrap_or(0.0), p["lon"].as_f64().unwrap_or(0.0));
        assert!(w.get("temp").is_some_and(Value::is_i64), "no weather: {w}");
    }
}
