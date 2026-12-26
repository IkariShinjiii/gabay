//! Sound output: the playback devices Windows lists, and switching the default (the call the sound menu makes).
use windows::core::{IUnknown, IUnknown_Vtbl, Result, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, IMMDevice, IMMDeviceCollection, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

use crate::com::{prop_key, prop_string, prop_u32, wide_nul, wide_to_string};
use crate::json_str;

/// PKEY_Device_FriendlyName and PKEY_AudioEndpoint_FormFactor.
const FRIENDLY_NAME: (u128, u32) = (0xa45c254e_df1c_4efd_8020_67d146a850e0, 14);
const FORM_FACTOR: (u128, u32) = (0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e, 0);

/// The policy interface Windows' sound menu uses. Methods before SetDefaultEndpoint are placeholders that keep the slot.
#[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    unsafe fn a(&self) -> HRESULT;
    unsafe fn b(&self) -> HRESULT;
    unsafe fn c(&self) -> HRESULT;
    unsafe fn d(&self) -> HRESULT;
    unsafe fn e(&self) -> HRESULT;
    unsafe fn f(&self) -> HRESULT;
    unsafe fn g(&self) -> HRESULT;
    unsafe fn h(&self) -> HRESULT;
    unsafe fn i(&self) -> HRESULT;
    unsafe fn j(&self) -> HRESULT;
    unsafe fn set_default_endpoint(&self, device_id: PCWSTR, role: i32) -> HRESULT;
}

const POLICY_CONFIG_CLIENT: windows::core::GUID =
    windows::core::GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

pub(crate) struct Output {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
}

/// Form factor to the kind the page shows: 9 is a display, 3 and 5 headphones or a headset, the rest speakers.
pub(crate) fn kind_of(form_factor: Option<u32>) -> &'static str {
    match form_factor {
        Some(9) => "display",
        Some(3) | Some(5) => "headphones",
        _ => "speakers",
    }
}

/// Reads an endpoint id and frees the string Windows allocated for it.
fn device_id(dev: &IMMDevice) -> Result<String> {
    unsafe {
        let p = dev.GetId()?;
        let s = wide_to_string(p.0);
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(s)
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// One playback device. Errors skip the device, as the C# helper's per-device catch did.
fn output_at(col: &IMMDeviceCollection, i: u32) -> Result<Output> {
    let dev = unsafe { col.Item(i)? };
    let id = device_id(&dev)?;
    let ps: IPropertyStore = unsafe { dev.OpenPropertyStore(STGM_READ)? };
    let (fmt, pid) = FRIENDLY_NAME;
    let name = prop_string(&ps, &prop_key(fmt, pid))?.unwrap_or_else(|| "Speakers".to_string());
    let (fmt, pid) = FORM_FACTOR;
    let kind = kind_of(prop_u32(&ps, &prop_key(fmt, pid))?);
    Ok(Output { id, name, kind })
}

/// Active playback devices, in Windows' order.
pub(crate) fn outputs() -> Result<Vec<Output>> {
    let en = enumerator()?;
    let col = unsafe { en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
    let n = unsafe { col.GetCount()? };
    Ok((0..n).filter_map(|i| output_at(&col, i).ok()).collect())
}

/// `outlist`: [{"id","name","kind","current"}], current marks the default speaker.
pub(crate) fn out_list() -> Result<String> {
    let en = enumerator()?;
    let cur = unsafe { en.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
    let cur = device_id(&cur).ok();
    let rows: Vec<String> = outputs()?
        .iter()
        .map(|d| {
            format!(
                "{{\"id\":{},\"name\":{},\"kind\":{},\"current\":{}}}",
                json_str(Some(&d.id)),
                json_str(Some(&d.name)),
                json_str(Some(d.kind)),
                cur.as_deref() == Some(d.id.as_str())
            )
        })
        .collect();
    Ok(format!("[{}]", rows.join(",")))
}

/// `outset <id>`: makes a device from the live list the default for all three roles. Any other id changes nothing.
pub(crate) fn out_set(id: &str) -> Result<bool> {
    if !outputs()?.iter().any(|d| d.id == id) {
        return Ok(false);
    }
    let pc: IPolicyConfig = unsafe { CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)? };
    let wide = wide_nul(id);
    for role in 0..3 {
        unsafe { pc.set_default_endpoint(PCWSTR(wide.as_ptr()), role).ok()? };
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_factors_map_to_kinds() {
        assert_eq!(kind_of(Some(9)), "display");
        assert_eq!(kind_of(Some(3)), "headphones");
        assert_eq!(kind_of(Some(5)), "headphones");
        assert_eq!(kind_of(Some(1)), "speakers");
        assert_eq!(kind_of(None), "speakers");
    }
}
