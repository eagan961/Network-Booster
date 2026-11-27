//! Passive host-namespace process and network observation.
mod diag;
mod link;
mod process;
mod udp;

use booster_core::{Flow, Observation, Sample};
use diag::{Counters, Socket};
use process::{Inventory, Process};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    net::IpAddr,
    time::Instant,
};

#[derive(Default)]
pub struct Monitor {
    inventory: Inventory,
    owners: HashMap<(u32, u64), (u32, u32)>,
    previous: HashMap<(u32, u64), Counters>,
    udp_previous: HashMap<Flow, Counters>,
    instant: Option<Instant>,
    link: Option<(String, u32, u64, u64)>,
}

fn inode(link: &std::path::Path) -> Option<u32> {
    link.to_str()?
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

impl Monitor {
    fn owners(&mut self, sockets: &[Socket], processes: &[Process]) -> bool {
        let mut missing: HashMap<u32, (u32, u64)> = HashMap::new();
        let mut found = HashMap::new();
        for s in sockets {
            let key = (s.inode, s.cookie);
            if let Some(&(pid, fd)) = self.owners.get(&key) {
                if fs::read_link(format!("/proc/{pid}/fd/{fd}"))
                    .ok()
                    .as_deref()
                    .and_then(inode)
                    == Some(s.inode)
                {
                    found.insert(key, (pid, fd));
                    continue;
                }
            }
            missing.insert(s.inode, (s.uid, s.cookie));
        }
        let uids: HashSet<u32> = missing.values().map(|s| s.0).collect();
        let mut denied = false;
        for p in processes.iter().filter(|p| uids.contains(&p.uid)) {
            if missing.is_empty() {
                break;
            }
            let entries = match fs::read_dir(format!("/proc/{}/fd", p.pid)) {
                Ok(entries) => entries,
                Err(e) => {
                    denied |= e.kind() == io::ErrorKind::PermissionDenied;
                    continue;
                }
            };
            for ent in entries.flatten() {
                let Some(i) = fs::read_link(ent.path()).ok().as_deref().and_then(inode) else {
                    continue;
                };
                if let Some(&(_uid, cookie)) = missing.get(&i) {
                    if let Ok(fd) = ent.file_name().to_string_lossy().parse() {
                        found.insert((i, cookie), (p.pid, fd));
                        missing.remove(&i);
                    }
                }
            }
        }
        self.owners = found;
        denied || !missing.is_empty()
    }

    pub fn sample(&mut self, preferred: Option<&str>) -> Sample {
        let now = Instant::now();
        let seconds = self
            .instant
            .replace(now)
            .map(|old| now.duration_since(old).as_secs_f64())
            .filter(|v| *v > 0.0);
        let mut warnings = Vec::new();
        let interface = link::select(preferred);
        let mut totals = None;
        let mut local = HashSet::<IpAddr>::new();
        if let Some(iface) = &interface {
            match link::totals(iface) {
                Ok((rx, tx, idx)) => totals = Some((iface.clone(), idx, rx, tx)),
                Err(e) => warnings.push(format!("Interface counters unavailable: {e}")),
            }
            match link::addresses(iface) {
                Ok(ips) => local = ips,
                Err(e) => warnings.push(format!("Interface addresses unavailable: {e}")),
            }
        } else {
            warnings.push("No selected interface or usable main-table default route".to_owned());
        }
        let mut rx_bps = 0;
        let mut tx_bps = 0;
        if let (
            Some((name, index, rx, tx)),
            Some((old_name, old_index, old_rx, old_tx)),
            Some(dt),
        ) = (&totals, &self.link, seconds)
        {
            if name == old_name && index == old_index {
                rx_bps = (rx.saturating_sub(*old_rx) as f64 / dt) as u64;
                tx_bps = (tx.saturating_sub(*old_tx) as f64 / dt) as u64;
            }
        }
        self.link = totals;
        let processes = match self.inventory.read() {
            Ok((ps, n)) => {
                if n > 0 {
                    warnings.push(format!("{n} processes expose only restricted names"));
                }
                ps
            }
            Err(e) => {
                warnings.push(format!("Process inventory unavailable: {e}"));
                Vec::new()
            }
        };
        let mut diagnostics_ok = true;
        let mut sockets = Vec::new();
        if !local.is_empty() {
            for family in [libc::AF_INET, libc::AF_INET6] {
                for udp in [false, true] {
                    match diag::dump(family, udp) {
                        Ok(dump) => sockets.extend(dump.into_iter().filter(|socket| {
                            socket.flow.as_ref().is_none_or(|f| {
                                local.contains(&f.src.ip())
                                    && (interface.as_deref() == Some("lo")
                                        || !local.contains(&f.dst.ip()))
                            })
                        })),
                        Err(e) => {
                            diagnostics_ok = false;
                            warnings.push(format!(
                                "{} {} socket diagnostics unavailable: {e}",
                                if family == libc::AF_INET {
                                    "IPv4"
                                } else {
                                    "IPv6"
                                },
                                if udp { "UDP" } else { "TCP" }
                            ))
                        }
                    }
                }
            }
        } else {
            diagnostics_ok = false;
        }
        if self.owners(&sockets, &processes) {
            warnings.push("Some sockets have no visible owning process".to_owned())
        }
        let mut apps = BTreeMap::new();
        let mut by_pid = HashMap::new();
        for p in &processes {
            by_pid.insert(p.pid, p.id.as_str());
            let app = apps.entry(p.id.clone()).or_insert_with(|| Observation {
                id: p.id.clone(),
                name: p.name.clone(),
                pids: Vec::new(),
                rx_bps: None,
                tx_bps: None,
                packets_ps: None,
                flows: Vec::new(),
            });
            app.pids.push(p.pid);
        }
        let mut next = HashMap::new();
        let mut unknown = HashSet::new();
        let mut traffic = HashMap::<String, (u64, u64, u64)>::new();
        let mut rtts = Vec::new();
        let mut udp_next = HashMap::new();
        if sockets.iter().any(|s| s.udp) {
            match udp::read(&sockets,&local){
                Ok(records)=>{
                    let mut accounting=false;
                    for rec in records {
                        let Some((pid,_))=self.owners.get(&rec.owner) else{continue};
                        let Some(id)=by_pid.get(pid) else{continue};
                        let Some(counters)=rec.counters else {continue};
                        accounting=true;
                        if let Some(old)=self.udp_previous.get(&rec.flow){
                            let bytes=traffic.entry((*id).into()).or_default();
                            bytes.0+=counters.rx.saturating_sub(old.rx);
                            bytes.1+=counters.tx.saturating_sub(old.tx);
                            bytes.2+=counters.segments.saturating_sub(old.segments);
                            if counters.segments>old.segments{
                                apps.get_mut(*id).unwrap().flows.push(rec.flow.clone());
                            }
                        }
                        udp_next.insert(rec.flow,counters);
                    }
                    if !accounting {warnings.push("UDP byte rates require visible conntrack packet accounting".into());}
                }
                Err(e)=>warnings.push(format!("UDP byte counters unavailable ({e}); application rates count measured TCP traffic"))
            }
        }
        self.udp_previous = udp_next;
        for socket in sockets {
            let key = (socket.inode, socket.cookie);
            let Some((pid, _)) = self.owners.get(&key) else {
                continue;
            };
            let Some(id) = by_pid.get(pid) else { continue };
            let app = apps.get_mut(*id).unwrap();
            if let Some(flow) = socket.flow {
                app.flows.push(flow)
            }
            let Some(counters) = socket.counters else {
                unknown.insert(app.id.clone());
                continue;
            };
            if let Some(old) = self.previous.get(&key) {
                let bytes = traffic.entry(app.id.clone()).or_default();
                bytes.0 += counters.rx.saturating_sub(old.rx);
                bytes.1 += counters.tx.saturating_sub(old.tx);
                bytes.2 += counters.segments.saturating_sub(old.segments);
                if socket.rtt_us > 0 && counters.segments > old.segments {
                    rtts.push(socket.rtt_us);
                }
            } else {
                unknown.insert(app.id.clone());
            }
            next.insert(key, counters);
        }
        self.previous = next;
        for app in apps.values_mut() {
            app.pids.sort_unstable();
            app.flows.sort_unstable();
            app.flows.dedup();
            let delta = traffic.get(&app.id);
            if let Some(dt) = seconds.filter(|_| {
                diagnostics_ok
                    && (delta.is_some() || !unknown.contains(&app.id))
                    && !app.id.contains(":restricted:")
            }) {
                let (rx, tx, segments) = delta.copied().unwrap_or_default();
                app.rx_bps = Some((rx as f64 / dt) as u64);
                app.tx_bps = Some((tx as f64 / dt) as u64);
                app.packets_ps = Some(segments as f64 / dt);
            }
        }
        rtts.sort_unstable();
        Sample {
            interface,
            rx_bps,
            tx_bps,
            rtt_ms: rtts.get(rtts.len() / 2).map(|v| f64::from(*v) / 1000.0),
            warnings,
            apps: apps.into_values().collect(),
        }
    }
}
