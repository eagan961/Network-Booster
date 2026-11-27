//! Optional TC SCHED_CLS classifier. Socket cookies from INET_DIAG key a kernel hash
//! map. The program returns an HTB classid on a hit and falls through on a miss.
//! No pinned objects, global hooks, packet inspection or per-CPU polling.
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    io,
    mem::size_of,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

// All ABI buffers are built explicitly at offsets from linux/bpf.h. The kernel
// copies inputs during these synchronous syscalls and owns no userspace pointer.
fn put(buf: &mut [u8], offset: usize, bytes: &[u8]) {
    buf[offset..offset + bytes.len()].copy_from_slice(bytes);
}
fn bpf(cmd: u32, attr: &[u8]) -> io::Result<i32> {
    // SAFETY: callers initialize every byte, and all embedded pointers refer to
    // live, aligned data for the complete duration of the syscall.
    let rc = unsafe { libc::syscall(libc::SYS_bpf, cmd, attr.as_ptr(), attr.len()) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc as i32)
    }
}
fn owned(fd: i32) -> OwnedFd {
    // SAFETY: only freshly allocated descriptors returned by successful syscalls enter here.
    unsafe { OwnedFd::from_raw_fd(fd) }
}
#[repr(C)]
struct Insn {
    code: u8,
    regs: u8,
    off: i16,
    imm: i32,
}
impl Insn {
    fn new(code: u8, dst: u8, src: u8, off: i16, imm: i32) -> Self {
        let regs = if cfg!(target_endian = "little") {
            dst | (src << 4)
        } else {
            (dst << 4) | src
        };
        Self {
            code,
            regs,
            off,
            imm,
        }
    }
}
fn program(map: &OwnedFd) -> Result<OwnedFd> {
    use Insn as I;
    let code = [
        I::new(0x85, 0, 0, 0, 46),  // call bpf_get_socket_cookie(skb)
        I::new(0x7b, 10, 0, -8, 0), // stack key = r0
        I::new(0x18, 1, 1, 0, map.as_raw_fd()),
        I::new(0, 0, 0, 0, 0), // pseudo map fd
        I::new(0xbf, 2, 10, 0, 0),
        I::new(0x07, 2, 0, 0, -8),
        I::new(0x85, 0, 0, 0, 1), // map_lookup_elem(map,&key)
        I::new(0x15, 0, 0, 1, 0),
        I::new(0x61, 0, 0, 0, 0), // miss returns 0
        I::new(0x95, 0, 0, 0, 0),
    ];
    let mut attr = [0u8; 48];
    put(&mut attr, 0, &3u32.to_ne_bytes()); // BPF_PROG_TYPE_SCHED_CLS
    put(&mut attr, 4, &(code.len() as u32).to_ne_bytes());
    put(&mut attr, 8, &(code.as_ptr() as u64).to_ne_bytes());
    put(&mut attr, 16, &(b"GPL\0".as_ptr() as u64).to_ne_bytes());
    Ok(owned(bpf(5, &attr).context("BPF_PROG_LOAD")?))
}
fn nla(buf: &mut Vec<u8>, kind: u16, payload: &[u8]) {
    buf.extend_from_slice(&((payload.len() + 4) as u16).to_ne_bytes());
    buf.extend_from_slice(&kind.to_ne_bytes());
    buf.extend_from_slice(payload);
    buf.resize(buf.len().next_multiple_of(4), 0);
}
fn attach(index: u32, major: u16, prog: &OwnedFd) -> Result<()> {
    let mut packet = vec![0u8; 36]; // nlmsghdr + tcmsg
    put(&mut packet, 4, &(libc::RTM_NEWTFILTER).to_ne_bytes());
    let flags =
        (libc::NLM_F_REQUEST | libc::NLM_F_ACK | libc::NLM_F_CREATE | libc::NLM_F_EXCL) as u16;
    put(&mut packet, 6, &flags.to_ne_bytes());
    put(&mut packet, 8, &1u32.to_ne_bytes());
    put(&mut packet, 20, &index.to_ne_bytes());
    put(&mut packet, 28, &((major as u32) << 16).to_ne_bytes());
    let info = (1u32 << 16) | u16::to_be(0x0003) as u32; // pref 1, ETH_P_ALL
    put(&mut packet, 32, &info.to_ne_bytes());
    nla(&mut packet, 1, b"bpf\0");
    let mut opts = vec![];
    nla(&mut opts, 6, &prog.as_raw_fd().to_ne_bytes());
    nla(&mut opts, 7, b"booster_cookie\0");
    nla(&mut packet, 2, &opts);
    let len = packet.len() as u32;
    put(&mut packet, 0, &len.to_ne_bytes());
    // SAFETY: no pointers are passed, and the successful fd immediately gets an owner.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let sock = owned(fd);
    // SAFETY: sockaddr_nl is a C POD with zeroed padding; pid=0 selects the kernel.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as _;
    // SAFETY: data and sockaddr buffers are initialized, sized, and live through sendto.
    let n = unsafe {
        libc::sendto(
            sock.as_raw_fd(),
            packet.as_ptr().cast(),
            packet.len(),
            0,
            (&addr as *const libc::sockaddr_nl).cast(),
            size_of::<libc::sockaddr_nl>() as _,
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut reply = [0u8; 4096];
    loop {
        // SAFETY: writable buffer length matches the passed capacity.
        let n = unsafe { libc::recv(sock.as_raw_fd(), reply.as_mut_ptr().cast(), reply.len(), 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        ensure!(
            n >= 20
                && reply[4..6] == (libc::NLMSG_ERROR as u16).to_ne_bytes()
                && reply[8..12] == 1u32.to_ne_bytes(),
            "unexpected RTM_NEWTFILTER acknowledgement"
        );
        let status = i32::from_ne_bytes(reply[16..20].try_into()?);
        if status != 0 {
            bail!("TC BPF attach: {}", io::Error::from_raw_os_error(-status))
        }
        return Ok(());
    }
}
pub struct CookieClassifier {
    map: OwnedFd,
    current: BTreeMap<u64, u32>,
}
impl CookieClassifier {
    pub fn install(index: u32, major: u16) -> Result<Self> {
        let mut attr = [0u8; 20];
        for (offset, value) in [(0, 1u32), (4, 8), (8, 4), (12, 16384)] {
            put(&mut attr, offset, &value.to_ne_bytes());
        }
        let map = owned(bpf(0, &attr).context("BPF_MAP_CREATE")?); // HASH<u64,u32>
        let prog = program(&map)?;
        attach(index, major, &prog)?;
        Ok(Self {
            map,
            current: BTreeMap::new(),
        })
    }
    fn write(&self, cookie: u64, class: Option<u32>) -> Result<()> {
        let mut attr = [0u8; 32];
        put(&mut attr, 0, &self.map.as_raw_fd().to_ne_bytes());
        put(
            &mut attr,
            8,
            &((&cookie as *const u64) as u64).to_ne_bytes(),
        );
        if let Some(value) = class {
            put(
                &mut attr,
                16,
                &((&value as *const u32) as u64).to_ne_bytes(),
            );
            bpf(2, &attr).context("BPF_MAP_UPDATE_ELEM")?;
        } else {
            bpf(3, &attr).context("BPF_MAP_DELETE_ELEM")?;
        }
        Ok(())
    }
    pub fn sync(&mut self, wanted: BTreeMap<u64, u32>) -> Result<()> {
        ensure!(wanted.len() <= 16384, "socket cookie map capacity exceeded");
        for key in self.current.keys().filter(|key| !wanted.contains_key(key)) {
            self.write(*key, None)?;
        }
        for (key, value) in &wanted {
            if self.current.get(key) != Some(value) {
                self.write(*key, Some(*value))?;
            }
        }
        self.current = wanted;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_kernel_instruction_layout() {
        assert_eq!(size_of::<Insn>(), 8);
        assert_eq!(size_of::<libc::nlmsghdr>(), 16);
    }
    #[test]
    fn netlink_attrs_include_length_without_padding() {
        let mut buf = vec![];
        nla(&mut buf, 7, b"ab\0");
        assert_eq!(buf.len(), 8);
        assert_eq!(&buf[..2], &7u16.to_ne_bytes());
        assert_eq!(buf[7], 0);
    }
}
