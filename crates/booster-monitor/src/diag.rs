//! Linux inet_diag_req_v2 and tcp_info UAPI. Decode byte slices instead of casting
//! possibly unaligned netlink attributes. All multibyte fields except addresses
//! and ports are native-endian.
use booster_core::Flow;
use std::io;
use std::mem::size_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

#[derive(Debug, Clone, Copy)]
pub struct Counters {
    pub tx: u64,
    pub rx: u64,
    pub segments: u64,
}

pub struct Socket {
    pub inode: u32,
    pub uid: u32,
    pub cookie: u64,
    pub flow: Option<Flow>,
    pub local: SocketAddr,
    pub udp: bool,
    pub counters: Option<Counters>,
    pub rtt_us: u32,
}

fn word(bytes: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(bytes[off..off + 4].try_into().unwrap())
}
fn long(bytes: &[u8], off: usize) -> u64 {
    u64::from_ne_bytes(bytes[off..off + 8].try_into().unwrap())
}
fn short(bytes: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes(bytes[off..off + 2].try_into().unwrap())
}

fn parse_diag(msg: &[u8], udp: bool) -> Option<Socket> {
    if msg.len() < 72 {
        return None;
    }
    let address = |offset| -> Option<IpAddr> {
        match msg[0] as i32 {
            libc::AF_INET => Some(Ipv4Addr::from(word(msg, offset).to_ne_bytes()).into()),
            libc::AF_INET6 => {
                let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&msg[offset..offset + 16]).ok()?);
                Some(
                    ip.to_ipv4_mapped()
                        .map(IpAddr::V4)
                        .unwrap_or(IpAddr::V6(ip)),
                )
            }
            _ => None,
        }
    };
    let src = SocketAddr::new(address(8)?, u16::from_be_bytes([msg[4], msg[5]]));
    let dst = SocketAddr::new(address(24)?, u16::from_be_bytes([msg[6], msg[7]]));
    let cookie = u64::from(word(msg, 44)) | (u64::from(word(msg, 48)) << 32);
    let mut socket = Socket {
        local: src,
        udp,
        inode: word(msg, 68),
        uid: word(msg, 64),
        cookie,
        flow: (!dst.ip().is_unspecified() && dst.port() != 0 && !src.ip().is_unspecified())
            .then_some(Flow {
                src,
                dst,
                udp,
                cookie,
            }),
        counters: None,
        rtt_us: 0,
    };
    let mut offset = 72;
    while offset + 4 <= msg.len() {
        let len = usize::from(short(msg, offset));
        if len < 4 || offset + len > msg.len() {
            break;
        }
        let attr = &msg[offset + 4..offset + len];
        if !udp && short(msg, offset + 2) == 2 && attr.len() >= 144 {
            socket.rtt_us = word(attr, 68);
            socket.counters = Some(Counters {
                tx: long(attr, 120),
                rx: long(attr, 128),
                segments: u64::from(word(attr, 136)) + u64::from(word(attr, 140)),
            });
        }
        offset += (len + 3) & !3;
    }
    (socket.inode != 0).then_some(socket)
}

fn checked(n: libc::ssize_t) -> io::Result<usize> {
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

pub fn dump(family: i32, udp: bool) -> io::Result<Vec<Socket>> {
    // SAFETY: socket returns an owned fd. On success ownership is immediately transferred.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    checked(raw as isize)?;
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: zeroed sockaddr_nl denotes kernel peer (pid/group zero). Pointer sizes
    // below are the actual sizes of initialized values and buffers.
    let mut kernel: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    kernel.nl_family = libc::AF_NETLINK as _;
    let timeout = libc::timeval {
        tv_sec: 1,
        tv_usec: 0,
    };
    checked(unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&timeout as *const libc::timeval).cast(),
            size_of::<libc::timeval>() as _,
        )
    } as isize)?;
    let mut req = [0u8; 72];
    req[..4].copy_from_slice(&72u32.to_ne_bytes());
    req[4..6].copy_from_slice(&20u16.to_ne_bytes()); // SOCK_DIAG_BY_FAMILY
    req[6..8].copy_from_slice(&0x301u16.to_ne_bytes()); // NLM_F_REQUEST | NLM_F_DUMP
    req[8..12].copy_from_slice(&1u32.to_ne_bytes());
    req[16] = family as _;
    req[17] = if udp { 17 } else { 6 };
    req[18] = 2; // INET_DIAG_INFO
    req[20..24].copy_from_slice(&(if udp { u32::MAX } else { 1 << 1 | 1 << 8 }).to_ne_bytes()); // established or close-wait
    checked(unsafe {
        libc::sendto(
            raw,
            req.as_ptr().cast(),
            req.len(),
            0,
            (&kernel as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as _,
        )
    })?;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 65536];
    loop {
        let mut sender = kernel;
        let mut len = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        let received = checked(unsafe {
            libc::recvfrom(
                raw,
                buf.as_mut_ptr().cast(),
                buf.len(),
                libc::MSG_TRUNC,
                (&mut sender as *mut libc::sockaddr_nl).cast(),
                &mut len,
            )
        })?;
        if received == 0 || received > buf.len() || sender.nl_pid != 0 {
            return Err(io::Error::other("invalid netlink datagram"));
        }
        let mut off = 0;
        while off + 16 <= received {
            let hdr = &buf[off..received];
            let size = word(hdr, 0) as usize;
            if size < 16 || size > hdr.len() || word(hdr, 8) != 1 {
                return Err(io::Error::other("invalid netlink header"));
            }
            if short(hdr, 6) & 0x10 != 0 {
                return Err(io::Error::other("interrupted socket dump"));
            }
            match short(hdr, 4) {
                3 => return Ok(out),
                2 if size >= 20 => {
                    return Err(io::Error::from_raw_os_error(-(word(hdr, 16) as i32)))
                }
                20 => {
                    if let Some(socket) = parse_diag(&hdr[16..size], udp) {
                        out.push(socket)
                    }
                }
                _ => return Err(io::Error::other("unexpected socket diagnostic reply")),
            }
            off += (size + 3) & !3;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tcp_info_decoding() {
        let mut msg = vec![0; 72 + 4 + 144];
        msg[0] = libc::AF_INET as u8;
        msg[4..8].copy_from_slice(&[0x12, 0x34, 0, 80]);
        msg[8..12].copy_from_slice(&[10, 0, 0, 2]);
        msg[24..28].copy_from_slice(&[10, 0, 0, 3]);
        msg[68..72].copy_from_slice(&10u32.to_ne_bytes());
        msg[72..74].copy_from_slice(&148u16.to_ne_bytes());
        msg[74..76].copy_from_slice(&2u16.to_ne_bytes());
        msg[76 + 128..76 + 136].copy_from_slice(&6000u64.to_ne_bytes());
        let s = parse_diag(&msg, false).unwrap();
        assert_eq!(s.flow.unwrap().src, "10.0.0.2:4660".parse().unwrap());
        assert_eq!(s.counters.unwrap().rx, 6000);
        assert!(parse_diag(&msg[..71], false).is_none());
    }
}
