//! Windows notifications: new toasts only, text never kept past the line that carries it. Access depends on the PC's
//! privacy settings, so it is reported and re-checked (every 10 s while blocked, every 30 s while allowed).
use crate::util::{self, json_str};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

static NOTES_ON: AtomicBool = AtomicBool::new(false);
/// Notification id -> its app's id only, never text. Cleared when it grows past 80 entries.
static APPS: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);

/// The loop behind the `note` and `noteaccess` lines.
pub fn run_loop() {
    util::init_thread();
    let listener = match UserNotificationListener::Current() {
        Ok(l) => l,
        Err(_) => {
            common::send("noteaccess Unavailable");
            return;
        }
    };
    let mut seen: HashSet<u32> = HashSet::new();
    let mut primed = false; // what was already there when notes turned on is old news
    let mut access: Option<String> = None;
    let mut tick = 0u32;
    loop {
        // The access check runs on every pass while blocked, and every 25th pass while allowed.
        let check_access = access.as_deref() != Some("Allowed") || {
            let t = tick;
            tick = tick.wrapping_add(1);
            t % 25 == 0
        };
        if check_access {
            let status = access_name(&listener);
            if access.as_deref() != Some(status.as_str()) {
                common::send(&format!("noteaccess {status}"));
                access = Some(status);
                primed = false;
                seen.clear();
            }
        }
        if access.as_deref() != Some("Allowed") {
            std::thread::sleep(Duration::from_secs(10));
            continue;
        }
        if !NOTES_ON.load(Relaxed) {
            primed = false;
            seen.clear();
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        if let Ok(now) = check(&listener, primed, &seen) {
            seen = now;
            primed = true;
        }
        // Windows has no event for new toasts, so this asks: every 2 s while someone is at the PC, every 5 s when
        // they've been away a minute or a full-screen app is in front (toasts don't show then).
        let fs = common::FS_ACTIVE.load(Relaxed);
        std::thread::sleep(Duration::from_secs(if fs || util::idle_ms() > 60_000 { 5 } else { 2 }));
    }
}

/// The access status as the helper has always named it.
fn access_name(listener: &UserNotificationListener) -> String {
    match listener.GetAccessStatus() {
        Ok(s) if s == UserNotificationListenerAccessStatus::Unspecified => "Unspecified".to_owned(),
        Ok(s) if s == UserNotificationListenerAccessStatus::Allowed => "Allowed".to_owned(),
        Ok(s) if s == UserNotificationListenerAccessStatus::Denied => "Denied".to_owned(),
        Ok(s) => s.0.to_string(),
        Err(_) => "Unavailable".to_owned(),
    }
}

/// Sends the toasts that are new since the last pass and returns the ids on screen now. A failed list changes nothing.
fn check(listener: &UserNotificationListener, primed: bool, seen: &HashSet<u32>) -> windows_core::Result<HashSet<u32>> {
    let list = wait!(listener.GetNotificationsAsync(NotificationKinds::Toast)?)?;
    let mut now = HashSet::new();
    for i in 0..list.Size()? {
        let n = list.GetAt(i)?;
        let id = n.Id()?;
        now.insert(id);
        if !primed || seen.contains(&id) {
            continue;
        }
        let app_info = n.AppInfo().ok();
        let app = app_info
            .as_ref()
            .and_then(|a| a.DisplayInfo().ok())
            .and_then(|d| d.DisplayName().ok())
            .map(|s| s.to_string());
        if let Some(aumid) = app_info.as_ref().and_then(|a| a.AppUserModelId().ok()) {
            remember(id, aumid.to_string());
        }
        let (title, body) = texts(&n);
        if title.is_none() && body.is_none() {
            continue;
        }
        common::send(&note_line(id, app.as_deref(), title.as_deref(), body.as_deref()));
    }
    Ok(now)
}

/// The notification's first text line is its title; the rest, joined by spaces, its body.
fn texts(n: &UserNotification) -> (Option<String>, Option<String>) {
    let Ok(binding) = n
        .Notification()
        .and_then(|x| x.Visual())
        .and_then(|v| v.GetBinding(&KnownNotificationBindings::ToastGeneric()?))
    else {
        return (None, None);
    };
    let Ok(elements) = binding.GetTextElements() else { return (None, None) };
    let count = elements.Size().unwrap_or(0);
    let text = |i: u32| elements.GetAt(i).ok().and_then(|e| e.Text().ok()).map(|s| s.to_string());
    let title = if count > 0 { text(0) } else { None };
    let body = (count > 1).then(|| (1..count).map(|i| text(i).unwrap_or_default()).collect::<Vec<_>>().join(" "));
    (title, body)
}

fn remember(id: u32, aumid: String) {
    let mut apps = APPS.lock().unwrap_or_else(|e| e.into_inner());
    let map = apps.get_or_insert_with(HashMap::new);
    if map.len() > 80 {
        map.clear();
    }
    map.insert(id, aumid);
}

/// The `note` line's JSON.
fn note_line(id: u32, app: Option<&str>, title: Option<&str>, body: Option<&str>) -> String {
    format!(
        "note {{\"id\":{id},\"app\":{},\"title\":{},\"body\":{}}}",
        json_str(app),
        json_str(title),
        json_str(body)
    )
}

/// An app id made only of the characters app ids use, so nothing else can reach the command line.
fn valid_app_id(s: &str) -> bool {
    (1..=200).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'!' | b'-'))
}

/// The `notes on|off` command.
pub fn set_on(on: bool) {
    NOTES_ON.store(on, Relaxed);
}

/// The `notedismiss <id>` command: removes the notification from Windows.
pub fn dismiss(id: u32) -> bool {
    UserNotificationListener::Current().and_then(|l| l.RemoveNotification(id)).is_ok()
}

/// The `noteopen <id>` command: opens the app the notification came from.
pub fn open(id: u32) -> bool {
    let aumid = APPS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&id).cloned());
    let Some(aumid) = aumid.filter(|a| valid_app_id(a)) else { return false };
    std::process::Command::new("explorer.exe").arg(format!("shell:AppsFolder\\{aumid}")).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_line_has_the_four_fields() {
        assert_eq!(
            note_line(7, Some("App"), Some("Hi"), None),
            r#"note {"id":7,"app":"App","title":"Hi","body":null}"#
        );
    }

    #[test]
    fn app_ids_are_checked_like_the_helper_regex() {
        assert!(valid_app_id("Microsoft.Windows.Explorer"));
        assert!(valid_app_id("Some_App!x-1"));
        assert!(!valid_app_id(""));
        assert!(!valid_app_id("a b"));
        assert!(!valid_app_id("a\\b"));
        assert!(!valid_app_id("abc\n"));
        assert!(!valid_app_id(&"a".repeat(201)));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Read-only: prints the access status only, never a notification.
    #[test]
    #[ignore]
    fn notes_access_status() {
        crate::util::init_thread();
        let listener = UserNotificationListener::Current().expect("listener");
        println!("access: {}", access_name(&listener));
    }
}
