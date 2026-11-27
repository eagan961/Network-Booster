//! Local queue benchmark. Entry point always spawns an isolated namespace.
use anyhow::{ensure, Context, Result};
use booster_core::{Priority, Rule};
use booster_network::Shaper;
use serde_json::{json, Value};
use std::{
    env, fs, io,
    net::UdpSocket,
    os::unix::fs::DirBuilderExt,
    path::Path,
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

fn command(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program).args(args).output()?;
    ensure!(
        out.status.success(),
        "{program} {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?)
}
fn pair() -> Result<(UdpSocket, UdpSocket)> {
    let a = UdpSocket::bind("127.0.0.1:0")?;
    let b = UdpSocket::bind("127.0.0.1:0")?;
    a.connect(b.local_addr()?)?;
    b.connect(a.local_addr()?)?;
    for s in [&a, &b] {
        s.set_read_timeout(Some(Duration::from_millis(150)))?;
    }
    Ok((a, b))
}
fn rule(s: &UdpSocket, p: Priority) -> Result<Rule> {
    Ok(Rule {
        cookie: 0,
        src: s.local_addr()?,
        dst: s.peer_addr()?,
        udp: true,
        priority: p,
    })
}
fn timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}
fn measure(load: bool, hi: &(UdpSocket, UdpSocket), lo: &(UdpSocket, UdpSocket)) -> Result<Value> {
    let stop = Arc::new(AtomicBool::new(false));
    let received = AtomicU64::new(0);
    thread::scope(|scope| -> Result<Value> {
        let echo = scope.spawn(|| -> io::Result<()> {
            let mut buf = [0; 64];
            while !stop.load(Ordering::Relaxed) {
                match hi.1.recv(&mut buf) {
                    Ok(n) => {
                        hi.1.send(&buf[..n])?;
                    }
                    Err(e) if timeout(&e) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        });
        let reader = scope.spawn(|| -> io::Result<()> {
            let mut buf = [0; 1500];
            while !stop.load(Ordering::Relaxed) {
                match lo.1.recv(&mut buf) {
                    Ok(n) => {
                        received.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Err(e) if timeout(&e) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        });
        let writer = scope.spawn(|| -> io::Result<()> {
            let pkt = [0; 1200];
            while load && !stop.load(Ordering::Relaxed) {
                // Fixed offered load, roughly 19 Mbit/s into a 4 Mbit/s queue.
                for _ in 0..2 {
                    lo.0.send(&pkt)?;
                }
                thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        });
        let start = Instant::now();
        let result = (|| -> Result<Value> {
            let mut rtt = Vec::new();
            let mut sent = 0u32;
            while start.elapsed() < Duration::from_secs(3) {
                let seq = sent.to_ne_bytes();
                sent += 1;
                let stamp = Instant::now();
                hi.0.send(&seq)?;
                let mut buf = [0; 4];
                while stamp.elapsed() < Duration::from_millis(150) {
                    match hi.0.recv(&mut buf) {
                        Ok(4) if buf == seq => {
                            rtt.push(stamp.elapsed().as_secs_f64() * 1000.);
                            break;
                        }
                        Ok(_) => continue,
                        Err(e) if timeout(&e) => break,
                        Err(e) => return Err(e.into()),
                    }
                }
                thread::sleep(Duration::from_millis(12));
            }
            let jitter = (rtt.len() > 1).then(|| {
                rtt.windows(2).map(|r| (r[1] - r[0]).abs()).sum::<f64>() / (rtt.len() - 1) as f64
            });
            rtt.sort_by(f64::total_cmp);
            let p95 = rtt.get((rtt.len() * 95 / 100).min(rtt.len().saturating_sub(1)));
            Ok(
                json!({"probes":sent,"responses":rtt.len(),"probe_loss_pct":100.*(sent as usize-rtt.len()) as f64/sent as f64,"rtt_p95_ms":p95,"mean_abs_rtt_delta_ms":jitter,"bulk_delivered_mbit_s":received.load(Ordering::Relaxed) as f64*8e-6/start.elapsed().as_secs_f64()}),
            )
        })();
        stop.store(true, Ordering::Relaxed);
        echo.join().unwrap()?;
        writer.join().unwrap()?;
        reader.join().unwrap()?;
        result
    })
}
fn trial(dir: &Path) -> Result<Value> {
    command("ip", &["link", "set", "lo", "up"])?;
    let hi = pair()?;
    let lo = pair()?;
    let original = command("tc", &["-j", "qdisc", "show", "dev", "lo"])?;
    let mut result = json!({"idle":measure(false,&hi,&lo)?,"unshaped_load":measure(true,&hi,&lo)?});
    let mut shaper = Shaper::new(dir)?;
    let rules = [
        rule(&hi.0, Priority::High)?,
        rule(&hi.1, Priority::High)?,
        rule(&lo.0, Priority::Low)?,
    ];
    match shaper.reconcile(Some("lo"), 4000, &rules) {
        Ok(()) => {
            result["classifier"] = shaper.classifier().into();
            result["shaped_load"] = measure(true, &hi, &lo)?;
            let counters: Value =
                serde_json::from_str(&command("tc", &["-s", "-j", "class", "show", "dev", "lo"])?)?;
            for suffix in [":10", ":30"] {
                ensure!(
                    counters
                        .as_array()
                        .context("class statistics")?
                        .iter()
                        .any(
                            |c| c["handle"].as_str().is_some_and(|h| h.ends_with(suffix))
                                && c["stats"]["bytes"]
                                    .as_u64()
                                    .or_else(|| c["bytes"].as_u64())
                                    .unwrap_or_default()
                                    > 0
                        ),
                    "priority class {suffix} has no classified traffic: {counters}"
                );
            }
            result["class_counters"] = counters;
            // Drop without calling restore, matching an abrupt daemon exit.
            drop(shaper);
            let _recovered = Shaper::new(dir)?;
            result["crash_recovery_verified"] = true.into();
            // Model the same 4 Mbit/s bottleneck with a FIFO queue in the baseline.
            command(
                "tc",
                &[
                    "qdisc", "add", "dev", "lo", "root", "handle", "1:", "tbf", "rate", "4mbit",
                    "burst", "16kb", "latency", "100ms",
                ],
            )?;
            result["fifo_load"] = measure(true, &hi, &lo)?;
            command("tc", &["qdisc", "del", "dev", "lo", "root", "handle", "1:"])?;
        }
        Err(e) => result["shaping_unavailable"] = format!("{e:#}").into(),
    }
    let after = command("tc", &["-j", "qdisc", "show", "dev", "lo"])?;
    ensure!(
        serde_json::from_str::<Value>(&after)? == serde_json::from_str::<Value>(&original)?
            && !dir.join("queue.json").exists(),
        "rollback did not restore original qdisc"
    );
    result["original_queue_verified"] = true.into();
    Ok(result)
}
fn main() -> Result<()> {
    let ns = fs::read_link("/proc/self/ns/net")?;
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.is_empty() {
        let status = Command::new("unshare")
            .args(["--user", "--map-root-user", "--net", "--"])
            .arg(env::current_exe()?)
            .arg("--isolated")
            .arg(ns)
            .status()?;
        ensure!(status.success(), "namespace benchmark failed");
        return Ok(());
    }
    ensure!(
        args.len() == 2 && args[0] == "--isolated" && args[1] != ns,
        "refusing to run outside a fresh network namespace"
    );
    let links: Value = serde_json::from_str(&command("ip", &["-j", "link", "show"])?)?;
    ensure!(
        links
            .as_array()
            .is_some_and(|a| a.len() == 1 && a[0]["ifname"] == "lo"),
        "fresh namespace must contain only loopback"
    );
    let dir = env::temp_dir().join(format!("booster-queue-bench-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let result = trial(&dir);
    fs::remove_dir_all(dir)?;
    println!("{}", serde_json::to_string_pretty(&result?)?);
    Ok(())
}
