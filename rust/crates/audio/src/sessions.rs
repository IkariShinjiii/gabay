//! Per-app volume: the audio sessions the Windows volume mixer lists, one row per app.
use std::collections::HashSet;

use windows::core::{Interface, Result, GUID};
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionEnumerator,
    IAudioSessionManager2, IChannelAudioVolume, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::names::app_name;
use crate::{bad_arg, json_str, percent, percent_arg};

/// The sessions on the default speaker as (control, pid). Expired ones are left out; pid 0 is the system sounds session.
/// A session that can't be read is left out, so one odd session doesn't hide the rest.
fn sessions() -> Result<Vec<(IAudioSessionControl2, u32)>> {
    let en: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let dev = unsafe { en.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
    let mgr: IAudioSessionManager2 = unsafe { dev.Activate(CLSCTX_ALL, None)? };
    let se = unsafe { mgr.GetSessionEnumerator()? };
    let n = unsafe { se.GetCount()? };
    Ok((0..n).filter_map(|i| session_at(&se, i).ok().flatten()).collect())
}

fn session_at(se: &IAudioSessionEnumerator, i: i32) -> Result<Option<(IAudioSessionControl2, u32)>> {
    let s: IAudioSessionControl2 = unsafe { se.GetSession(i)?.cast()? };
    if unsafe { s.GetState()? } == AudioSessionStateExpired {
        return Ok(None);
    }
    // IsSystemSoundsSession returns S_OK for the system sounds session, which has no process.
    let pid = if unsafe { s.IsSystemSoundsSession() }.0 != 0 { unsafe { s.GetProcessId()? } } else { 0 };
    Ok(Some((s, pid)))
}

/// The loudest channel of a session. Sessions here take the per-channel interface, not the simple one.
fn channel_level(ctl: &IAudioSessionControl2) -> Result<f32> {
    let v: IChannelAudioVolume = ctl.cast()?;
    let n = unsafe { v.GetChannelCount()? };
    let mut max = 0f32;
    for i in 0..n {
        let c = unsafe { v.GetChannelVolume(i)? };
        if c > max {
            max = c;
        }
    }
    Ok(max)
}

/// `mixer`: [{"pid","name","path","volume"}], one row per app (the first session of each pid decides the level).
pub(crate) fn mixer() -> Result<String> {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (ctl, pid) in sessions()? {
        if !seen.insert(pid) {
            continue;
        }
        let level = channel_level(&ctl)?;
        let path = if pid == 0 { None } else { common::proc_path(pid) };
        let name = app_name(pid, path.as_deref());
        rows.push(format!(
            "{{\"pid\":{pid},\"name\":{},\"path\":{},\"volume\":{}}}",
            json_str(Some(&name)),
            json_str(path.as_deref()),
            percent(level)
        ));
    }
    Ok(format!("[{}]", rows.join(",")))
}

/// The two parts of `appvol`: a pid and a 0-100 level, split on single spaces as the C# helper did.
fn split_app_arg(arg: &str) -> Option<(u32, i32)> {
    let parts: Vec<&str> = arg.split(' ').collect();
    let (p, l) = (parts.first()?, parts.get(1)?);
    Some((p.trim().parse().ok()?, percent_arg(l)?))
}

/// `appvol <pid> <0-100>`: sets every channel of every session of that pid. False when the app has no session.
pub(crate) fn app_volume(arg: &str) -> Result<bool> {
    let (pid, percent) = split_app_arg(arg).ok_or_else(bad_arg)?;
    let level = percent as f32 / 100.0;
    let ctx = GUID::zeroed();
    let mut any = false;
    for (ctl, sp) in sessions()? {
        if sp != pid {
            continue;
        }
        let v: IChannelAudioVolume = ctl.cast()?;
        unsafe {
            let n = v.GetChannelCount()?;
            for i in 0..n {
                v.SetChannelVolume(i, level, &ctx)?;
            }
        }
        any = true;
    }
    Ok(any)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_argument_needs_a_pid_and_a_level() {
        assert_eq!(split_app_arg("123 50"), Some((123, 50)));
        assert_eq!(split_app_arg("123 500"), Some((123, 100)));
        assert_eq!(split_app_arg("123"), None);
        assert_eq!(split_app_arg("-1 50"), None);
        assert_eq!(split_app_arg("123  50"), None);
    }
}
