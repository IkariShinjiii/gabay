//! Read-only system facts: Windows' Do not disturb, the link the internet uses, what the PC has, paired Bluetooth devices.
use crate::util::{json_str};
use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, GAA_FLAG_SKIP_UNICAST, GET_ADAPTERS_ADDRESSES_FLAGS, IF_TYPE_IEEE80211,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_UNSPEC, AF_INET, AF_INET6};
use windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use std::ffi::c_void;

/// Windows' Do not disturb: the shell publishes its quiet-hours profile as a WNF state (0 = off). Read only.
pub fn dnd() -> bool {
    windows_core::link!("ntdll.dll" "system" fn NtQueryWnfStateData(statename: *const u64, typeid: *const c_void, scope: *const c_void, stamp: *mut u32, buffer: *mut c_void, size: *mut u32) -> i32);
    let name: u64 = 0x0d83_063e_a3bf_1c75; // WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED
    let mut buf = [0u8; 4];
    let mut len = buf.len() as u32;
    let mut stamp = 0u32;
    let status = unsafe {
        NtQueryWnfStateData(&name, std::ptr::null(), std::ptr::null(), &mut stamp, buf.as_mut_ptr().cast(), &mut len)
    };
    status == 0 && len >= 4 && i32::from_le_bytes(buf) != 0
}

/// Flags for every adapter, with their gateways: the net and hardware answers need nothing else.
const ADAPTER_FLAGS: GET_ADAPTERS_ADDRESSES_FLAGS = GET_ADAPTERS_ADDRESSES_FLAGS(
    GAA_FLAG_INCLUDE_GATEWAYS.0 | GAA_FLAG_SKIP_ANYCAST.0 | GAA_FLAG_SKIP_MULTICAST.0 | GAA_FLAG_SKIP_DNS_SERVER.0 | GAA_FLAG_SKIP_UNICAST.0,
);

/// The adapter facts the helper used: its name and description (for the virtual check), its type and state.
struct Adapter {
    name: String,
    description: String,
    if_type: u32,
    up: bool,
    gateway: bool,
}

/// Every adapter Windows lists, read from one GetAdaptersAddresses call (retried when the buffer is too small).
fn adapters() -> Vec<Adapter> {
    let mut size = 0u32;
    let mut buf: Vec<u64> = Vec::new(); // u64 keeps the structs aligned
    for _ in 0..3 {
        let ptr = (!buf.is_empty()).then(|| buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>());
        let r = unsafe { GetAdaptersAddresses(u32::from(AF_UNSPEC.0), ADAPTER_FLAGS, None, ptr, &mut size) };
        if r == ERROR_BUFFER_OVERFLOW.0 {
            buf = vec![0u64; (size as usize).div_ceil(8)];
            continue;
        }
        if r != 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !p.is_null() {
            // SAFETY: Windows filled the list in `buf`; each entry is read while `buf` is alive.
            let a = unsafe { &*p };
            let mut gateway = false;
            let mut g = a.FirstGatewayAddress;
            while !g.is_null() && !gateway {
                let sa = unsafe { (*g).Address };
                gateway = unsafe { sockaddr_is_set(sa.lpSockaddr.cast(), sa.iSockaddrLength) };
                g = unsafe { (*g).Next };
            }
            out.push(Adapter {
                name: unsafe { a.FriendlyName.to_string() }.unwrap_or_default(),
                description: unsafe { a.Description.to_string() }.unwrap_or_default(),
                if_type: a.IfType,
                up: a.OperStatus == IfOperStatusUp,
                gateway,
            });
            p = a.Next;
        }
        return out;
    }
    Vec::new()
}

/// Whether an address is set: a gateway of 0.0.0.0 or :: is not one.
///
/// # Safety
/// `sa` must point to `len` readable bytes, or be null.
unsafe fn sockaddr_is_set(sa: *const u8, len: i32) -> bool {
    if sa.is_null() || len <= 0 {
        return false;
    }
    let bytes = unsafe { std::slice::from_raw_parts(sa, len as usize) };
    sockaddr_bytes_set(bytes)
}

/// The address bytes of a sockaddr (family first) hold something other than zero.
fn sockaddr_bytes_set(bytes: &[u8]) -> bool {
    let family = match bytes.get(0..2) {
        Some(f) => u16::from_le_bytes([f[0], f[1]]),
        None => return false,
    };
    let addr = if family == AF_INET.0 {
        bytes.get(4..8)
    } else if family == AF_INET6.0 {
        bytes.get(8..24)
    } else {
        None
    };
    addr.is_some_and(|a| a.iter().any(|&b| b != 0))
}

/// Adapters that are virtual (VPNs, Hyper-V, WSL, Docker...) by their description or name, as the helper matched them.
fn is_virtual(description: &str, name: &str) -> bool {
    const WORDS: [&str; 13] = [
        "virtual", "vmware", "hyper-v", "vethernet", "tap-", "tunnel", "vpn", "wsl", "docker", "tailscale", "wireguard",
        "loopback", "bluetooth",
    ];
    let text = format!("{description} {name}").to_lowercase();
    WORDS.iter().any(|w| text.contains(w))
}

/// "wifi" or "ethernet" for the link the internet goes through (an up adapter with a gateway, wired first), else "offline".
pub fn net() -> &'static str {
    let mut best = "offline";
    for a in adapters() {
        if !a.up || is_virtual(&a.description, &a.name) || !a.gateway {
            continue;
        }
        if a.if_type == IF_TYPE_IEEE80211 {
            best = "wifi";
        } else {
            return "ethernet";
        }
    }
    best
}

/// A battery (laptops) and a Wi-Fi adapter. Desktops often have neither.
pub fn hardware() -> String {
    let mut status = SYSTEM_POWER_STATUS::default();
    let flag = if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() { status.BatteryFlag } else { UNKNOWN_BATTERY };
    let wifi = adapters().iter().any(|a| a.if_type == IF_TYPE_IEEE80211 && !is_virtual(&a.description, &a.name));
    format!("{{\"battery\":{},\"wifi\":{wifi}}}", battery_present(flag))
}

const UNKNOWN_BATTERY: u8 = 255;
const NO_SYSTEM_BATTERY: u8 = 128;

/// A battery is there when the flag says so and the state isn't unknown.
fn battery_present(flag: u8) -> bool {
    flag & NO_SYSTEM_BATTERY == 0 && flag != UNKNOWN_BATTERY
}

/// The paired Bluetooth devices by name, and whether each is connected. "[]" when the radio is off or there is none.
pub fn bluetooth() -> String {
    bluetooth_list().unwrap_or_else(|_| "[]".to_owned())
}

fn bluetooth_list() -> windows::core::Result<String> {
    let selector = BluetoothDevice::GetDeviceSelectorFromPairingState(true)?;
    let devices = wait!(DeviceInformation::FindAllAsyncAqsFilter(&selector)?)?;
    let mut items = Vec::new();
    for i in 0..devices.Size()? {
        let device = devices.GetAt(i)?;
        let connected = connected(&device).unwrap_or(false);
        let name = device.Name().ok().map(|n| n.to_string());
        items.push(format!("{{\"name\":{},\"connected\":{connected}}}", json_str(name.as_deref())));
    }
    Ok(format!("[{}]", items.join(",")))
}

fn connected(device: &DeviceInformation) -> windows::core::Result<bool> {
    let id = device.Id()?;
    let paired = wait!(BluetoothDevice::FromIdAsync(&id)?)?;
    Ok(paired.ConnectionStatus()? == BluetoothConnectionStatus::Connected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_flag_decodes_like_the_helper() {
        assert!(battery_present(1)); // high
        assert!(battery_present(8 | 2)); // charging and low
        assert!(!battery_present(NO_SYSTEM_BATTERY));
        assert!(!battery_present(UNKNOWN_BATTERY));
    }

    #[test]
    fn virtual_adapters_are_recognised_by_their_words() {
        assert!(is_virtual("Hyper-V Virtual Ethernet Adapter", "vEthernet (WSL)"));
        assert!(is_virtual("TAP-Windows Adapter", "Ethernet 2"));
        assert!(!is_virtual("Intel(R) Wi-Fi 6 AX201", "Wi-Fi"));
    }

    #[test]
    fn a_gateway_counts_only_when_it_is_not_all_zero() {
        // AF_INET 192.168.1.1
        assert!(sockaddr_bytes_set(&[2, 0, 0, 0, 192, 168, 1, 1]));
        // AF_INET 0.0.0.0
        assert!(!sockaddr_bytes_set(&[2, 0, 0, 0, 0, 0, 0, 0]));
        // AF_INET6 ::
        let mut v6 = [0u8; 28];
        v6[0] = 23;
        assert!(!sockaddr_bytes_set(&v6));
        v6[23] = 1;
        assert!(sockaddr_bytes_set(&v6));
        assert!(!sockaddr_bytes_set(&[]));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Read-only: prints counts and shapes only.
    #[test]
    #[ignore]
    fn system_answers_have_their_shape() {
        crate::util::init_thread();
        println!("dnd answered: {}", dnd());
        let kind = net();
        println!("net kind valid: {}", matches!(kind, "wifi" | "ethernet" | "offline"));
        let hw = hardware();
        println!("hardware shape ok: {}", hw.starts_with("{\"battery\":") && hw.ends_with('}'));
        let bt = bluetooth();
        println!("bluetooth entries: {}", bt.matches("\"connected\"").count());
        println!("adapters listed: {}", adapters().len());
    }
}
