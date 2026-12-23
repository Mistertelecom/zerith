//! The WireGuard adapters up on this Windows and what is routed into them.

use std::net::Ipv4Addr;

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetAdaptersAddresses, GetIpForwardTable2, GAA_FLAG_INCLUDE_ALL_INTERFACES,
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH, MIB_IPFORWARD_TABLE2,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

/// `name|address|prefix,prefix` per tunnel, what `parse_system_tunnels` reads.
pub(super) fn rows() -> Vec<String> {
    adapters("wireguard")
        .into_iter()
        .map(|(index, name, ip)| {
            let ip = ip.map(|i| i.to_string()).unwrap_or_default();
            format!("{name}|{ip}|{}", routes(index).join(","))
        })
        .collect()
}

/// `(index, name, first IPv4)` of the adapters up whose description holds
/// `kind` (lowercase).
fn adapters(kind: &str) -> Vec<(u32, String, Option<Ipv4Addr>)> {
    let flags = GAA_FLAG_INCLUDE_ALL_INTERFACES
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 32 * 1024u32;
    // An adapter may show up between asking the size and asking the list.
    for _ in 0..4 {
        // u64: the records inside need its alignment.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let first = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `first` points at `size` writable bytes.
        let code = unsafe {
            GetAdaptersAddresses(AF_INET as u32, flags, std::ptr::null(), first, &mut size)
        };
        match code {
            NO_ERROR => {
                let mut out = Vec::new();
                let mut at = first.cast_const();
                // SAFETY: on success the list and every pointer in it live in
                // `buf`, which outlives the walk; null ends each list.
                while let Some(a) = unsafe { at.as_ref() } {
                    at = a.Next;
                    let described = unsafe { wide(a.Description) }.to_lowercase();
                    if a.OperStatus != IfOperStatusUp || !described.contains(kind) {
                        continue;
                    }
                    let index = unsafe { a.Anonymous1.Anonymous.IfIndex };
                    let ip = unsafe { a.FirstUnicastAddress.as_ref() }.and_then(|u| unsafe {
                        let sa = u.Address.lpSockaddr.as_ref()?;
                        (sa.sa_family == AF_INET)
                            .then(|| ipv4(&*u.Address.lpSockaddr.cast::<SOCKADDR_IN>()))
                    });
                    out.push((index, unsafe { wide(a.FriendlyName) }, ip));
                }
                return out;
            }
            ERROR_BUFFER_OVERFLOW => {}
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

/// The IPv4 prefixes routed into adapter `index`.
fn routes(index: u32) -> Vec<String> {
    let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY: on success `table` is ours until `FreeMibTable`, and holds
    // `NumEntries` rows from `Table` on.
    unsafe {
        if GetIpForwardTable2(AF_INET, &mut table) != NO_ERROR || table.is_null() {
            return Vec::new();
        }
        let rows = std::slice::from_raw_parts(
            std::ptr::addr_of!((*table).Table).cast(),
            (*table).NumEntries as usize,
        );
        let out = rows
            .iter()
            .filter(
                |r: &&windows_sys::Win32::NetworkManagement::IpHelper::MIB_IPFORWARD_ROW2| {
                    r.InterfaceIndex == index
                },
            )
            .map(|r| {
                let net = ipv4(&r.DestinationPrefix.Prefix.Ipv4);
                format!("{net}/{}", r.DestinationPrefix.PrefixLength)
            })
            .collect();
        FreeMibTable(table.cast());
        out
    }
}

fn ipv4(sa: &SOCKADDR_IN) -> Ipv4Addr {
    // SAFETY: every view of the address is the same four bytes.
    Ipv4Addr::from(unsafe { sa.sin_addr.S_un.S_addr }.to_ne_bytes())
}

/// # Safety
/// `p` is null or ends in a zero.
unsafe fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The loopback is on every Windows: its address and its route prove the
    /// two tables are read right, with no VPN needed.
    #[test]
    fn the_loopback_shows_its_address_and_routes() {
        let all = adapters("loopback");
        let (index, name, ip) = all
            .iter()
            .find(|a| a.2 == Some(Ipv4Addr::LOCALHOST))
            .unwrap_or_else(|| panic!("no loopback in {all:?}"));
        assert!(!name.is_empty());
        assert_eq!(*ip, Some(Ipv4Addr::LOCALHOST));
        let routes = routes(*index);
        assert!(routes.contains(&"127.0.0.0/8".to_string()), "{routes:?}");
    }
}
