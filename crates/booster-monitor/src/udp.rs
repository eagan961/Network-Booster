//! Optional UDP attribution from the kernel conntrack table. Only consume
//! metadata for unique host sockets with an unambiguous, untranslated tuple.
use crate::diag::{Counters, Socket};
use booster_core::Flow;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufRead, BufReader},
    net::{IpAddr, SocketAddr},
};

#[derive(Default)]
struct Direction {
    src: Option<IpAddr>,
    dst: Option<IpAddr>,
    sport: Option<u16>,
    dport: Option<u16>,
    bytes: Option<u64>,
    packets: Option<u64>,
}

fn parse(
    line: &str,
    local: &HashSet<IpAddr>,
) -> Option<(SocketAddr, SocketAddr, Option<Counters>)> {
    let mut words = line.split_ascii_whitespace();
    if words.nth(2)? != "udp" {
        return None;
    }
    let mut pair = [Direction::default(), Direction::default()];
    let mut count: usize = 0;
    for word in words {
        let Some((key, value)) = word.split_once('=') else {
            continue;
        };
        if key == "src" {
            count += 1;
        }
        let i = count.checked_sub(1)?;
        let dir = pair.get_mut(i)?;
        match key {
            "src" => dir.src = value.parse().ok(),
            "dst" => dir.dst = value.parse().ok(),
            "sport" => dir.sport = value.parse().ok(),
            "dport" => dir.dport = value.parse().ok(),
            "packets" => dir.packets = value.parse().ok(),
            "bytes" => dir.bytes = value.parse().ok(),
            _ => {}
        }
    }
    let [a, b] = pair;
    if a.src != b.dst || a.dst != b.src || a.sport != b.dport || a.dport != b.sport {
        return None;
    }
    let origin = SocketAddr::new(a.src?, a.sport?);
    let reply = SocketAddr::new(a.dst?, a.dport?);
    let (src, dst, outbound, inbound) =
        match (local.contains(&origin.ip()), local.contains(&reply.ip())) {
            (true, false) => (origin, reply, a, b),
            (false, true) => (reply, origin, b, a),
            _ => return None,
        };
    if dst.ip().is_multicast() || dst.ip().is_unspecified() || dst.port() == 0 {
        return None;
    }
    let counters = (|| {
        Some(Counters {
            tx: outbound.bytes?,
            rx: inbound.bytes?,
            segments: outbound.packets?.saturating_add(inbound.packets?),
        })
    })();
    Some((src, dst, counters))
}

type Binding = (SocketAddr, Option<SocketAddr>);
type Owner = (u32, u64);
pub struct Record {
    pub owner: Owner,
    pub flow: Flow,
    pub counters: Option<Counters>,
}

pub fn read(sockets: &[Socket], local: &HashSet<IpAddr>) -> io::Result<Vec<Record>> {
    let file = File::open("/proc/net/nf_conntrack")?;
    let mut binds: HashMap<Binding, Option<Owner>> = HashMap::new();
    for sock in sockets.iter().filter(|s| s.udp) {
        binds
            .entry((sock.local, sock.flow.as_ref().map(|f| f.dst)))
            .and_modify(|v| *v = None)
            .or_insert(Some((sock.inode, sock.cookie)));
    }
    let mut records = Vec::new();
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut scanned = 0;
    loop {
        line.clear();
        scanned += reader.read_line(&mut line)?;
        if line.is_empty() {
            break;
        }
        if scanned > 8 * 1024 * 1024 {
            return Err(io::Error::other("conntrack table exceeds sampling budget"));
        }
        let Some((src, dst, counters)) = parse(&line, local) else {
            continue;
        };
        let wildcard = SocketAddr::new(
            if src.is_ipv4() {
                std::net::Ipv4Addr::UNSPECIFIED.into()
            } else {
                std::net::Ipv6Addr::UNSPECIFIED.into()
            },
            src.port(),
        );
        let candidates = [(src, Some(dst)), (src, None), (wildcard, None)];
        let mut matches = candidates.iter().filter_map(|key| binds.get(key)).copied();
        if let Some(Some(owner)) = matches.next() {
            if matches.next().is_none() {
                records.push(Record {
                    owner,
                    flow: Flow {
                        cookie: owner.1,
                        src,
                        dst,
                        udp: true,
                    },
                    counters,
                });
            }
        }
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    const LINE:&str="ipv4 2 udp 17 60 src=192.0.2.1 dst=198.51.100.2 sport=4000 dport=6000 packets=10 bytes=2000 src=198.51.100.2 dst=192.0.2.1 sport=6000 dport=4000 packets=5 bytes=1000 mark=0 use=1";
    #[test]
    fn conntrack_direction_and_nat() {
        let local = ["192.0.2.1".parse().unwrap()].into_iter().collect();
        assert_eq!(parse(LINE, &local).unwrap().2.unwrap().rx, 1000);
        assert!(parse(
            &LINE.replace("sport=6000 dport=4000", "sport=6000 dport=4001"),
            &local
        )
        .is_none());
        assert!(parse(&LINE.replace("packets=5 bytes=1000", ""), &local)
            .unwrap()
            .2
            .is_none());
    }
}
