//! Conservative Linux egress shaping. Only implicit kernel root queues can be claimed.
use anyhow::{anyhow, bail, ensure, Context, Result};
use booster_core::{Priority, Rule};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::SocketAddr,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn command(name: &str) -> Result<Command> {
    let path = ["/usr/sbin", "/usr/bin", "/sbin", "/bin"]
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .with_context(|| format!("missing networking dependency {name}"))?;
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C");
    Ok(cmd)
}
fn run(name: &str, args: &[&str]) -> Result<Vec<u8>> {
    let out = command(name)?.args(args).output()?;
    ensure!(
        out.status.success(),
        "{name} {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}
fn json(name: &str, args: &[&str]) -> Result<Value> {
    Ok(serde_json::from_slice(&run(name, args)?)?)
}
fn iface_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 16
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}
fn batch(lines: &[String]) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let mut child = command("tc")?
        .args(["-batch", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("tc stdin")?;
    // Drain stderr concurrently inside wait_with_output. tc stops at its first failed line.
    let result = lines.iter().try_for_each(|line| writeln!(stdin, "{line}"));
    drop(stdin);
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "tc rejected queue configuration: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    result?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Journal {
    boot: String,
    namespace: String,
    index: u32,
    dev: String,
    major: u16,
    previous: Value,
}
fn identity() -> Result<(String, String)> {
    Ok((
        fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .into(),
        fs::read_link("/proc/self/ns/net")?.display().to_string(),
    ))
}
fn qdiscs(dev: &str) -> Result<Value> {
    json("tc", &["-j", "qdisc", "show", "dev", dev])
}
fn implicit(q: &Value) -> bool {
    q.as_array().is_some_and(|qs| {
        qs.iter().any(|q| q["root"] == true)
            && qs.iter().all(|q| {
                q["handle"] == "0:"
                    && matches!(
                        q["kind"].as_str(),
                        Some("noqueue" | "mq" | "pfifo_fast" | "fq_codel" | "fq")
                    )
            })
    })
}
fn contains_root(q: &Value, j: &Journal) -> bool {
    q.as_array().is_some_and(|qs| {
        qs.iter().any(|q| {
            q["root"] == true && q["kind"] == "htb" && q["handle"] == format!("{:x}:", j.major)
        })
    })
}
type Tuple = (SocketAddr, SocketAddr, bool);
#[derive(Clone, Copy)]
struct Filter {
    handle: u32,
    minor: u8,
}

/// The state directory must be private to the service. A kernel flock serializes all owners.
pub struct Shaper {
    dir: PathBuf,
    _lock: File,
    journal: Option<Journal>,
    rate: u32,
    filters: BTreeMap<Tuple, Filter>,
    next: u32,
    bpf: Option<booster_ebpf::CookieClassifier>,
    classifier: String,
}
impl Shaper {
    pub fn new(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(state_dir.join("queue.lock"))?;
        // SAFETY: flock only uses this open descriptor; the File keeps the lock alive.
        ensure!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "shaping state locked: {}",
            std::io::Error::last_os_error()
        );
        let journal = match fs::read(state_dir.join("queue.json")) {
            Ok(bytes) => {
                Some(serde_json::from_slice(&bytes).context("invalid queue recovery record")?)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let mut s = Self {
            dir: state_dir.into(),
            _lock: lock,
            journal,
            rate: 0,
            filters: BTreeMap::new(),
            next: 1,
            bpf: None,
            classifier: "inactive".into(),
        };
        s.restore()?;
        Ok(s)
    }
    fn record(&mut self, j: Journal) -> Result<()> {
        let tmp = self.dir.join("queue.tmp");
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        serde_json::to_writer(&mut f, &j)?;
        f.sync_all()?;
        fs::rename(tmp, self.dir.join("queue.json"))?;
        self.journal = Some(j);
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
    pub fn restore(&mut self) -> Result<()> {
        let Some(j) = &self.journal else {
            return Ok(());
        };
        let (boot, ns) = identity()?;
        if boot == j.boot {
            ensure!(
                ns == j.namespace,
                "recovery journal belongs to another network namespace"
            );
            let links = json("ip", &["-j", "link", "show"])?;
            if let Some(dev) = links
                .as_array()
                .context("ip link output")?
                .iter()
                .find(|l| l["ifindex"].as_u64() == Some(j.index as u64))
                .and_then(|l| l["ifname"].as_str())
            {
                let q = qdiscs(dev)?;
                if contains_root(&q, j) {
                    run(
                        "tc",
                        &[
                            "qdisc",
                            "del",
                            "dev",
                            dev,
                            "root",
                            "handle",
                            &format!("{:x}:", j.major),
                        ],
                    )?;
                    ensure!(
                        !contains_root(&qdiscs(dev)?, j),
                        "queue removal could not be confirmed"
                    );
                }
            }
        }
        fs::remove_file(self.dir.join("queue.json"))?;
        File::open(&self.dir)?.sync_all()?;
        self.journal = None;
        self.bpf = None;
        self.classifier = "inactive".into();
        self.rate = 0;
        self.next = 1;
        self.filters.clear();
        Ok(())
    }
    fn install(&mut self, dev: &str, rate: u32) -> Result<()> {
        ensure!(iface_ok(dev), "invalid interface");
        let links = json("ip", &["-d", "-j", "link", "show"])?;
        let link = links
            .as_array()
            .context("ip link output")?
            .iter()
            .find(|x| x["ifname"] == dev)
            .context("interface disappeared")?;
        let kind = link["linkinfo"]["info_kind"].as_str();
        ensure!(
            matches!(kind, None | Some("veth" | "dummy")),
            "virtual link {kind:?} requires explicit tunnel-aware attribution"
        );
        // nft table enumeration verifies firewall visibility. No firewall state is changed.
        json("nft", &["-j", "list", "tables"])?;
        json("ip", &["-j", "route", "show", "table", "all"])?;
        let previous = qdiscs(dev)?;
        ensure!(
            implicit(&previous),
            "custom or unsupported qdisc on {dev}; preserving existing configuration"
        );
        let mut entropy = [0u8; 2];
        File::open("/dev/urandom")?.read_exact(&mut entropy)?;
        // Keep the sign bit clear so a classifier can return a positive classid.
        let major = 0x1000 + u16::from_ne_bytes(entropy) % 0x6000;
        let (boot, namespace) = identity()?;
        let j = Journal {
            boot,
            namespace,
            index: link["ifindex"].as_u64().context("ifindex")?.try_into()?,
            dev: dev.into(),
            major,
            previous,
        };
        self.record(j)?;
        let root = format!("{major:x}:");
        let mut lines=vec![format!("qdisc add dev {dev} root handle {root} htb default 20"),format!("class add dev {dev} parent {root} classid {root}1 htb rate {rate}kbit ceil {rate}kbit")];
        for (minor, share, prio) in [(0x10, 60, 0), (0x20, 30, 1), (0x30, 10, 2)] {
            let floor = (u64::from(rate) * share / 100).max(1);
            lines.push(format!("class add dev {dev} parent {root}1 classid {root}{minor:x} htb rate {floor}kbit ceil {rate}kbit prio {prio} quantum 1514"));
            lines.push(format!(
                "qdisc add dev {dev} parent {root}{minor:x} fq_codel"
            ));
        }
        batch(&lines)?;
        let index = self.journal.as_ref().context("queue journal")?.index;
        match booster_ebpf::CookieClassifier::install(index, major) {
            Ok(classifier) => {
                self.bpf = Some(classifier);
                self.classifier = "eBPF socket cookie + flower".into();
            }
            Err(e) => {
                self.classifier = format!("flower (eBPF unavailable: {e:#})");
            }
        }
        self.rate = rate;
        Ok(())
    }
    pub fn classifier(&self) -> &str {
        &self.classifier
    }
    fn update(&mut self, dev: &str, rules: &[Rule]) -> Result<()> {
        let major = self.journal.as_ref().context("missing queue owner")?.major;
        let mut wanted = BTreeMap::new();
        let mut cookies = BTreeMap::new();
        for r in rules {
            let minor = match r.priority {
                Priority::High => 0x10,
                Priority::Normal => 0x20,
                Priority::Low => 0x30,
            };
            if r.cookie != 0 {
                cookies
                    .entry(r.cookie)
                    .and_modify(|m| {
                        if *m != minor {
                            *m = 0x20
                        }
                    })
                    .or_insert(minor);
            }
            if r.src.ip().is_unspecified()
                || r.dst.ip().is_unspecified()
                || r.src.port() == 0
                || r.dst.port() == 0
                || r.src.is_ipv4() != r.dst.is_ipv4()
            {
                continue;
            }
            let key = (r.src, r.dst, r.udp);
            // A socket shared by apps with conflicting priorities defaults to Normal.
            wanted
                .entry(key)
                .and_modify(|m| {
                    if *m != minor {
                        *m = 0x20
                    }
                })
                .or_insert(minor);
        }
        if let Some(bpf) = &mut self.bpf {
            bpf.sync(
                cookies
                    .into_iter()
                    .filter(|(_, m)| *m != 0x20)
                    .map(|(k, m)| (k, ((major as u32) << 16) | u32::from(m)))
                    .collect(),
            )?;
        }
        wanted.retain(|_, m| *m != 0x20);
        ensure!(
            wanted.len() <= 16384,
            "flow count exceeds supported classifier capacity"
        );
        let mut lines = Vec::new();
        for ((src, dst, udp), f) in &self.filters {
            if !wanted.contains_key(&(*src, *dst, *udp)) {
                let prefix = filter_prefix(dev, major, *src, f.handle);
                lines.push(format!("filter del {prefix} flower"));
            }
        }
        self.filters.retain(|key, _| wanted.contains_key(key));
        for (key, minor) in wanted {
            let (src, dst, udp) = key;
            if self.filters.get(&key).is_some_and(|f| f.minor == minor) {
                continue;
            }
            let handle = if let Some(f) = self.filters.get(&key) {
                f.handle
            } else {
                let h = self.next;
                self.next = self
                    .next
                    .checked_add(1)
                    .context("filter handle exhausted")?;
                h
            };
            let prefix = filter_prefix(dev, major, src, handle);
            let proto = if udp { "udp" } else { "tcp" };
            lines.push(format!("filter replace {prefix} flower skip_hw src_ip {} dst_ip {} ip_proto {proto} src_port {} dst_port {} classid {major:x}:{minor:x}",src.ip(),dst.ip(),src.port(),dst.port()));
            self.filters.insert(key, Filter { handle, minor });
        }
        batch(&lines)
    }
    fn verify(&self, dev: &str) -> Result<()> {
        let journal = self.journal.as_ref().context("missing queue owner")?;
        let root = format!("{:x}:", journal.major);
        let queues = qdiscs(dev)?;
        ensure!(contains_root(&queues, journal), "upload queue is missing");
        let classes = json("tc", &["-j", "class", "show", "dev", dev])?;
        let classes = classes.as_array().context("invalid class list")?;
        let queues = queues.as_array().context("invalid queue list")?;
        for minor in [1, 0x10, 0x20, 0x30] {
            let class = format!("{root}{minor:x}");
            ensure!(
                classes
                    .iter()
                    .any(|c| c["class"] == "htb" && c["handle"] == class),
                "upload class {class} is missing"
            );
            if minor != 1 {
                ensure!(
                    queues
                        .iter()
                        .any(|q| q["kind"] == "fq_codel" && q["parent"] == class),
                    "upload queue for class {class} is missing"
                );
            }
        }
        if self.bpf.is_some() || !self.filters.is_empty() {
            let installed = json("tc", &["-j", "filter", "show", "dev", dev, "parent", &root])?;
            let installed = installed.as_array().context("invalid classifier list")?;
            if self.bpf.is_some() {
                ensure!(
                    installed
                        .iter()
                        .any(|f| f["kind"] == "bpf" && f["options"]["bpf_name"] == "booster_cookie"),
                    "socket-cookie classifier is missing"
                );
            }
            let flowers: BTreeMap<_, _> = installed
                .iter()
                .filter_map(|f| {
                    if f["kind"] != "flower" {
                        return None;
                    }
                    let handle = u32::try_from(f["options"]["handle"].as_u64()?).ok()?;
                    Some((
                        (f["pref"].as_u64()?, handle),
                        f["options"]["classid"].as_str()?,
                    ))
                })
                .collect();
            for ((source, _, _), filter) in &self.filters {
                let pref = if source.is_ipv4() { 10 } else { 11 };
                let class = format!("{root}{:x}", filter.minor);
                ensure!(
                    flowers.get(&(pref, filter.handle)) == Some(&class.as_str()),
                    "flow classifier for class {class} is missing"
                );
            }
        }
        Ok(())
    }

    pub fn reconcile(
        &mut self,
        iface: Option<&str>,
        upload_kbit: u32,
        flows: &[Rule],
    ) -> Result<()> {
        let Some(dev) = iface else {
            return self.restore();
        };
        ensure!(
            iface_ok(dev) && (32..=100_000_000).contains(&upload_kbit),
            "invalid interface or upload bandwidth (32..100000000 kbit/s)"
        );
        if self.journal.as_ref().is_some_and(|j| j.dev != dev) || self.rate != upload_kbit {
            self.restore()?;
        }
        let apply = (|| {
            if self.journal.is_none() {
                self.install(dev, upload_kbit)?;
            } else {
                ensure!(
                    contains_root(&qdiscs(dev)?, self.journal.as_ref().unwrap()),
                    "queue ownership changed"
                );
            }
            self.update(dev, flows)?;
            self.verify(dev)
        })();
        if let Err(error) = apply {
            if let Err(rollback) = self.restore() {
                bail!("{error:#}; rollback failed: {rollback:#}")
            }
            return Err(anyhow!("{error:#}"));
        }
        Ok(())
    }
}
fn filter_prefix(dev: &str, major: u16, src: SocketAddr, handle: u32) -> String {
    let (protocol, pref) = if src.is_ipv4() {
        ("ip", 10)
    } else {
        ("ipv6", 11)
    };
    format!("dev {dev} parent {major:x}: protocol {protocol} pref {pref} handle 0x{handle:x}")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_shell_tokens_and_argument_injection() {
        for name in [
            "-sim",
            "a b",
            "wifi\n0",
            ".;a",
            "wlan0/y",
            "1234567890123456",
        ] {
            assert!(!iface_ok(name));
        }
        assert!(iface_ok("wlp1s0"));
    }
    #[test]
    fn foreign_queues_survive() {
        let q = serde_json::json!([{"root":true,"handle":"0:","kind":"fq_codel"},{"kind":"clsact","handle":"ffff:"}]);
        assert!(!implicit(&q));
        assert!(!implicit(
            &serde_json::json!([{"root":true,"handle":"cafe:","kind":"fq_codel"}])
        ));
    }
    #[test]
    fn accepts_only_supported_implicit_queues() {
        assert!(implicit(
            &serde_json::json!([{"root":true,"handle":"0:","kind":"noqueue"}])
        ));
        assert!(!implicit(&serde_json::json!([])));
    }
}
