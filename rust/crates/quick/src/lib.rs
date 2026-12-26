//! The Controls tab: volume, brightness, radios, airplane mode, dark mode, keyboard layout, now playing.
//! Port of electron/quick.ts. The hidden PowerShell process is replaced by direct Windows calls (sys.rs), run on
//! one worker thread (worker.rs) that exits after 30 s without a request.
use common as _;
use serde_json::{json, Map, Value};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::Duration;
use worker::{Job, Media, MediaCmd, Radio, Reply, Req, Snap};

mod sys;
mod worker;

/// One request at a time, and the channel to the current worker (None when no worker is running).
static REQUEST: Mutex<Option<mpsc::Sender<Job>>> = Mutex::new(None);
/// The last good state, so a failed read keeps the tiles.
static LAST: Mutex<Option<Value>> = Mutex::new(None);
/// A request that has not answered by then is given up, and its worker with it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// QuickState (without `wifi`, which the app adds from online::wifi::connected). A failed part keeps its last good value.
pub fn get() -> Value {
    settle(request(Req::Get))
}

/// The last get(), or null.
pub fn peek() -> Value {
    lock(&LAST).clone().unwrap_or(Value::Null)
}

/// 'volume' or 'brightness', 0 to 100.
pub fn slide(kind: &str, value: f64) {
    let Some((req, key, shown)) = slide_plan(kind, value) else { return };
    // The reply is only an acknowledgement. The tile shows the dragged value either way, as it always did.
    request(req);
    if let Some(Value::Object(o)) = lock(&LAST).as_mut() {
        o.insert(key.to_string(), shown);
    }
}

/// A QuickAction, validated here; then the state afterwards, as get().
pub fn set(action: &Value) -> Value {
    settle(request(action_req(action).unwrap_or(Req::Get)))
}

/// The fixed ms-settings address for a SettingsKey, or None.
pub fn settings_page(key: &str) -> Option<&'static str> {
    Some(match key {
        "energy" => "ms-settings:batterysaver",
        "airplane" => "ms-settings:network-airplanemode",
        "wifi" => "ms-settings:network-wifi",
        "notifyaccess" => "ms-settings:privacy-notifications",
        "accessibility" => "ms-settings:easeofaccess",
        "display" => "ms-settings:display",
        "colors" => "ms-settings:colors",
        "captions" => "ms-settings:easeofaccess-closedcaptioning",
        "hotspot" => "ms-settings:network-mobilehotspot",
        "nearby" => "ms-settings:crossdevice",
        "cast" => "ms-settings-connectabledevices:devicediscovery",
        "sound" => "ms-settings:sound",
        "notifications" => "ms-settings:notifications",
        "network" => "ms-settings:network-wifi",
        "bluetooth" => "ms-settings:bluetooth",
        "nightlight" => "ms-settings:nightlight",
        "appsfeatures" => "ms-settings:appsfeatures",
        "windowsupdate" => "ms-settings:windowsupdate",
        "settings" => "ms-settings:",
        _ => return None,
    })
}

/// Where magnifier, narrator or osk is in System32, or None. To be opened through the shell: these three carry the
/// uiAccess flag, so Windows refuses to start them as a plain child process (error 740).
pub fn tool_path(key: &str) -> Option<String> {
    let exe = match key {
        "magnifier" => "magnify.exe",
        "narrator" => "narrator.exe",
        "osk" => "osk.exe",
        _ => return None,
    };
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    Some(format!("{root}\\System32\\{exe}"))
}

/// Sends one request to the worker and waits for its reply. None when it timed out or the worker is gone.
fn request(req: Req) -> Option<Reply> {
    let mut slot = lock(&REQUEST);
    let (tx, rx) = mpsc::channel();
    let mut job = Job { req, reply: tx };
    for _ in 0..2 {
        if slot.is_none() {
            *slot = worker::spawn();
        }
        let sender = slot.as_ref()?;
        match sender.send(job) {
            Ok(()) => {
                return match rx.recv_timeout(REQUEST_TIMEOUT) {
                    Ok(reply) => Some(reply),
                    // A worker that missed its deadline is wedged; its late answer must not reach the next request.
                    Err(_) => {
                        *slot = None;
                        None
                    }
                };
            }
            // The worker has stopped (idle): start a fresh one and send the same request again.
            Err(mpsc::SendError(back)) => {
                *slot = None;
                job = back;
            }
        }
    }
    None
}

/// Turns the worker's reply into a state. A failed read (timeout, dead worker, or a slider acknowledgement) keeps the
/// last good values and tries again on the next poll, rather than wiping the tiles.
fn settle(reply: Option<Reply>) -> Value {
    settle_in(&mut lock(&LAST), reply)
}

fn settle_in(last: &mut Option<Value>, reply: Option<Reply>) -> Value {
    match reply {
        Some(Reply::Snap(s)) => {
            let v = state(&s);
            *last = Some(v.clone());
            v
        }
        _ => last.clone().unwrap_or_else(|| state(&Snap::default())),
    }
}

/// The action's command, or None when it is not a valid action (the caller then reads the state).
fn action_req(a: &Value) -> Option<Req> {
    Some(match a.get("kind")?.as_str()? {
        "volume" => Req::Vol(level(a)?),
        "brightness" => Req::Bright(level(a)?),
        "mute" => Req::Mute,
        "airplane" => Req::Airplane,
        "dark" => Req::Dark(a.get("on")?.as_bool()?),
        "media" => Req::Media(match a.get("command")?.as_str()? {
            "toggle" => MediaCmd::Toggle,
            "next" => MediaCmd::Next,
            "prev" => MediaCmd::Prev,
            _ => return None,
        }),
        "radio" => Req::Radio(
            match a.get("radio")?.as_str()? {
                "wifi" => Radio::Wifi,
                "bluetooth" => Radio::Bluetooth,
                _ => return None,
            },
            a.get("on")?.as_bool()?,
        ),
        _ => return None,
    })
}

/// A finite number from the action's value, clamped to 0 to 100 and rounded.
fn level(a: &Value) -> Option<u8> {
    let v = a.get("value")?.as_f64()?;
    v.is_finite().then(|| v.clamp(0.0, 100.0).round() as u8)
}

/// For a slider drag: the command, the state key it changes, and the value the tile shows.
fn slide_plan(kind: &str, value: f64) -> Option<(Req, &'static str, Value)> {
    if !value.is_finite() {
        return None;
    }
    let v = value.clamp(0.0, 100.0).round() as u8;
    match kind {
        "volume" => Some((Req::Svol(v), "volume", json!(f64::from(v) / 100.0))),
        "brightness" => Some((Req::Sbright(v), "brightness", json!(v))),
        _ => None,
    }
}

/// The QuickState JSON. Null or empty when a part is unavailable.
fn state(s: &Snap) -> Value {
    let mut radios = Map::new();
    if let Some(on) = s.wifi {
        radios.insert("wifi".into(), on.into());
    }
    if let Some(on) = s.bluetooth {
        radios.insert("bluetooth".into(), on.into());
    }
    json!({
        "volume": s.volume,
        "muted": s.muted,
        "brightness": s.brightness,
        "layout": s.layout,
        "radios": radios,
        "airplane": s.airplane,
        "audioName": s.audio_name.as_deref().map(audio_name),
        "dark": s.dark,
        "media": s.media.as_ref().map(media),
    })
}

/// "Speakers" from "Speakers (Realtek(R) Audio)": the driver name in parentheses is dropped. An empty result keeps the name.
fn audio_name(name: &str) -> String {
    let trimmed = name.trim_end();
    let short = match trimmed.strip_suffix(')').and_then(|_| name.find('(')) {
        Some(i) => name[..i].trim_end(),
        None => name,
    };
    if short.is_empty() {
        name.to_string()
    } else {
        short.to_string()
    }
}

fn media(m: &Media) -> Value {
    json!({
        "title": m.title,
        "artist": m.artist,
        "playing": m.playing,
        "position": m.position,
        "duration": m.duration,
        "updated": m.updated,
        "art": m.art,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_keys_map_to_fixed_pages() {
        assert_eq!(settings_page("wifi"), Some("ms-settings:network-wifi"));
        assert_eq!(settings_page("settings"), Some("ms-settings:"));
        assert_eq!(settings_page("ms-settings:sound"), None);
        assert_eq!(settings_page(""), None);
    }

    #[test]
    fn unknown_tool_is_refused_without_starting_anything() {
        assert!(tool_path("cmd").is_none());
        assert!(tool_path("../magnify").is_none());
        assert!(tool_path("osk").is_some_and(|p| std::path::Path::new(&p).is_file()));
    }

    #[test]
    fn valid_actions_map_to_commands() {
        assert!(matches!(action_req(&json!({"kind": "volume", "value": 150})), Some(Req::Vol(100))));
        assert!(matches!(action_req(&json!({"kind": "brightness", "value": -3.4})), Some(Req::Bright(0))));
        assert!(matches!(action_req(&json!({"kind": "brightness", "value": 49.5})), Some(Req::Bright(50))));
        assert!(matches!(action_req(&json!({"kind": "mute"})), Some(Req::Mute)));
        assert!(matches!(action_req(&json!({"kind": "airplane"})), Some(Req::Airplane)));
        assert!(matches!(action_req(&json!({"kind": "dark", "on": false})), Some(Req::Dark(false))));
        assert!(matches!(action_req(&json!({"kind": "media", "command": "prev"})), Some(Req::Media(MediaCmd::Prev))));
        assert!(matches!(
            action_req(&json!({"kind": "radio", "radio": "bluetooth", "on": true})),
            Some(Req::Radio(Radio::Bluetooth, true))
        ));
    }

    #[test]
    fn invalid_actions_are_refused() {
        assert!(action_req(&json!({"kind": "volume", "value": "50"})).is_none());
        assert!(action_req(&json!({"kind": "volume"})).is_none());
        assert!(action_req(&json!({"kind": "dark", "on": "yes"})).is_none());
        assert!(action_req(&json!({"kind": "media", "command": "stop"})).is_none());
        assert!(action_req(&json!({"kind": "radio", "radio": "cellular", "on": true})).is_none());
        assert!(action_req(&json!({"kind": "shutdown"})).is_none());
        assert!(action_req(&json!("volume")).is_none());
    }

    #[test]
    fn slider_plan_clamps_and_ignores_other_kinds() {
        let (req, key, shown) = slide_plan("volume", 42.6).expect("volume");
        assert!(matches!(req, Req::Svol(43)));
        assert_eq!(key, "volume");
        assert_eq!(shown, json!(0.43));
        assert!(matches!(slide_plan("brightness", 200.0), Some((Req::Sbright(100), "brightness", _))));
        assert!(slide_plan("brightness", f64::NAN).is_none());
        assert!(slide_plan("mute", 10.0).is_none());
    }

    #[test]
    fn audio_name_drops_the_driver_part() {
        assert_eq!(audio_name("Speakers (Realtek(R) Audio)"), "Speakers");
        assert_eq!(audio_name("Speakers"), "Speakers");
        assert_eq!(audio_name("(Only a driver)"), "(Only a driver)");
        assert_eq!(audio_name("Headset (USB) "), "Headset");
    }

    #[test]
    fn failed_read_keeps_the_last_good_state() {
        let mut last = None;
        let snap = Snap { layout: "ENG US".into(), volume: Some(0.5), ..Snap::default() };
        let first = settle_in(&mut last, Some(Reply::Snap(Box::new(snap))));
        assert_eq!(first["layout"], "ENG US");
        assert_eq!(settle_in(&mut last, None), first);
        assert_eq!(settle_in(&mut last, Some(Reply::Failed)), first);
        assert_eq!(settle_in(&mut last, Some(Reply::Ack)), first);
    }

    #[test]
    fn no_good_read_yet_gives_empty_tiles() {
        let v = settle_in(&mut None, None);
        assert_eq!(v["volume"], Value::Null);
        assert_eq!(v["radios"], json!({}));
        assert_eq!(v["media"], Value::Null);
        assert!(v.get("wifi").is_none());
    }

    fn shape(v: &Value) -> &'static str {
        match v {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    /// Read-only: calls get() and prints the shape of each field, never a value.
    #[test]
    #[ignore]
    fn live_get_prints_shapes_only() {
        let v = get();
        let o = v.as_object().expect("object");
        for (k, val) in o {
            println!("{k}: {}", shape(val));
        }
        if let Some(r) = o["radios"].as_object() {
            println!("radios keys: {}", r.len());
        }
        if let Some(m) = o["media"].as_object() {
            for (k, val) in m {
                println!("media.{k}: {}", shape(val));
            }
        }
    }
}
