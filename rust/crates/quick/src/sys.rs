//! Direct Windows calls behind the Controls tab. Each function is one read or one write and returns its error;
//! the caller decides what a failed part means (a null tile, not a failed snapshot).
// The radio manager's methods keep Windows' own names, so the vtable declaration reads like the header.
#![allow(non_snake_case)]
use crate::worker::{MediaCmd, Radio};
use std::ffi::c_void;
use std::ptr;
use windows::core::{w, IUnknown, IUnknown_Vtbl, BSTR, GUID, HRESULT, PCWSTR, Result as WinResult};
use windows::Devices::Radios::{Radio as WinRadio, RadioKind, RadioState};
use windows::Foundation::TimeSpan;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
pub use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as SessionManager;
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_FAIL, LPARAM, WPARAM};
use windows::Win32::Globalization::{GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SISO639LANGNAME2};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD,
    RRF_RT_REG_DWORD,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY,
    WBEM_GENERIC_FLAG_TYPE,
};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_I4, VT_UI1};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

/// Album art larger than this is dropped, as the old helper did.
const MAX_ART: u64 = 400_000;
/// WMI calls wait this long at most; the request timeout is the outer limit.
const WMI_WAIT_MS: i32 = 5_000;
/// 100-ns ticks from 1601-01-01 (Windows) to 1970-01-01 (Unix).
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
const RADIO_MANAGEMENT: GUID = GUID::from_u128(0x581333f6_28db_41be_bc7a_ff201f12f3f6);
const THEME_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

/// Joins this thread to the multithreaded COM and WinRT apartments. A mode someone else already set is kept.
pub struct Apartments {
    com: bool,
    ro: bool,
}

impl Apartments {
    pub fn enter() -> Self {
        // SAFETY: plain initialisation of the calling thread; the result says whether we must undo it.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        // SAFETY: as above, for WinRT.
        let ro = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
        Self { com, ro }
    }
}

impl Drop for Apartments {
    fn drop(&mut self) {
        // SAFETY: undoes only what enter() initialised.
        unsafe {
            if self.ro {
                RoUninitialize();
            }
            if self.com {
                CoUninitialize();
            }
        }
    }
}

fn fail() -> windows::core::Error {
    windows::core::Error::from(E_FAIL)
}

// ---- Volume and mute (IAudioEndpointVolume on the default output) ----

fn default_endpoint() -> WinResult<IMMDevice> {
    // SAFETY: COM calls on objects created here; they are released when they go out of scope.
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        en.GetDefaultAudioEndpoint(eRender, eMultimedia)
    }
}

fn endpoint_volume() -> WinResult<IAudioEndpointVolume> {
    let dev = default_endpoint()?;
    // SAFETY: activates the endpoint-volume interface on the device above.
    unsafe { dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }
}

pub fn get_volume() -> WinResult<f32> {
    let v = endpoint_volume()?;
    // SAFETY: read-only call on a live interface.
    unsafe { v.GetMasterVolumeLevelScalar() }
}

pub fn set_volume(level: f32) -> WinResult<()> {
    let v = endpoint_volume()?;
    // SAFETY: a null event context is allowed by the API.
    unsafe { v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), ptr::null()) }
}

pub fn get_mute() -> WinResult<bool> {
    let v = endpoint_volume()?;
    // SAFETY: read-only call on a live interface.
    unsafe { v.GetMute().map(|b| b.as_bool()) }
}

pub fn set_mute(on: bool) -> WinResult<()> {
    let v = endpoint_volume()?;
    // SAFETY: a null event context is allowed by the API.
    unsafe { v.SetMute(on, ptr::null()) }
}

/// The default output's friendly name, e.g. "Speakers (Realtek(R) Audio)".
pub fn audio_name() -> WinResult<String> {
    let dev = default_endpoint()?;
    // SAFETY: the property store and the variant are released before returning.
    unsafe {
        let store: IPropertyStore = dev.OpenPropertyStore(STGM_READ)?;
        let mut value = store.GetValue(&PKEY_Device_FriendlyName)?;
        let text = PropVariantToStringAlloc(&value);
        let _ = PropVariantClear(&mut value);
        let text = text?;
        let name = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0 as *const c_void));
        Ok(name)
    }
}

// ---- Keyboard layout of the focused window ----

/// "ENG US" from a culture name and its ISO 639-2 code: the text the taskbar shows.
fn layout_text(culture: &str, iso3: &str) -> String {
    let region = if culture.contains('-') { culture.rsplit('-').next().unwrap_or("") } else { "" };
    format!("{} {}", iso3.to_uppercase(), region.to_uppercase()).trim().to_string()
}

pub fn layout() -> WinResult<String> {
    // SAFETY: read-only calls; the foreground window may be null, which gives thread 0 and fails below.
    let lcid = unsafe {
        let tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (GetKeyboardLayout(tid).0 as usize & 0xFFFF) as u32
    };
    if lcid == 0 {
        return Err(fail());
    }
    let mut name = [0u16; 85];
    // SAFETY: the buffer is 85 UTF-16 units, the largest locale name.
    let n = unsafe { LCIDToLocaleName(lcid, Some(&mut name), 0) };
    if n < 2 {
        return Err(fail());
    }
    let culture = String::from_utf16_lossy(&name[..n as usize - 1]);
    let wide: Vec<u16> = culture.encode_utf16().chain(Some(0)).collect();
    let mut iso = [0u16; 16];
    // SAFETY: the name is NUL-terminated and the buffer is only written up to its length.
    let m = unsafe { GetLocaleInfoEx(PCWSTR(wide.as_ptr()), LOCALE_SISO639LANGNAME2, Some(&mut iso)) };
    if m < 2 {
        return Err(fail());
    }
    let iso3 = String::from_utf16_lossy(&iso[..m as usize - 1]);
    Ok(layout_text(&culture, &iso3))
}

// ---- Dark mode (registry, then the settings broadcast Settings sends) ----

pub fn dark() -> WinResult<bool> {
    let mut light: u32 = 0;
    let mut size = 4u32;
    // SAFETY: reads one DWORD into `light`; the size matches it.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(THEME_KEY).as_ptr()),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut light as *mut u32 as *mut c_void),
            Some(&mut size),
        )
        .ok()?;
    }
    Ok(light == 0)
}

pub fn set_dark(on: bool) -> WinResult<()> {
    let light = u32::from(!on).to_le_bytes();
    let path = wide(THEME_KEY);
    let mut key = HKEY::default();
    // SAFETY: opens an existing key only (no create), closed below.
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, KEY_SET_VALUE, &mut key).ok()? };
    let set = |name: PCWSTR| -> WinResult<()> {
        // SAFETY: writes a DWORD to an open key.
        unsafe { RegSetValueExW(key, name, None, REG_DWORD, Some(&light)) }.ok()
    };
    let result = set(w!("AppsUseLightTheme")).and(set(w!("SystemUsesLightTheme")));
    // SAFETY: closes the key opened above.
    let _ = unsafe { RegCloseKey(key) };
    result?;
    let setting = w!("ImmersiveColorSet");
    let mut reply = 0usize;
    // SAFETY: a broadcast with a 200 ms cap; the reply is not needed.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(setting.0 as isize),
            SMTO_ABORTIFHUNG,
            200,
            Some(&mut reply),
        );
    }
    Ok(())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---- Airplane mode (undocumented Radio Management API, as Windows quick settings uses) ----

/// Every slot is named, in order, so the vtable offsets are right; only some are called.
#[windows::core::interface("db3afbfb-08e6-46c6-aa70-bf9a34c30ab7")]
unsafe trait IRadioManager: IUnknown {
    unsafe fn IsRMSupported(&self, pdwstate: *mut u32) -> HRESULT;
    unsafe fn GetUIRadioInstances(&self, ppcollection: *mut *mut c_void) -> HRESULT;
    unsafe fn GetSystemRadioState(&self, penabled: *mut i32, param2: *mut i32, pchangereason: *mut i32) -> HRESULT;
    unsafe fn SetSystemRadioState(&self, enabled: i32) -> HRESULT;
    unsafe fn Refresh(&self) -> HRESULT;
    unsafe fn OnHardwareSliderChange(&self, param1: i32, param2: i32) -> HRESULT;
}

fn radio_manager() -> WinResult<IRadioManager> {
    // SAFETY: creates the in-process radio manager; released when dropped.
    unsafe { CoCreateInstance(&RADIO_MANAGEMENT, None, CLSCTX_ALL) }
}

/// 'Enabled' means radios are allowed, so airplane mode is on when the flag is 0.
pub fn get_airplane() -> WinResult<bool> {
    let rm = radio_manager()?;
    let (mut enabled, mut param2, mut reason) = (0i32, 0i32, 0i32);
    // SAFETY: the out-pointers are valid for the call.
    unsafe { rm.GetSystemRadioState(&mut enabled, &mut param2, &mut reason).ok()? };
    Ok(enabled == 0)
}

pub fn set_airplane(on: bool) -> WinResult<()> {
    let rm = radio_manager()?;
    // SAFETY: a plain integer argument.
    unsafe { rm.SetSystemRadioState(if on { 0 } else { 1 }).ok() }
}

// ---- Wi-Fi and Bluetooth radios (Windows.Devices.Radios) ----

fn radio_list() -> WinResult<Vec<WinRadio>> {
    // The status is not needed: desktop apps are allowed without a prompt.
    WinRadio::RequestAccessAsync()?.join()?;
    let list = WinRadio::GetRadiosAsync()?.join()?;
    let mut out = Vec::new();
    for i in 0..list.Size()? {
        out.push(list.GetAt(i)?);
    }
    Ok(out)
}

pub fn radios() -> WinResult<Vec<(Radio, bool)>> {
    let mut out = Vec::new();
    for r in radio_list()? {
        let which = if r.Kind()? == RadioKind::WiFi {
            Radio::Wifi
        } else if r.Kind()? == RadioKind::Bluetooth {
            Radio::Bluetooth
        } else {
            continue;
        };
        out.push((which, r.State()? == RadioState::On));
    }
    Ok(out)
}

pub fn set_radio(which: Radio, on: bool) -> WinResult<()> {
    let wanted = match which {
        Radio::Wifi => RadioKind::WiFi,
        Radio::Bluetooth => RadioKind::Bluetooth,
    };
    let state = if on { RadioState::On } else { RadioState::Off };
    for r in radio_list()? {
        if r.Kind()? == wanted {
            r.SetStateAsync(state)?.join()?;
        }
    }
    Ok(())
}

// ---- Screen brightness (WMI, root\WMI) ----

fn wmi() -> WinResult<IWbemServices> {
    // SAFETY: creates the locator and connects to root\WMI; the proxy blanket is the standard local setting.
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let svc = locator.ConnectServer(&BSTR::from("ROOT\\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)?;
        CoSetProxyBlanket(
            &svc,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
        Ok(svc)
    }
}

fn wmi_query(svc: &IWbemServices, wql: &str) -> WinResult<IEnumWbemClassObject> {
    // SAFETY: a WQL query with forward-only results.
    unsafe { svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(wql), WBEM_FLAG_FORWARD_ONLY, None) }
}

/// The next object, or None at the end.
fn wmi_next(e: &IEnumWbemClassObject) -> WinResult<Option<IWbemClassObject>> {
    let mut objects: [Option<IWbemClassObject>; 1] = [None];
    let mut returned = 0u32;
    // SAFETY: one object into a buffer of one.
    unsafe { e.Next(WMI_WAIT_MS, &mut objects, &mut returned) }.ok()?;
    Ok(if returned == 0 { None } else { objects[0].take() })
}

/// The first monitor's level, or None when no monitor exposes brightness (most desktop screens).
pub fn brightness() -> WinResult<Option<u8>> {
    let svc = wmi()?;
    let e = wmi_query(&svc, "SELECT CurrentBrightness FROM WmiMonitorBrightness")?;
    let Some(obj) = wmi_next(&e)? else { return Ok(None) };
    let mut v = VARIANT::default();
    // SAFETY: reads one property into the variant, which is cleared when dropped.
    unsafe { obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None)? };
    Ok(Some(variant_u8(&v)?))
}

/// A variant holding one byte, for WMI in-parameters.
fn byte_variant(value: u8) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: a fresh variant has no active member; these writes set the only member used.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_UI1;
        inner.Anonymous.bVal = value;
    }
    v
}

/// A variant holding one 32-bit integer, for WMI in-parameters (WMI takes a uint32 as VT_I4).
fn i32_variant(value: i32) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: as in byte_variant.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = value;
    }
    v
}

/// The byte a variant holds; the type is checked first.
fn variant_u8(v: &VARIANT) -> WinResult<u8> {
    // SAFETY: the type is checked before the byte member is read.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        if inner.vt != VT_UI1 {
            return Err(fail());
        }
        Ok(inner.Anonymous.bVal)
    }
}

/// The string a variant holds (a copy); the type is checked first.
fn variant_bstr(v: &VARIANT) -> WinResult<BSTR> {
    // SAFETY: the type is checked before the string member is read.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        if inner.vt != VT_BSTR {
            return Err(fail());
        }
        Ok((*inner.Anonymous.bstrVal).clone())
    }
}

/// Sets every monitor that has a brightness method.
pub fn set_brightness(level: u8) -> WinResult<()> {
    let svc = wmi()?;
    let e = wmi_query(&svc, "SELECT * FROM WmiMonitorBrightnessMethods")?;
    // Only the class definition hands out a method's signature; an instance refuses.
    let mut class: Option<IWbemClassObject> = None;
    let mut in_sig: Option<IWbemClassObject> = None;
    let mut out_sig: Option<IWbemClassObject> = None;
    // SAFETY: the class and the signatures are returned into the options above.
    unsafe {
        svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)?;
        class.ok_or_else(fail)?.GetMethod(w!("WmiSetBrightness"), 0, &mut in_sig, &mut out_sig)?;
    }
    let sig = in_sig.ok_or_else(fail)?;
    while let Some(m) = wmi_next(&e)? {
        // SAFETY: builds the in-parameters, then calls the method on this instance's path.
        unsafe {
            let params = sig.SpawnInstance(0)?;
            params.Put(w!("Timeout"), 0, &i32_variant(1), 0)?;
            params.Put(w!("Brightness"), 0, &byte_variant(level), 0)?;
            let mut relpath = VARIANT::default();
            m.Get(w!("__RELPATH"), 0, &mut relpath, None, None)?;
            let path = variant_bstr(&relpath)?;
            svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &params, None, None)?;
        }
    }
    Ok(())
}

// ---- Now playing (GlobalSystemMediaTransportControls) ----

pub fn session_manager() -> WinResult<SessionManager> {
    SessionManager::RequestAsync()?.join()
}

/// The current session, or None when no app is playing media.
pub fn current_session(mgr: &SessionManager) -> WinResult<Option<Session>> {
    match mgr.GetCurrentSession() {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.code().is_ok() => Ok(None), // a null session comes back as an empty error
        Err(e) => Err(e),
    }
}

pub struct Track {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    pub updated: i64,
    pub thumb: Option<IRandomAccessStreamReference>,
}

fn secs(t: i64) -> f64 {
    t as f64 / 1e7
}

fn unix_ms(universal: i64) -> i64 {
    (universal - UNIX_EPOCH_TICKS) / 10_000
}

pub fn track(s: &Session) -> WinResult<Track> {
    let props = s.TryGetMediaPropertiesAsync()?.join()?;
    let tl = s.GetTimelineProperties()?;
    let playing = s.GetPlaybackInfo()?.PlaybackStatus()? == PlaybackStatus::Playing;
    let start: TimeSpan = tl.StartTime()?;
    let end: TimeSpan = tl.EndTime()?;
    let position: TimeSpan = tl.Position()?;
    Ok(Track {
        title: props.Title()?.to_string(),
        artist: props.Artist()?.to_string(),
        playing,
        position: secs(position.Duration),
        duration: secs(end.Duration - start.Duration),
        updated: unix_ms(tl.LastUpdatedTime()?.UniversalTime),
        thumb: props.Thumbnail().ok(),
    })
}

/// The raw image bytes, or None when the thumbnail is missing or larger than MAX_ART.
pub fn thumbnail(thumb: &IRandomAccessStreamReference) -> WinResult<Option<Vec<u8>>> {
    let stream = thumb.OpenReadAsync()?.join()?;
    let size = stream.Size()?;
    if size == 0 || size > MAX_ART {
        return Ok(None);
    }
    let reader = DataReader::CreateDataReader(&stream)?;
    reader.LoadAsync(size as u32)?.join()?;
    let mut bytes = vec![0u8; reader.UnconsumedBufferLength()? as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(Some(bytes))
}

pub fn media_command(s: &Session, cmd: MediaCmd) -> WinResult<()> {
    let _done: bool = match cmd {
        MediaCmd::Next => s.TrySkipNextAsync()?.join()?,
        MediaCmd::Prev => s.TrySkipPreviousAsync()?.join()?,
        MediaCmd::Toggle => s.TryTogglePlayPauseAsync()?.join()?,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_text_reads_region_and_language() {
        assert_eq!(layout_text("en-US", "eng"), "ENG US");
        assert_eq!(layout_text("ar", "ara"), "ARA");
        assert_eq!(layout_text("sr-Latn-RS", "srp"), "SRP RS");
    }

    #[test]
    fn unix_ms_counts_from_1970() {
        assert_eq!(unix_ms(UNIX_EPOCH_TICKS), 0);
        assert_eq!(unix_ms(UNIX_EPOCH_TICKS + 10_000_000), 1000);
    }

    /// Live: writes the level the screen already has, so nothing visible changes.
    #[test]
    #[ignore]
    fn brightness_can_be_written() {
        let _a = Apartments::enter();
        if let Some(now) = brightness().unwrap() {
            set_brightness(now).unwrap();
            assert_eq!(brightness().unwrap(), Some(now));
        }
    }
}
