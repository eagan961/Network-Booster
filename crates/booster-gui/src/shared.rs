use crate::service::{Action, Service};
use booster_core::{Mode, Priority, Request};
use gtk::prelude::*;
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::mpsc::Sender};

pub enum Job {
    Request(PathBuf, Request),
    Repair,
    Service(Service, Option<Action>),
}
#[derive(Clone)]
pub struct Bus {
    pub tx: Sender<Job>,
    pub endpoint: Rc<RefCell<Option<PathBuf>>>,
}

impl Bus {
    pub fn send(&self, job: Job) -> Result<(), std::sync::mpsc::SendError<Job>> {
        self.tx.send(job)
    }
}

pub fn request(bus: &Bus, req: Request) {
    if let Some(path) = bus.endpoint.borrow().clone() {
        let _ = bus.send(Job::Request(path, req));
    }
}
pub fn label(value: &str) -> gtk::Label {
    let widget = gtk::Label::new(Some(value));
    widget.set_xalign(0.);
    widget
}
pub fn page() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 14);
    b.set_margin_start(20);
    b.set_margin_end(20);
    b.set_margin_top(16);
    b.set_margin_bottom(16);
    b
}
pub fn row() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, 10)
}
pub fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .child(child)
        .hexpand(true)
        .vexpand(true)
        .build()
}
pub fn title(text: &str) -> gtk::Label {
    let l = label(text);
    l.add_css_class("title-2");
    l
}
pub fn bytes(n: u64) -> String {
    let mut value = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if value < 1024. || unit == "GiB" {
            return if unit == "B" {
                format!("{n} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.;
    }
    unreachable!()
}
pub fn rate(n: Option<u64>) -> String {
    n.map(|n| format!("{}/s", bytes(n)))
        .unwrap_or_else(|| "—".into())
}
pub fn priority(p: Priority) -> &'static str {
    match p {
        Priority::High => "High",
        Priority::Normal => "Normal",
        Priority::Low => "Low",
    }
}
pub fn mode(p: Mode) -> &'static str {
    match p {
        Mode::Disabled => "Disabled",
        Mode::Automatic => "Automatic",
        Mode::Manual => "Manual",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_missing_and_idle_rates() {
        assert_eq!(rate(None), "—");
        assert_eq!(rate(Some(0)), "0 B/s");
        assert_eq!(rate(Some(1024)), "1.0 KiB/s");
    }
}
