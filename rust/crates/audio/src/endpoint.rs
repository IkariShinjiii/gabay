//! The default speaker's volume and the default mic's mute (the endpoint volume interface).
use windows::core::{Result, GUID};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eMultimedia, eRender, EDataFlow, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::{bad_arg, percent, percent_arg};

/// The default endpoint for a flow (eRender or eCapture), role eMultimedia as the helper always used.
pub(crate) fn endpoint(flow: EDataFlow) -> Result<IAudioEndpointVolume> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(flow, eMultimedia)?;
        dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
    }
}

/// `vol <0-100>`: sets the speaker level, unmutes it above zero, and answers with the new volume.
pub(crate) fn set_volume(arg: &str) -> Result<String> {
    let v = percent_arg(arg).ok_or_else(bad_arg)?;
    let ep = endpoint(eRender)?;
    let none = GUID::zeroed();
    unsafe {
        ep.SetMasterVolumeLevelScalar(v as f32 / 100.0, &none)?;
        if v > 0 {
            ep.SetMute(false, &none)?;
        }
    }
    volume_get()
}

/// `volget`: {"volume":N,"muted":bool} for the default speaker.
pub(crate) fn volume_get() -> Result<String> {
    let ep = endpoint(eRender)?;
    let level = unsafe { ep.GetMasterVolumeLevelScalar()? };
    let muted = unsafe { ep.GetMute()? }.as_bool();
    Ok(format!("{{\"volume\":{},\"muted\":{}}}", percent(level), muted))
}

/// `micget`: "true" or "false" for the default mic's mute, "null" when there is no mic.
pub(crate) fn mic_get() -> String {
    match endpoint(eCapture).and_then(|ep| unsafe { ep.GetMute() }) {
        Ok(m) => m.as_bool().to_string(),
        Err(_) => "null".to_string(),
    }
}

/// `micset mute|unmute`: anything but "mute" unmutes. Errors are ignored; the reply is the mic's state after.
pub(crate) fn mic_set(arg: &str) -> String {
    let none = GUID::zeroed();
    if let Ok(ep) = endpoint(eCapture) {
        let _ = unsafe { ep.SetMute(arg == "mute", &none) };
    }
    mic_get()
}
