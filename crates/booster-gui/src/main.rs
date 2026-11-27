//! Unprivileged GTK client. All socket and systemd calls run off the GTK thread.
mod apps;
mod graph;
mod service;
mod settings;
mod shared;
mod tray;
use booster_core::{Backend, Mode, Priority, Request, Snapshot};
use gtk::{glib, prelude::*};
use service::Service;
use shared::*;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender},
    time::Duration,
};

enum Event {
    Snapshot(Snapshot, PathBuf),
    Offline(String),
    Feedback(String),
    Service(Service, String, String),
}

fn worker(rx: Receiver<Job>, tx: Sender<Event>) {
    let system = Path::new(booster_ipc::SYSTEM_SOCKET);
    let explicit = std::env::var_os("BOOSTER_USER_SERVICE")
        .is_none()
        .then(|| std::env::var_os("BOOSTER_SOCKET").map(PathBuf::from))
        .flatten();
    let desktop = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local/state"))
        .join("network-booster-session/control.sock");
    let mut tried_desktop = false;
    let status =
        |path: &Path| booster_ipc::call_at(path, &Request::Status).map(|s| (s, path.to_path_buf()));
    loop {
        let snapshot = match &explicit {
            Some(path) => status(path),
            None => status(system).or_else(|system_error| {
                if !tried_desktop {
                    tried_desktop = true;
                    for args in [
                        &["--user", "daemon-reload"][..],
                        &["--user", "--no-block", "start", Service::Desktop.unit()],
                    ] {
                        let _ = Command::new("/usr/bin/systemctl")
                            .args(args)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                }
                status(&desktop).map_err(|_| system_error)
            }),
        };
        let event = match snapshot {
            Ok((s, path)) => Event::Snapshot(s, path),
            Err(error) => Event::Offline(format!("Daemon unavailable · {error:#}")),
        };
        if tx.send(event).is_err() {
            return;
        }
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Job::Request(path, req)) => {
                let text = match booster_ipc::call_at(&path, &req) {
                    Ok(_) => String::new(),
                    Err(error) => format!("Change failed · {error:#}"),
                };
                let _ = tx.send(Event::Feedback(text));
            }
            Ok(Job::Service(service, action)) => {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let (status, feedback) = service.run(action);
                    let _ = tx.send(Event::Service(service, status, feedback));
                });
            }
            Ok(Job::Repair) => {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let feedback = service::repair_installation();
                    let (status, _) = Service::System.run(None);
                    let _ = tx.send(Event::Service(Service::System, status, feedback));
                });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}
fn metric(r: &gtk::Box, title: &str) -> gtk::Label {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 4);
    b.set_hexpand(true);
    let l = label(title);
    l.add_css_class("dim-label");
    b.append(&l);
    let v = label("—");
    v.add_css_class("title-3");
    b.append(&v);
    r.append(&b);
    v
}
fn main() -> glib::ExitCode {
    let app = gtk::Application::builder()
        .application_id("org.networkbooster.Desktop")
        .build();
    app.connect_activate(|app| {
        if let Some(win) = app.active_window() {
            win.present()
        } else {
            build(app)
        }
    });
    app.run()
}
fn build(application: &gtk::Application) {
    let prefs = settings::Preferences::read();
    prefs.apply_theme();
    let window = gtk::ApplicationWindow::builder()
        .application(application)
        .title("Network Booster")
        .default_width(900)
        .default_height(660)
        .build();
    window.set_icon_name(Some("network-booster"));
    let shell = gtk::Box::new(gtk::Orientation::Vertical, 4);
    window.set_child(Some(&shell));
    let stack = gtk::Stack::builder()
        .vexpand(true)
        .hexpand(true)
        .hhomogeneous(false)
        .vhomogeneous(false)
        .build();
    let switcher = gtk::StackSwitcher::builder()
        .stack(&stack)
        .halign(gtk::Align::Center)
        .build();
    switcher.set_margin_top(8);
    switcher.set_margin_bottom(4);
    shell.append(&switcher);
    let feedback = label("");
    feedback.set_selectable(true);
    feedback.set_wrap(true);
    feedback.set_margin_start(20);
    feedback.set_visible(false);
    shell.append(&feedback);
    let status = label("Connecting to the daemon…");
    status.set_selectable(true);
    status.set_wrap(true);
    status.set_margin_start(20);
    shell.append(&status);
    shell.append(&stack);
    let (jobs, rx) = mpsc::channel();
    let bus = Bus {
        tx: jobs,
        endpoint: Rc::new(RefCell::new(None)),
    };
    let (send, events) = mpsc::channel();
    std::thread::spawn(move || worker(rx, send));
    let dash = page();
    let dashboard = scroll(&dash);
    stack.add_titled(&dashboard, Some("dashboard"), "Dashboard");
    let controls = row();
    let heading = title("Network Booster");
    heading.set_hexpand(true);
    controls.append(&heading);
    let picker = gtk::ComboBoxText::new();
    picker.append_text("Automatic");
    picker.append_text("Manual");
    picker.set_active(Some(0));
    picker.set_tooltip_text(Some("Operating mode"));
    controls.append(&picker);
    let enabled = gtk::Switch::new();
    enabled.set_valign(gtk::Align::Center);
    enabled.set_tooltip_text(Some(
        "Allow upload optimization when congestion is detected",
    ));
    controls.append(&enabled);
    dash.append(&controls);
    let guard = Rc::new(Cell::new(false));
    let g = guard.clone();
    let bus1 = bus.clone();
    let picker1 = picker.clone();
    enabled.connect_active_notify(move |s| {
        if !g.get() {
            request(
                &bus1,
                Request::SetMode(if !s.is_active() {
                    Mode::Disabled
                } else if picker1.active() == Some(1) {
                    Mode::Manual
                } else {
                    Mode::Automatic
                }),
            )
        }
    });
    let g = guard.clone();
    let bus1 = bus.clone();
    let enabled1 = enabled.clone();
    picker.connect_changed(move |c| {
        if !g.get() && enabled1.is_active() {
            request(
                &bus1,
                Request::SetMode(if c.active() == Some(1) {
                    Mode::Manual
                } else {
                    Mode::Automatic
                }),
            )
        }
    });
    let link = label("Waiting for interface");
    link.add_css_class("heading");
    dash.append(&link);
    let speed = row();
    let down = metric(&speed, "↓ Download");
    let up = metric(&speed, "↑ Upload");
    let latency = metric(&speed, "TCP latency");
    dash.append(&speed);
    let graph = graph::Graph::new(false);
    dash.append(&graph.area);
    let info = label("");
    info.set_wrap(true);
    dash.append(&info);
    let warnings = label("");
    warnings.set_wrap(true);
    warnings.set_selectable(true);
    warnings.add_css_class("dim-label");
    dash.append(&warnings);
    let apps = apps::Apps::new(&bus);
    stack.add_titled(&apps.page, Some("apps"), "Applications");
    let stats = page();
    let stats_page = scroll(&stats);
    stack.add_titled(&stats_page, Some("stats"), "Statistics");
    stats.append(&title("Traffic history"));
    stats.append(&label("↓ Download (green)    ↑ Upload (blue)"));
    let history = graph::Graph::new(false);
    stats.append(&history.area);
    stats.append(&title("TCP latency"));
    let rtt = graph::Graph::new(true);
    stats.append(&rtt.area);
    stats.append(&title("Traffic by current priority"));
    let distribution = label("");
    distribution.set_selectable(true);
    stats.append(&distribution);
    stats.append(&title("Application usage"));
    let usage = label("");
    usage.set_selectable(true);
    usage.set_wrap(true);
    stats.append(&usage);
    let form = settings::Form::new(&bus);
    let endpoint = bus.endpoint.clone();
    stack.add_titled(&form.view, Some("settings"), "Settings");
    for w in [&controls, &apps.page, &form.network] {
        w.set_sensitive(false)
    }
    let weak = window.downgrade();
    glib::timeout_add_local(Duration::from_millis(250), move || {
        if weak.upgrade().is_none() {
            return glib::ControlFlow::Break;
        }
        for event in events.try_iter() {
            match event {
                Event::Feedback(msg) => {
                    feedback.set_text(&msg);
                    feedback.set_visible(!msg.is_empty());
                }
                Event::Service(service, status, feedback) => {
                    form.update_service(service, &status, &feedback);
                }
                Event::Offline(msg) => {
                    endpoint.replace(None);
                    info.set_text("Optimization status unavailable");
                    status.set_text(&msg);
                    status.set_visible(true);
                    for w in [&controls, &apps.page, &form.network] {
                        w.set_sensitive(false)
                    }
                }
                Event::Snapshot(s, path) => {
                    endpoint.replace(Some(path));
                    status.set_visible(false);
                    for w in [&controls, &apps.page, &form.network] {
                        w.set_sensitive(true)
                    }
                    guard.set(true);
                    let system_backend =
                        matches!(s.backend, Backend::SystemMonitor | Backend::Optimizing);
                    controls.set_sensitive(system_backend);
                    enabled.set_active(system_backend && s.mode != Mode::Disabled);
                    if s.mode != Mode::Disabled {
                        picker.set_active(Some(u32::from(s.mode == Mode::Manual)));
                    }
                    guard.set(false);
                    form.update(&s.settings);
                    link.set_text(&format!(
                        "{}   ·   {} mode",
                        s.interface.as_deref().unwrap_or("No interface"),
                        mode(s.mode)
                    ));
                    down.set_text(&rate(Some(s.rx_bps)));
                    up.set_text(&rate(Some(s.tx_bps)));
                    latency.set_text(
                        &s.rtt_ms
                            .map_or_else(|| "—".into(), |v| format!("{v:.1} ms")),
                    );
                    info.set_text(&format!(
                        "{} · {}\n{} · {} high priority assignments",
                        match s.backend {
                            Backend::DesktopMonitor => "Monitoring only (desktop)",
                            Backend::SystemMonitor => "Monitoring only (system)",
                            Backend::Optimizing => "Active upload optimization",
                            Backend::Unverified => "Optimization status unverified",
                        },
                        s.shaping,
                        if s.congested {
                            "Congestion detected"
                        } else {
                            "No congestion detected"
                        },
                        s.apps
                            .iter()
                            .filter(|a| a.effective == Priority::High)
                            .count()
                    ));
                    warnings.set_text(&s.warnings.join("\n"));
                    graph.update(&s.history);
                    history.update(&s.history);
                    rtt.update(&s.history);
                    apps.update(&s.apps);
                    let breakdown = [Priority::High, Priority::Normal, Priority::Low]
                        .iter()
                        .map(|p| {
                            let totals = s.apps.iter().filter(|a| a.effective == *p).fold(
                                (0u64, 0u64),
                                |(r, t), a| {
                                    (
                                        r.saturating_add(a.rx_bps.unwrap_or(0)),
                                        t.saturating_add(a.tx_bps.unwrap_or(0)),
                                    )
                                },
                            );
                            format!(
                                "{}   ↓ {}    ↑ {}",
                                priority(*p),
                                rate(Some(totals.0)),
                                rate(Some(totals.1))
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    distribution.set_text(&breakdown);
                    let mut by_usage: Vec<_> = s
                        .apps
                        .iter()
                        .filter(|a| a.rx_bytes > 0 || a.tx_bytes > 0)
                        .collect();
                    by_usage
                        .sort_by_key(|a| std::cmp::Reverse(a.rx_bytes.saturating_add(a.tx_bytes)));
                    usage.set_text(&if by_usage.is_empty() {
                        "Waiting for attributed traffic".into()
                    } else {
                        by_usage
                            .into_iter()
                            .take(12)
                            .map(|a| {
                                format!(
                                    "{}   ↓ {}    ↑ {}",
                                    a.name,
                                    bytes(a.rx_bytes),
                                    bytes(a.tx_bytes)
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    });
                }
            }
        }
        glib::ControlFlow::Continue
    });
    window.present();
    if prefs.minimized {
        window.minimize();
    }
}
