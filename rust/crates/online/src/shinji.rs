//! Port of electron/shinji.ts (parseStatus, parseUsage, parseReply and the three requests). Never follows a redirect.
//! Only a loopback http address is ever called; the check is repeated here because `base` comes from settings.
use crate::{http, units};
use serde_json::{json, Value};
use std::time::Duration;

const STATUS_TIMEOUT: Duration = Duration::from_millis(2500);
const USAGE_TIMEOUT: Duration = Duration::from_millis(8000);
/// The agent tier can take minutes, so the wait is long.
const ASK_TIMEOUT: Duration = Duration::from_millis(200_000);
const PHASES: [&str; 4] = ["idle", "thinking", "done", "failed"];

/// Port of loopbackUrl: plain http to 127.0.0.1 or localhost, no credentials, path or query. Returns the origin.
fn loopback(raw: &str) -> Option<String> {
    if units(raw) > 60 {
        return None;
    }
    let u = url::Url::parse(raw).ok()?;
    let host = u.host_str()?;
    if u.scheme() != "http" || (host != "127.0.0.1" && host != "localhost") {
        return None;
    }
    let has = |s: Option<&str>| s.is_some_and(|v| !v.is_empty());
    if has(Some(u.username())) || has(u.password()) || has(u.query()) || has(u.fragment()) || u.path() != "/" {
        return None;
    }
    Some(match u.port() {
        Some(p) => format!("http://{host}:{p}"),
        None => format!("http://{host}"),
    })
}

fn count(x: Option<&Value>) -> i64 {
    match x.and_then(Value::as_f64) {
        Some(n) if n.is_finite() && (0.0..1e12).contains(&n) => n.floor() as i64,
        _ => 0,
    }
}

fn tier_of(x: Option<&Value>) -> Value {
    match x.and_then(Value::as_f64) {
        Some(n) if n == 1.0 || n == 2.0 || n == 3.0 => json!(n as i64),
        _ => Value::Null,
    }
}

/// A skill name: a lowercase letter, then up to 29 lowercase letters or hyphens.
fn skill_ok(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some('a'..='z')) && s.len() <= 30 && cs.all(|c| matches!(c, 'a'..='z' | '-'))
}

/// Validates the console's /api/status reply (untrusted data). None when it is not the Shinji OS shape.
pub(crate) fn parse_status(raw: &Value) -> Option<Value> {
    let phase = raw.get("phase").and_then(Value::as_str)?;
    if raw.get("v").and_then(Value::as_f64) != Some(1.0) || raw.get("ok") != Some(&Value::Bool(true)) || !PHASES.contains(&phase) {
        return None;
    }
    let skill = raw.get("skill").and_then(Value::as_str).filter(|s| skill_ok(s));
    Some(json!({
        "phase": phase,
        "tier": tier_of(raw.get("tier")),
        "skill": skill,
        "repos": count(raw.get("repos")),
        "uncommitted": count(raw.get("uncommitted")),
        "prs": count(raw.get("prs")),
        "nodes": count(raw.get("nodes")),
        "links": count(raw.get("links")),
    }))
}

/// Shinji OS sells with a license: a locked console still answers /api/status, with locked: true.
fn is_locked(raw: &Value) -> bool {
    raw.get("locked") == Some(&Value::Bool(true))
}

/// Validates /api/usage. None when absent (the console is in demo mode) or malformed.
pub(crate) fn parse_usage(raw: &Value) -> Option<Value> {
    let days = raw.get("days")?.as_array()?;
    let start = days.len().saturating_sub(7);
    let days: Vec<i64> = days[start..].iter().map(|d| count(d.get("tokens"))).collect();
    Some(json!({ "days": days, "total": count(raw.get("total")) }))
}

/// Validates /api/voice/ask. The reply is cut to 1000 characters.
pub(crate) fn parse_reply(raw: &Value) -> Option<Value> {
    let reply = raw.get("reply")?.as_str()?;
    let reply: String = reply.chars().take(1000).collect();
    Some(json!({ "reply": reply, "tier": tier_of(raw.get("tier")) }))
}

/// The console's answer as the page sees it: { state: 'ok', status } | busy | offline | locked.
pub fn status(base: &str) -> Value {
    let offline = json!({ "state": "offline" });
    let Some(base) = loopback(base) else { return offline };
    let Some(client) = http(false) else { return offline };
    let res = match client.get(format!("{base}/api/status")).timeout(STATUS_TIMEOUT).send() {
        Ok(r) => r,
        Err(e) => return json!({ "state": if e.is_timeout() { "busy" } else { "offline" } }),
    };
    if !res.status().is_success() {
        return offline;
    }
    let raw: Value = match res.json() {
        Ok(v) => v,
        Err(e) => return json!({ "state": if e.is_timeout() { "busy" } else { "offline" } }),
    };
    if is_locked(&raw) && parse_status(&raw).is_some() {
        return json!({ "state": "locked" });
    }
    match parse_status(&raw) {
        Some(s) => json!({ "state": "ok", "status": s }),
        None => offline,
    }
}

/// Tokens per day, or null.
pub fn usage(base: &str) -> Value {
    let Some(base) = loopback(base) else { return Value::Null };
    let Some(client) = http(false) else { return Value::Null };
    let Ok(res) = client.get(format!("{base}/api/usage")).timeout(USAGE_TIMEOUT).send() else { return Value::Null };
    if !res.status().is_success() {
        return Value::Null;
    }
    res.json::<Value>().ok().and_then(|v| parse_usage(&v)).unwrap_or(Value::Null)
}

/// A typed question to the router: { reply, tier } or null.
pub fn ask(base: &str, text: &str) -> Value {
    let Some(base) = loopback(base) else { return Value::Null };
    let Some(client) = http(false) else { return Value::Null };
    let Ok(res) = client
        .post(format!("{base}/api/voice/ask"))
        .header("content-type", "application/json")
        .json(&json!({ "text": text }))
        .timeout(ASK_TIMEOUT)
        .send()
    else {
        return Value::Null;
    };
    if !res.status().is_success() {
        return Value::Null;
    }
    res.json::<Value>().ok().and_then(|v| parse_reply(&v)).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_accepts_only_plain_local_http() {
        assert_eq!(loopback("http://127.0.0.1:3000").as_deref(), Some("http://127.0.0.1:3000"));
        assert_eq!(loopback("http://localhost:4000/").as_deref(), Some("http://localhost:4000"));
        for bad in [
            "https://127.0.0.1:3000",
            "http://example.com",
            "http://127.0.0.1.evil.com",
            "http://user:pw@127.0.0.1:3000",
            "http://127.0.0.1:3000/x",
            "http://127.0.0.1:3000/?a=1",
            "javascript:alert(1)",
            "",
        ] {
            assert!(loopback(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn status_is_validated_and_clamped() {
        let ok = json!({ "v": 1, "ok": true, "phase": "thinking", "tier": 2, "skill": "daily-brief", "repos": 11, "uncommitted": 4, "prs": 5, "nodes": 83, "links": 131 });
        assert_eq!(parse_status(&ok).unwrap(), json!({ "phase": "thinking", "tier": 2, "skill": "daily-brief", "repos": 11, "uncommitted": 4, "prs": 5, "nodes": 83, "links": 131 }));
        assert!(parse_status(&json!({ "v": 2, "ok": true, "phase": "idle" })).is_none());
        assert!(parse_status(&json!({ "v": 1, "ok": true, "phase": "exploding" })).is_none());
        assert!(parse_status(&json!("nope")).is_none());
        let odd = parse_status(&json!({ "v": 1, "ok": true, "phase": "idle", "tier": 9, "skill": "../../etc", "repos": -1, "prs": "x" })).unwrap();
        assert_eq!((odd["tier"].clone(), odd["skill"].clone(), odd["repos"].clone(), odd["prs"].clone()), (Value::Null, Value::Null, json!(0), json!(0)));
        assert!(is_locked(&json!({ "locked": true })));
        assert!(!is_locked(&json!({ "locked": "yes" })));
    }

    #[test]
    fn usage_keeps_last_seven_days() {
        let u = parse_usage(&json!({ "days": [{ "tokens": 1 }, { "tokens": 2 }, { "tokens": 3 }, { "tokens": 4 }, { "tokens": 5 }, { "tokens": 6 }, { "tokens": 7 }, { "tokens": 8 }], "total": 9 })).unwrap();
        assert_eq!(u, json!({ "days": [2, 3, 4, 5, 6, 7, 8], "total": 9 }));
        assert!(parse_usage(&json!({ "total": 1 })).is_none());
    }

    #[test]
    fn reply_is_cut_to_a_thousand_characters() {
        assert_eq!(parse_reply(&json!({ "reply": "hi", "tier": 1, "heard": "x" })).unwrap(), json!({ "reply": "hi", "tier": 1 }));
        assert!(parse_reply(&json!({ "tier": 1 })).is_none());
        let long = parse_reply(&json!({ "reply": "x".repeat(2000) })).unwrap();
        assert_eq!(long["reply"].as_str().unwrap().len(), 1000);
    }
}
