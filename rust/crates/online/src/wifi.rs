//! Port of electron/wifi.ts, on the Native Wifi API (WlanEnumInterfaces and friends) instead of parsing netsh.
//! Connecting is limited to networks this PC already has a saved profile for, seen in the last scan.
use crate::lock;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::ffi::c_void;
use std::sync::Mutex;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::NetworkManagement::WiFi::{
    dot11_BSS_type_any, wlan_connection_mode_profile, wlan_intf_opcode_current_connection, wlan_interface_state_connected,
    WlanCloseHandle, WlanConnect, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory, WlanGetAvailableNetworkList,
    WlanGetProfileList, WlanOpenHandle, WlanQueryInterface, WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED,
    WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_ATTRIBUTES, WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    WLAN_PROFILE_INFO, WLAN_PROFILE_INFO_LIST,
};

const MAX_NETWORKS: usize = 30;
const CLIENT_VERSION: u32 = 2;

/// The last scan and the saved profiles seen with it: connect() only accepts a name in both.
static LAST: Mutex<(BTreeSet<String>, BTreeSet<String>)> = Mutex::new((BTreeSet::new(), BTreeSet::new()));

/// A visible network, one per name, as the page sees it.
#[derive(Clone)]
struct Net {
    ssid: String,
    signal: u32,
    secure: bool,
    connected: bool,
}

/// An open WLAN client handle, closed on drop.
struct Wlan(HANDLE);

impl Wlan {
    fn open() -> Option<Wlan> {
        let mut negotiated = 0u32;
        let mut h = HANDLE(std::ptr::null_mut());
        // SAFETY: both out pointers are valid locals; the handle is closed by Drop.
        let rc = unsafe { WlanOpenHandle(CLIENT_VERSION, None, &mut negotiated, &mut h) };
        (rc == 0).then_some(Wlan(h))
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        // SAFETY: the handle came from WlanOpenHandle and is closed once.
        unsafe { WlanCloseHandle(self.0, None) };
    }
}

/// WLAN memory from the API, freed on drop.
struct Mem(*const c_void);

impl Drop for Mem {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a Wlan call and is freed once, here.
        unsafe { WlanFreeMemory(self.0) };
    }
}

/// The first wireless adapter, the one the old netsh calls used.
fn first_interface(w: &Wlan) -> Option<GUID> {
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    // SAFETY: the out pointer is a valid local; the list is freed by Mem.
    let rc = unsafe { WlanEnumInterfaces(w.0, None, &mut list) };
    if rc != 0 || list.is_null() {
        return None;
    }
    let _mem = Mem(list as *const c_void);
    // SAFETY: a non-null list from a successful call; its first entry exists when the count is not 0.
    let (count, guid) = unsafe { ((*list).dwNumberOfItems, (*list).InterfaceInfo[0].InterfaceGuid) };
    (count > 0).then_some(guid)
}

fn wide_name(raw: &[u16]) -> String {
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..end])
}

/// Saved profile names (a profile is named after its network).
fn profile_names(w: &Wlan, guid: &GUID) -> HashSet<String> {
    let mut list: *mut WLAN_PROFILE_INFO_LIST = std::ptr::null_mut();
    // SAFETY: valid out pointer and interface GUID; freed by Mem.
    let rc = unsafe { WlanGetProfileList(w.0, guid, None, &mut list) };
    if rc != 0 || list.is_null() {
        return HashSet::new();
    }
    let _mem = Mem(list as *const c_void);
    // SAFETY: the list holds dwNumberOfItems entries from the API.
    let (count, first) = unsafe { ((*list).dwNumberOfItems as usize, std::ptr::addr_of!((*list).ProfileInfo) as *const WLAN_PROFILE_INFO) };
    let mut out = HashSet::new();
    for i in 0..count {
        // SAFETY: entry i is inside the allocation the API made for `count` entries.
        let name = unsafe { wide_name(&(*first.add(i)).strProfileName) };
        if !name.is_empty() {
            out.insert(name);
        }
    }
    out
}

/// The connected network's name and signal, or None when this adapter is not connected.
fn connection(w: &Wlan, guid: &GUID) -> Option<(String, u32)> {
    let mut size = 0u32;
    let mut data: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid out pointers; the data is freed by Mem.
    let rc = unsafe { WlanQueryInterface(w.0, guid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None) };
    if rc != 0 || data.is_null() {
        return None;
    }
    let _mem = Mem(data);
    // SAFETY: the API wrote a WLAN_CONNECTION_ATTRIBUTES for this opcode.
    let attrs = unsafe { &*(data as *const WLAN_CONNECTION_ATTRIBUTES) };
    if attrs.isState != wlan_interface_state_connected {
        return None;
    }
    let ssid = ssid_bytes(&attrs.wlanAssociationAttributes.dot11Ssid);
    Some((ssid, attrs.wlanAssociationAttributes.wlanSignalQuality))
}

fn ssid_bytes(s: &windows::Win32::NetworkManagement::WiFi::DOT11_SSID) -> String {
    let len = (s.uSSIDLength as usize).min(s.ucSSID.len());
    String::from_utf8_lossy(&s.ucSSID[..len]).into_owned()
}

/// The visible networks, one per name. Err carries the API's error code.
fn available(w: &Wlan, guid: &GUID) -> Result<Vec<Net>, u32> {
    let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
    // SAFETY: valid out pointer and GUID; the list is freed by Mem.
    let rc = unsafe { WlanGetAvailableNetworkList(w.0, guid, 0, None, &mut list) };
    if rc != 0 || list.is_null() {
        return Err(rc);
    }
    let _mem = Mem(list as *const c_void);
    // SAFETY: the list holds dwNumberOfItems entries from the API.
    let (count, first) = unsafe { ((*list).dwNumberOfItems as usize, std::ptr::addr_of!((*list).Network) as *const WLAN_AVAILABLE_NETWORK) };
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        // SAFETY: entry i is inside the allocation the API made for `count` entries.
        let n = unsafe { &*first.add(i) };
        out.push(Net {
            ssid: ssid_bytes(&n.dot11Ssid),
            signal: n.wlanSignalQuality,
            secure: n.bSecurityEnabled.as_bool(),
            connected: n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
        });
    }
    Ok(out)
}

/// The list the page gets: one entry per name (strongest first, connected first), at most 30. Pure, so it is tested.
fn assemble(nets: Vec<Net>, connected: Option<(String, u32)>, profiles: &HashSet<String>) -> Vec<WifiNetwork> {
    let mut by_name: Vec<WifiNetwork> = Vec::new();
    for n in nets {
        if n.ssid.is_empty() {
            continue;
        }
        let known = profiles.contains(&n.ssid);
        let is_conn = n.connected || connected.as_ref().is_some_and(|(s, _)| *s == n.ssid);
        match by_name.iter_mut().find(|w| w.ssid == n.ssid) {
            Some(prev) => {
                if prev.signal < n.signal.min(100) {
                    prev.signal = n.signal.min(100);
                }
                prev.connected |= is_conn;
            }
            None => by_name.push(WifiNetwork { ssid: n.ssid.clone(), signal: n.signal.min(100), secure: n.secure, known, connected: is_conn }),
        }
    }
    if let Some((name, _)) = connected.as_ref() {
        if !name.is_empty() && !by_name.iter().any(|w| w.ssid == *name) {
            by_name.push(WifiNetwork { ssid: name.clone(), signal: 100, secure: true, known: true, connected: true });
        }
    }
    by_name.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    by_name.truncate(MAX_NETWORKS);
    by_name
}

struct WifiNetwork {
    ssid: String,
    signal: u32,
    secure: bool,
    known: bool,
    connected: bool,
}

impl WifiNetwork {
    fn to_value(&self) -> Value {
        json!({ "ssid": self.ssid, "signal": self.signal, "secure": self.secure, "known": self.known, "connected": self.connected })
    }
}

/// { networks: WifiNetwork[], error: 'off' | 'location' | null }
pub fn list() -> Value {
    let off = || json!({ "networks": [], "error": "off" });
    let Some(w) = Wlan::open() else {
        lock_last(HashSet::new(), HashSet::new());
        return off();
    };
    let Some(guid) = first_interface(&w) else {
        lock_last(HashSet::new(), HashSet::new());
        return off();
    };
    let profiles = profile_names(&w, &guid);
    let nets = match available(&w, &guid) {
        Ok(n) => n,
        Err(rc) => {
            lock_last(HashSet::new(), profiles);
            // Without the location permission Windows refuses the scan.
            let error = if rc == ERROR_ACCESS_DENIED.0 { "location" } else { "off" };
            return json!({ "networks": [], "error": error });
        }
    };
    let networks = assemble(nets, connection(&w, &guid), &profiles);
    let scan: HashSet<String> = networks.iter().map(|n| n.ssid.clone()).collect();
    lock_last(scan, profiles);
    let error = if networks.is_empty() { json!("off") } else { Value::Null };
    json!({ "networks": networks.iter().map(WifiNetwork::to_value).collect::<Vec<_>>(), "error": error })
}

fn lock_last(scan: HashSet<String>, profiles: HashSet<String>) {
    *lock(&LAST) = (scan.into_iter().collect(), profiles.into_iter().collect());
}

/// Connect to a saved network from the last scan. Anything else is refused (the caller opens Settings instead).
pub fn connect(ssid: &str) -> bool {
    let allowed = {
        let last = lock(&LAST);
        last.0.contains(ssid) && last.1.contains(ssid)
    };
    if !allowed {
        return false;
    }
    let Some(w) = Wlan::open() else { return false };
    let Some(guid) = first_interface(&w) else { return false };
    let name: Vec<u16> = ssid.encode_utf16().chain(std::iter::once(0)).collect();
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(name.as_ptr()),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_any,
        dwFlags: 0,
    };
    // SAFETY: the GUID and parameters are valid for the call; `name` outlives it.
    unsafe { WlanConnect(w.0, &guid, &params, None) == 0 }
}

pub fn disconnect() -> bool {
    let Some(w) = Wlan::open() else { return false };
    let Some(guid) = first_interface(&w) else { return false };
    // SAFETY: a valid handle and interface GUID.
    unsafe { WlanDisconnect(w.0, &guid, None) == 0 }
}

/// The connected network: { ssid, signal }, either null.
pub fn connected() -> Value {
    let none = json!({ "ssid": null, "signal": null });
    let Some(w) = Wlan::open() else { return none };
    let Some(guid) = first_interface(&w) else { return none };
    match connection(&w, &guid) {
        Some((ssid, signal)) => json!({ "ssid": ssid, "signal": signal }),
        None => none,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(ssid: &str, signal: u32, connected: bool) -> Net {
        Net { ssid: ssid.into(), signal, secure: true, connected }
    }

    #[test]
    fn list_puts_connected_first_then_strongest() {
        let profiles: HashSet<String> = ["Home".to_string()].into();
        let nets = vec![net("Cafe", 40, false), net("Home", 70, true), net("Cafe", 55, false), net("Far", 90, false)];
        let out = assemble(nets, None, &profiles);
        let names: Vec<(&str, u32, bool, bool)> = out.iter().map(|n| (n.ssid.as_str(), n.signal, n.known, n.connected)).collect();
        assert_eq!(names, vec![("Home", 70, true, true), ("Far", 90, false, false), ("Cafe", 55, false, false)]);
    }

    #[test]
    fn connected_network_is_added_when_the_scan_misses_it() {
        let out = assemble(vec![net("Other", 30, false)], Some(("Hidden".into(), 60)), &HashSet::new());
        assert_eq!(out[0].ssid, "Hidden");
        assert!(out[0].connected && out[0].known);
        assert_eq!(out[0].signal, 100);
    }

    #[test]
    fn list_is_capped_and_skips_empty_names() {
        let nets: Vec<Net> = (0..40).map(|i| net(&format!("n{i}"), i, false)).chain([net("", 99, false)]).collect();
        let out = assemble(nets, None, &HashSet::new());
        assert_eq!(out.len(), 30);
        assert!(out.iter().all(|n| !n.ssid.is_empty()));
    }
}
