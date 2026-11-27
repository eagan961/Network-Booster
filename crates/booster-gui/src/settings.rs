use crate::{
    service::{Action, Service},
    shared::*,
};
use booster_core::{Mode, Request, Settings};
use gtk::prelude::*;
use std::{cell::RefCell, fs, io, path::PathBuf, rc::Rc};
#[derive(Default, Clone, PartialEq, Eq)]
pub struct Preferences {
    pub theme: u32,
    pub minimized: bool,
    pub tray: bool,
}
impl Preferences {
    fn path() -> PathBuf {
        gtk::glib::user_config_dir()
            .join("network-booster")
            .join("desktop")
    }
    pub fn read() -> Self {
        let raw = fs::read_to_string(Self::path()).unwrap_or_default();
        Self {
            theme: raw
                .lines()
                .find_map(|s| s.strip_prefix("theme=")?.parse::<u32>().ok())
                .filter(|i| *i <= 2)
                .unwrap_or(0),
            minimized: raw.lines().any(|s| s == "minimized=true"),
            tray: raw.lines().any(|s| s == "tray=true"),
        }
    }
    fn write(&self) -> io::Result<()> {
        let path = Self::path();
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        fs::write(
            &tmp,
            format!(
                "theme={}\nminimized={}\ntray={}\n",
                self.theme, self.minimized, self.tray
            ),
        )?;
        fs::rename(tmp, path)
    }
    pub fn apply_theme(&self) {
        if let Some(gtk) = gtk::Settings::default() {
            if self.theme == 0 {
                gtk.reset_property("gtk-application-prefer-dark-theme")
            } else {
                gtk.set_gtk_application_prefer_dark_theme(self.theme == 2);
            }
        }
    }
}

fn field(page: &gtk::Box, name: &str, input: &impl IsA<gtk::Widget>) {
    let r = row();
    let l = label(name);
    l.set_hexpand(true);
    r.append(&l);
    r.append(input);
    page.append(&r);
}
pub struct Form {
    pub view: gtk::ScrolledWindow,
    pub network: gtk::Box,
    iface: gtk::Entry,
    rate: gtk::SpinButton,
    estimate: gtk::Switch,
    cooldown: gtk::SpinButton,
    persist: gtk::Switch,
    previous: RefCell<Option<Settings>>,
    system_service: ServicePanel,
    desktop_service: ServicePanel,
}

struct ServicePanel {
    status: gtk::Label,
    feedback: gtk::Label,
    controls: gtk::Box,
}

impl ServicePanel {
    fn new(body: &gtk::Box, bus: &Bus, service: Service) -> Self {
        body.append(&title(service.title()));
        let status = label("Checking service status…");
        body.append(&status);
        let controls = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let feedback = label("");
        feedback.set_selectable(true);
        feedback.set_wrap(true);
        feedback.set_visible(false);
        let startup = if service == Service::System {
            "Start at boot"
        } else {
            "Start at sign-in"
        };
        for (caption, actions) in [
            ("Service", Action::LIFECYCLE.as_slice()),
            (startup, Action::STARTUP.as_slice()),
        ] {
            let buttons = row();
            for &action in actions {
                let button = gtk::Button::with_label(action.label());
                let bus = bus.clone();
                let controls = controls.downgrade();
                let feedback = feedback.clone();
                button.connect_clicked(move |_| {
                    if bus.send(Job::Service(service, Some(action))).is_ok() {
                        if let Some(controls) = controls.upgrade() {
                            controls.set_sensitive(false);
                        }
                        feedback.set_text("Waiting for systemd…");
                        feedback.set_visible(true);
                    }
                });
                buttons.append(&button);
            }
            field(&controls, caption, &buttons);
        }
        let refresh = gtk::Button::with_label("Refresh status");
        let refresh_bus = bus.clone();
        refresh.connect_clicked(move |_| {
            let _ = refresh_bus.send(Job::Service(service, None));
        });
        field(&controls, "Status", &refresh);
        if service == Service::System {
            let repair = gtk::Button::with_label("Repair Installation");
            let repair_bus = bus.clone();
            let repair_controls = controls.downgrade();
            let repair_feedback = feedback.clone();
            repair.connect_clicked(move |_| {
                if repair_bus.send(Job::Repair).is_ok() {
                    if let Some(controls) = repair_controls.upgrade() {
                        controls.set_sensitive(false);
                    }
                    repair_feedback.set_text("Checking installation…");
                    repair_feedback.set_visible(true);
                }
            });
            controls.append(&repair);
        }
        controls.set_sensitive(false);
        body.append(&controls);
        body.append(&feedback);
        let _ = bus.send(Job::Service(service, None));
        Self {
            status,
            feedback,
            controls,
        }
    }

    fn update(&self, status: &str, feedback: &str) {
        self.status.set_text(status);
        self.feedback.set_text(feedback);
        self.feedback.set_visible(!feedback.is_empty());
        self.controls.set_sensitive(true);
    }
}

impl Form {
    pub fn new(bus: &Bus) -> Rc<Self> {
        let body = page();
        let network = gtk::Box::new(gtk::Orientation::Vertical, 8);
        body.append(&network);
        network.append(&title("Bandwidth & priority"));
        let iface = gtk::Entry::builder()
            .placeholder_text("Automatic route")
            .max_length(15)
            .build();
        field(&network, "Network interface", &iface);
        let rate = gtk::SpinButton::with_range(0., 10_000_000., 64.);
        field(&network, "Upload capacity (kbit/s, 0 for unset)", &rate);
        let estimate = gtk::Switch::new();
        field(
            &network,
            "Estimate bandwidth from observed traffic",
            &estimate,
        );
        let cooldown = gtk::SpinButton::with_range(2., 300., 1.);
        field(&network, "Priority cooldown (seconds)", &cooldown);
        let persist = gtk::Switch::new();
        field(
            &network,
            "Save application priorities across restarts",
            &persist,
        );
        let buttons = row();
        let save = gtk::Button::with_label("Apply settings");
        save.add_css_class("suggested-action");
        buttons.append(&save);
        let reset = gtk::Button::with_label("Reset network settings");
        buttons.append(&reset);
        network.append(&buttons);
        let error = label("");
        error.set_wrap(true);
        error.set_visible(false);
        body.append(&error);
        body.append(&title("Desktop"));
        let theme = gtk::ComboBoxText::new();
        for t in ["System", "Light", "Dark"] {
            theme.append_text(t);
        }
        let prefs = Preferences::read();
        theme.set_active(Some(prefs.theme));
        field(&body, "Appearance", &theme);
        let minimized = gtk::Switch::builder().active(prefs.minimized).build();
        field(&body, "Open window minimized", &minimized);
        let prefs = Rc::new(RefCell::new(prefs));
        let change_theme = prefs.clone();
        let err = error.clone();
        theme.connect_changed(move |combo| {
            let mut prefs = change_theme.borrow_mut();
            prefs.theme = combo.active().unwrap_or(0);
            prefs.apply_theme();
            show_result(&err, prefs.write());
        });
        let err = error.clone();
        let minimize_prefs = prefs.clone();
        minimized.connect_active_notify(move |s| {
            let mut prefs = minimize_prefs.borrow_mut();
            prefs.minimized = s.is_active();
            show_result(&err, prefs.write());
        });
        let tray = gtk::Switch::new();
        field(&body, "Show system tray icon", &tray);
        let tray_status = label("");
        tray_status.set_wrap(true);
        tray_status.set_visible(false);
        body.append(&tray_status);
        let tray_pref = prefs.borrow().tray;
        let unregister = RefCell::new(None::<Box<dyn FnOnce()>>);
        let err = error.clone();
        tray.connect_active_notify(move |switch| {
            if let Some(cleanup) = unregister.take() {
                cleanup();
            }
            tray_status.set_visible(false);
            let enabled = switch.is_active();
            let mut p = prefs.borrow_mut();
            p.tray = enabled;
            show_result(&err, p.write());
            if enabled {
                let (tx, rx) = std::sync::mpsc::channel();
                match crate::tray::register(tx) {
                    Ok(cleanup) => {
                        unregister.replace(Some(Box::new(cleanup)));
                        let indicator = tray_status.clone();
                        gtk::glib::timeout_add_local(
                            std::time::Duration::from_secs(1),
                            move || loop {
                                match rx.try_recv() {
                                    Ok(msg) => {
                                        indicator.set_text(&msg);
                                        indicator.set_visible(!msg.is_empty());
                                    }
                                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                                        return gtk::glib::ControlFlow::Continue
                                    }
                                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                        return gtk::glib::ControlFlow::Break
                                    }
                                }
                            },
                        );
                    }
                    Err(e) => {
                        tray_status.set_text(&format!("Tray unavailable · {e}"));
                        tray_status.set_visible(true);
                    }
                }
            }
        });
        tray.set_active(tray_pref);
        let desktop_service = ServicePanel::new(&body, bus, Service::Desktop);
        let system_service = ServicePanel::new(&body, bus, Service::System);
        let restore = gtk::Button::with_label("Disable shaping and restore network configuration");
        let send = bus.clone();
        restore.connect_clicked(move |_| request(&send, Request::SetMode(Mode::Disabled)));
        network.append(&restore);
        let form = Rc::new(Self {
            view: scroll(&body),
            network,
            iface,
            rate,
            estimate,
            cooldown,
            persist,
            previous: RefCell::default(),
            system_service,
            desktop_service,
        });
        let weak = Rc::downgrade(&form);
        let send = bus.clone();
        save.connect_clicked(move |_| {
            if let Some(form) = weak.upgrade() {
                let name = form.iface.text();
                let settings = Settings {
                    interface: if name.trim().is_empty() {
                        None
                    } else {
                        Some(name.trim().into())
                    },
                    upload_kbit: form.rate.value_as_int() as u32,
                    estimate: form.estimate.is_active(),
                    cooldown_secs: form.cooldown.value_as_int() as u32,
                    persist: form.persist.is_active(),
                };
                match settings.validate() {
                    Ok(()) => {
                        error.set_visible(false);
                        request(&send, Request::Configure(settings));
                    }
                    Err(e) => {
                        error.set_text(&e.to_string());
                        error.set_visible(true);
                    }
                }
            }
        });
        let send = bus.clone();
        let weak = Rc::downgrade(&form);
        reset.connect_clicked(move |_| {
            if let Some(f) = weak.upgrade() {
                f.previous.replace(None);
            }
            request(&send, Request::ResetSettings)
        });
        form
    }
    pub fn update_service(&self, service: Service, status: &str, feedback: &str) {
        let panel = match service {
            Service::System => &self.system_service,
            Service::Desktop => &self.desktop_service,
        };
        panel.update(status, feedback);
    }

    pub fn update(&self, s: &Settings) {
        if self.previous.borrow().as_ref() == Some(s) {
            return;
        }
        self.iface.set_text(s.interface.as_deref().unwrap_or(""));
        self.rate.set_value(s.upload_kbit.into());
        self.cooldown.set_value(s.cooldown_secs.into());
        self.estimate.set_active(s.estimate);
        self.persist.set_active(s.persist);
        self.previous.replace(Some(s.clone()));
    }
}
fn show_result(label: &gtk::Label, result: io::Result<()>) {
    if let Err(e) = result {
        label.set_text(&format!("Could not save desktop preferences · {e}"));
        label.set_visible(true);
    } else {
        label.set_visible(false);
    }
}
