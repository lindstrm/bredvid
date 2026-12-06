//! Who this PC is, for the tray app's header: its name, the LAN addresses a
//! tablet could type, the port and the version.

use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, UdpSocket};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    /// The name tablets see in their PC list (COMPUTERNAME on Windows).
    pub name: String,
    /// LAN IPv4 addresses worth showing, the one with the default route first.
    pub addresses: Vec<String>,
    pub port: u16,
    /// bredvid-host's version.
    pub version: String,
}

pub fn host_info(port: u16) -> HostInfo {
    HostInfo {
        name: crate::discovery::computer_name(),
        addresses: lan_addresses().iter().map(|a| a.to_string()).collect(),
        port,
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

/// The address of the interface with the default route first, then (on
/// Windows) the other connected adapters that have a gateway. Loopback and
/// link-local (169.254.x.x) addresses are left out.
pub fn lan_addresses() -> Vec<Ipv4Addr> {
    let mut list: Vec<Ipv4Addr> = primary_address().into_iter().collect();
    for a in adapter_addresses() {
        if !list.contains(&a) {
            list.push(a);
        }
    }
    list.retain(|a| worth_showing(*a));
    list
}

fn worth_showing(a: Ipv4Addr) -> bool {
    !(a.is_loopback() || a.is_link_local() || a.is_unspecified() || a.is_broadcast())
}

/// The local end of a route to the internet. Connecting a UDP socket sends
/// nothing; it only picks the interface.
fn primary_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(a) if worth_showing(a) => Some(a),
        _ => None,
    }
}

/// IPv4 addresses of adapters that are up and have a default gateway (that
/// leaves out Hyper-V/WSL switches and most VPN stubs).
#[cfg(windows)]
fn adapter_addresses() -> Vec<Ipv4Addr> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    let mut list = Vec::new();
    let mut size = 16u32 << 10;
    // u64 elements keep the buffer aligned for the structs it gets filled with.
    let mut buf: Vec<u64> = Vec::new();
    unsafe {
        let mut result = 0;
        for _ in 0..3 {
            buf.resize((size as usize).div_ceil(8), 0);
            let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
            result =
                GetAdaptersAddresses(u32::from(AF_INET.0), flags, None, Some(first), &mut size);
            if result != 111 {
                // 111 = ERROR_BUFFER_OVERFLOW: try again with the size it asked for
                break;
            }
        }
        if result != 0 {
            return list;
        }
        let mut adapter = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while let Some(a) = adapter.as_ref() {
            adapter = a.Next;
            if a.OperStatus != IfOperStatusUp || a.FirstGatewayAddress.is_null() {
                continue;
            }
            let mut unicast = a.FirstUnicastAddress;
            while let Some(u) = unicast.as_ref() {
                unicast = u.Next;
                let sa = u.Address.lpSockaddr;
                if sa.is_null() || (*sa).sa_family != AF_INET {
                    continue;
                }
                let sin = &*(sa as *const SOCKADDR_IN);
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                if !list.contains(&ip) {
                    list.push(ip);
                }
            }
        }
    }
    list
}

#[cfg(not(windows))]
fn adapter_addresses() -> Vec<Ipv4Addr> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_out_addresses_nobody_can_reach() {
        assert!(!worth_showing(Ipv4Addr::LOCALHOST));
        assert!(!worth_showing(Ipv4Addr::new(169, 254, 3, 4)));
        assert!(!worth_showing(Ipv4Addr::UNSPECIFIED));
        assert!(worth_showing(Ipv4Addr::new(10, 0, 1, 25)));
        assert!(worth_showing(Ipv4Addr::new(192, 168, 1, 176)));
    }

    #[test]
    fn host_info_has_a_name_and_this_version() {
        let info = host_info(7373);
        assert!(!info.name.is_empty());
        assert_eq!(info.port, 7373);
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert!(info.addresses.iter().all(|a| a.parse::<Ipv4Addr>().is_ok()));
    }
}
