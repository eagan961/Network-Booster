use std::{
    collections::HashSet,
    ffi::{CStr, CString},
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

fn v4_route(table: &str) -> Option<String> {
    table
        .lines()
        .filter_map(|line| {
            let mut cols = line.split_ascii_whitespace();
            let (name, dest, _, flags) = (
                cols.next()?,
                cols.next()?,
                cols.next()?,
                u32::from_str_radix(cols.next()?, 16).ok()?,
            );
            let metric = cols.nth(2)?.parse::<u32>().ok()?;
            (dest == "00000000"
                && cols.next()? == "00000000"
                && flags & 1 != 0
                && flags & 0x200 == 0)
                .then_some((metric, name))
        })
        .min()
        .map(|(_, name)| name.to_owned())
}

fn v6_route(table: &str) -> Option<String> {
    table
        .lines()
        .filter_map(|line| {
            let c: Vec<_> = line.split_ascii_whitespace().collect();
            if c.len() != 10 {
                return None;
            }
            let flags = u32::from_str_radix(c[8], 16).ok()?;
            (c[0] == "00000000000000000000000000000000"
                && c[1] == "00"
                && flags & 1 != 0
                && flags & 0x200 == 0
                && c[9] != "lo")
                .then_some((u32::from_str_radix(c[5], 16).ok()?, c[9]))
        })
        .min()
        .map(|(_, name)| name.to_owned())
}

pub fn select(preferred: Option<&str>) -> Option<String> {
    if let Some(p) = preferred {
        return interface_index(p).ok().map(|_| p.into());
    }
    fs::read_to_string("/proc/net/route")
        .ok()
        .and_then(|s| v4_route(&s))
        .or_else(|| {
            fs::read_to_string("/proc/net/ipv6_route")
                .ok()
                .and_then(|s| v6_route(&s))
        })
}

fn interface_index(iface: &str) -> io::Result<u32> {
    let name = CString::new(iface)?;
    // SAFETY: name is a live, NUL-terminated string.
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    if index == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(index)
}

pub fn totals(iface: &str) -> io::Result<(u64, u64, u32)> {
    let index = interface_index(iface)?;
    // procfs follows the caller's network namespace even when sysfs is mounted
    // from a different namespace.
    let table = fs::read_to_string("/proc/net/dev")?;
    let counters = table
        .lines()
        .filter_map(|line| line.rsplit_once(':'))
        .find(|(name, _)| name.trim() == iface)
        .map(|(_, counters)| counters)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "interface vanished"))?;
    let mut columns = counters.split_ascii_whitespace();
    let rx_bytes = columns.next().and_then(|value| value.parse::<u64>().ok());
    let tx_bytes = columns.nth(7).and_then(|value| value.parse::<u64>().ok());
    let (Some(rx_bytes), Some(tx_bytes)) = (rx_bytes, tx_bytes) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid interface counters",
        ));
    };
    Ok((rx_bytes, tx_bytes, index))
}

pub fn addresses(iface: &str) -> io::Result<HashSet<IpAddr>> {
    let mut head = std::ptr::null_mut();
    // SAFETY: libc allocates a linked list of valid sockaddr pointers. Traverse
    // before exactly one freeifaddrs; casts are guarded by address family.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut addresses = HashSet::new();
        let mut next = head;
        while !next.is_null() {
            let node = &*next;
            next = node.ifa_next;
            if node.ifa_addr.is_null()
                || node.ifa_name.is_null()
                || CStr::from_ptr(node.ifa_name).to_bytes() != iface.as_bytes()
            {
                continue;
            }
            match (*node.ifa_addr).sa_family as i32 {
                libc::AF_INET => {
                    let a = &*node.ifa_addr.cast::<libc::sockaddr_in>();
                    addresses.insert(IpAddr::V4(Ipv4Addr::from(a.sin_addr.s_addr.to_ne_bytes())));
                }
                libc::AF_INET6 => {
                    let a = &*node.ifa_addr.cast::<libc::sockaddr_in6>();
                    addresses.insert(IpAddr::V6(Ipv6Addr::from(a.sin6_addr.s6_addr)));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(head);
        Ok(addresses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lowest_metric_default() {
        assert_eq!(
            v4_route(
                "eth0 00000000 00 0003 0 0 100 00000000\nwlan0 00000000 00 0003 0 0 5 00000000\n"
            ),
            Some("wlan0".into())
        );
    }
    #[test]
    fn skips_reject_route() {
        assert_eq!(
            v6_route("00000000000000000000000000000000 00 0 00 0 ffffffff 0 0 00200200 lo"),
            None
        );
    }
}
