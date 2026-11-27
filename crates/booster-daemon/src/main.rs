//! System service entry point. Session mode can only monitor.
mod notify;
mod policy;
use anyhow::{bail, ensure, Context, Result};
use booster_core::*;
use booster_monitor::Monitor;
use booster_network::Shaper;
use policy::Engine;
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::Write,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
type Job = (Request, mpsc::SyncSender<booster_ipc::Reply>);
fn load(dir: &Path) -> Result<Config> {
    let p = dir.join("settings.json");
    let cfg: Config = match fs::read(p) {
        Ok(v) => serde_json::from_slice(&v)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(e.into()),
    };
    cfg.settings.validate()?;
    Ok(cfg)
}
fn save(dir: &Path, c: &Config) -> Result<()> {
    let mut disk = c.clone();
    if !disk.settings.persist {
        disk.preferences.clear();
    }
    let path = dir.join("settings.new");
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    f.write_all(&serde_json::to_vec_pretty(&disk)?)?;
    f.sync_all()?;
    fs::rename(path, dir.join("settings.json"))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}
fn change(old: &Config, r: Request, apps: &[App]) -> Result<Config> {
    let mut c = old.clone();
    match r {
        Request::Status => {}
        Request::SetMode(m) => c.mode = m,
        Request::SetPriority { id, priority } => {
            ensure!(
                id.len() <= 4096
                    && (apps.iter().any(|a| a.id == id) || c.preferences.contains_key(&id)),
                "unknown application ID"
            );
            if let Some(v) = priority {
                c.preferences.insert(id, v);
            } else {
                c.preferences.remove(&id);
            }
        }
        Request::ResetAll => c.preferences.clear(),
        Request::Configure(s) => {
            s.validate()?;
            c.settings = s
        }
        Request::ResetSettings => c = Config::default(),
    };
    Ok(c)
}
fn serve(listener: UnixListener, tx: mpsc::SyncSender<Job>) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { break };
        if let Err(error) = exchange(&mut stream, &tx) {
            let _ = booster_ipc::reply(&mut stream, &Err(error.to_string()));
        }
    }
}
fn exchange(s: &mut UnixStream, tx: &mpsc::SyncSender<Job>) -> Result<()> {
    booster_ipc::deadlines(s)?;
    let request = booster_ipc::read_request(s)?;
    let (reply, rx) = mpsc::sync_channel(1);
    tx.send((request, reply))?;
    booster_ipc::reply(s, &rx.recv_timeout(Duration::from_secs(12))?)
}
fn enforce(engine: &mut Engine, c: &Config, shaper: &mut Option<Shaper>) -> Result<()> {
    let rules = engine.apply(c);
    let rate = engine.rate(c);
    engine.snapshot.backend = Backend::DesktopMonitor;
    let Some(shaper) = shaper else {
        engine.snapshot.shaping = "Private desktop session".into();
        return Ok(());
    };
    engine.snapshot.backend = Backend::SystemMonitor;

    let interface = engine.snapshot.interface.as_deref();
    let (target, status) = if c.mode == Mode::Disabled {
        (None, "Traffic optimization is disabled".into())
    } else if c.settings.interface.is_some() && c.settings.interface.as_deref() != interface {
        (None, "Waiting for the selected interface".into())
    } else if interface.is_none() {
        (None, "Waiting for a network interface".into())
    } else if rate < 64 {
        (None, "Waiting for upload capacity".into())
    } else if !engine.snapshot.congested {
        (None, "Waiting for upload pressure".into())
    } else {
        (interface, format!("Managing upload at {rate} kbit/s"))
    };
    if let Err(error) = shaper.reconcile(target, rate, &rules) {
        engine.snapshot.shaping = format!("Shaping unavailable: {error:#}");
        return Err(error);
    }
    if target.is_some() {
        engine.snapshot.backend = Backend::Optimizing;
    }
    engine.snapshot.shaping = status;
    Ok(())
}

fn apply_change(
    dir: &Path,
    current: &mut Config,
    next: Config,
    engine: &mut Engine,
    shaper: &mut Option<Shaper>,
) -> Result<bool> {
    let refresh = next.settings.interface != current.settings.interface;
    let result = enforce(engine, &next, shaper).and_then(|()| save(dir, &next));
    if let Err(error) = result {
        if let Err(rollback) = enforce(engine, current, shaper) {
            bail!("{error:#}; restoring previous network settings failed: {rollback:#}");
        }
        return Err(error);
    }
    *current = next;
    Ok(refresh)
}
fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let system_dir = PathBuf::from("/var/lib/network-booster");
    let (dir, socket, session, restore_only) = match args.as_slice() {
        [] => (
            system_dir,
            PathBuf::from(booster_ipc::SYSTEM_SOCKET),
            false,
            false,
        ),
        [flag] if flag == "--restore-only" => (
            system_dir,
            PathBuf::from(booster_ipc::SYSTEM_SOCKET),
            false,
            true,
        ),
        [flag, path] if flag == "--session" => (
            PathBuf::from(path),
            PathBuf::from(path).join("control.sock"),
            true,
            false,
        ),
        _ => bail!("usage: booster-daemon [--session PRIVATE-DIRECTORY | --restore-only]"),
    };
    if session {
        if !dir.exists() {
            DirBuilder::new().mode(0o700).create(&dir)?;
        }
        let m = fs::symlink_metadata(&dir)?;
        // SAFETY: geteuid has no arguments and no failure case.
        ensure!(
            m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
            "session directory must be private and owned by the caller"
        );
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("daemon.lock"))?;
    lock.try_lock()
        .context("another daemon owns state directory")?;
    let mut shaper = if session {
        None
    } else {
        Some(Shaper::new(&dir)?)
    };
    if restore_only {
        return Ok(());
    }
    let mut c = load(&dir)?;
    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, stop.clone())?;
    }
    if socket.exists() {
        fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(
        &socket,
        fs::Permissions::from_mode(if session { 0o600 } else { 0o660 }),
    )?;
    let (tx, rx) = mpsc::sync_channel(8);
    thread::spawn(move || serve(listener, tx));
    notify::ready().context("notify systemd that the control socket is ready")?;
    let mut mon = Monitor::default();
    let mut engine = Engine::default();
    let mut due = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= due {
            let s = mon.sample(c.settings.interface.as_deref());
            let busy = s.rx_bps.saturating_add(s.tx_bps) > 4096;
            engine.observe(
                s,
                &c,
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            );
            let _ = enforce(&mut engine, &c, &mut shaper);
            due = Instant::now() + Duration::from_secs(if busy { 2 } else { 5 });
        }
        if let Ok((r, reply)) = rx.recv_timeout(
            due.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(1)),
        ) {
            let result = (|| -> Result<Snapshot> {
                if !matches!(r, Request::Status) {
                    let next = change(&c, r, &engine.snapshot.apps)?;
                    if apply_change(&dir, &mut c, next, &mut engine, &mut shaper)? {
                        due = Instant::now();
                    }
                }
                Ok(engine.snapshot.clone())
            })();
            let _ = reply.send(result.map_err(|e| format!("{e:#}")));
        }
    }
    if let Some(s) = &mut shaper {
        s.restore()?;
    }
    fs::remove_file(socket)?;
    Ok(())
}
fn main() -> Result<()> {
    run()
}
