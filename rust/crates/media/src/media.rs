//! Now playing: the Windows media session the helper reads (GlobalSystemMediaTransportControls), and its commands.
use crate::util::{self, json_str};
use base64::Engine;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Props,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::DataReader;

/// Set once the session manager is up; the seek and media commands use it.
static MANAGER: OnceLock<Manager> = OnceLock::new();
/// Title and artist of the track the last art went out for: art is sent only when this changes.
static ART_KEY: Mutex<String> = Mutex::new(String::new());

/// The loop behind the `media` event lines. Sends a line when the reply changes, and checks every second (every 3 s while
/// a full-screen app is in front).
pub fn run_loop() {
    util::init_thread();
    let manager = loop {
        match Manager::RequestAsync().and_then(|op| wait!(op)) {
            Ok(m) => break m,
            Err(_) => std::thread::sleep(Duration::from_secs(10)),
        }
    };
    let _ = MANAGER.set(manager.clone());
    let mut last: Option<String> = None;
    loop {
        if let Ok(now) = media_json(&manager) {
            if last.as_deref() != Some(now.as_str()) {
                common::send(&format!("media {now}"));
                last = Some(now);
            }
        }
        let fs = common::FS_ACTIVE.load(Relaxed);
        std::thread::sleep(Duration::from_millis(if fs { 3000 } else { 1000 }));
    }
}

/// The current session, or None when there is none. Only the "no session" answer is None; a real error is passed on.
fn current_session(manager: &Manager) -> windows_core::Result<Option<Session>> {
    match manager.GetCurrentSession() {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.code().is_ok() => Ok(None), // a null session comes back as an empty error
        Err(e) => Err(e),
    }
}

/// The reply line for the current track, or Err when Windows couldn't say (nothing is sent then).
fn media_json(manager: &Manager) -> windows_core::Result<String> {
    let Some(session) = current_session(manager)? else {
        *ART_KEY.lock().unwrap_or_else(|e| e.into_inner()) = String::new();
        return Ok("null".to_owned());
    };
    let props = wait!(session.TryGetMediaPropertiesAsync()?)?;
    let timeline = session.GetTimelineProperties()?;
    let playing = session.GetPlaybackInfo()?.PlaybackStatus()? == PlaybackStatus::Playing;
    let title = props.Title()?.to_string();
    let artist = props.Artist()?.to_string();
    let app = session.SourceAppUserModelId()?.to_string();
    let duration = duration_seconds(timeline.StartTime()?.Duration, timeline.EndTime()?.Duration);
    let key = format!("{title}|{artist}");
    let mut art_key = ART_KEY.lock().unwrap_or_else(|e| e.into_inner());
    let art = if *art_key != key {
        *art_key = key;
        Some(thumbnail(&props).unwrap_or_default())
    } else {
        None
    };
    Ok(track_json(&title, &artist, &app, playing, duration, art.as_deref()))
}

/// The `media` line's JSON. Position is left out on purpose: a line goes out only when something a person would notice changes.
fn track_json(title: &str, artist: &str, app: &str, playing: bool, duration: f64, art: Option<&str>) -> String {
    let mut out = format!(
        "{{\"title\":{},\"artist\":{},\"app\":{},\"playing\":{playing},\"duration\":{duration}",
        json_str(Some(title)),
        json_str(Some(artist)),
        json_str(Some(app)),
    );
    if let Some(art) = art {
        out.push_str(&format!(",\"art\":{}", json_str(Some(art))));
    }
    out.push('}');
    out
}

/// Whole seconds, rounded half to even as Math.Round does.
fn duration_seconds(start_ticks: i64, end_ticks: i64) -> f64 {
    ((end_ticks - start_ticks) as f64 / 1e7).round_ties_even()
}

/// Where a seek lands: the timeline's start plus `seconds`, in 100 ns ticks.
fn seek_ticks(start_ticks: i64, seconds: f64) -> i64 {
    start_ticks.saturating_add((seconds.max(0.0) * 1e7) as i64)
}

/// The cover as "type;base64,...", or None when there is none or it is over 400 kB. Errors just mean no cover.
fn thumbnail(props: &Props) -> Option<String> {
    let thumb = props.Thumbnail().ok()?;
    let stream = wait!(thumb.OpenReadAsync().ok()?).ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 400_000 {
        return None;
    }
    let content_type = stream.ContentType().map(|t| t.to_string()).unwrap_or_else(|_| "image/png".to_owned());
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    wait!(reader.LoadAsync(size as u32).ok()?).ok()?;
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(format!("{};base64,{}", content_type, base64::engine::general_purpose::STANDARD.encode(&bytes)))
}

/// The `media toggle|next|prev` command. Anything but next or prev toggles play and pause, as before.
pub fn command(arg: &str) -> windows_core::Result<bool> {
    let Some(manager) = MANAGER.get() else { return Ok(false) };
    let Some(session) = current_session(manager)? else { return Ok(false) };
    let op = match arg {
        "next" => session.TrySkipNextAsync()?,
        "prev" => session.TrySkipPreviousAsync()?,
        _ => session.TryTogglePlayPauseAsync()?,
    };
    wait!(op)
}

/// The `seek` command: moves the playback position to `seconds` from the start of the timeline.
pub fn seek(seconds: f64) -> windows_core::Result<bool> {
    let Some(manager) = MANAGER.get() else { return Ok(false) };
    let Some(session) = current_session(manager)? else { return Ok(false) };
    let start = session.GetTimelineProperties()?.StartTime()?.Duration;
    wait!(session.TryChangePlaybackPositionAsync(seek_ticks(start, seconds))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_line_has_the_fields_in_order_and_art_only_when_given() {
        assert_eq!(
            track_json("T", "A", "app.id", true, 180.0, None),
            r#"{"title":"T","artist":"A","app":"app.id","playing":true,"duration":180}"#
        );
        assert_eq!(
            track_json("T", "A", "app", false, 0.0, Some("image/png;base64,AA==")),
            r#"{"title":"T","artist":"A","app":"app","playing":false,"duration":0,"art":"image/png;base64,AA=="}"#
        );
    }

    #[test]
    fn duration_rounds_half_to_even() {
        assert_eq!(duration_seconds(0, 25_000_000), 2.0); // 2.5 s
        assert_eq!(duration_seconds(0, 35_000_000), 4.0); // 3.5 s
        assert_eq!(duration_seconds(10_000_000, 1_910_000_000), 190.0);
    }

    #[test]
    fn seek_lands_after_the_timeline_start_and_never_before_it() {
        assert_eq!(seek_ticks(1_000, 2.0), 1_000 + 20_000_000);
        assert_eq!(seek_ticks(1_000, -5.0), 1_000);
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Read-only: prints whether a session exists, never its title, artist or app.
    #[test]
    #[ignore]
    fn media_session_shape() {
        crate::util::init_thread();
        let manager = Manager::RequestAsync().and_then(|op| wait!(op)).expect("session manager");
        let present = current_session(&manager).ok().flatten().is_some();
        println!("session present: {present}");
    }
}
