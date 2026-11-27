use crate::shared::*;
use booster_core::{App, Priority, Request};
use gtk::{gio, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::Path,
    rc::Rc,
};

const PAGE_SIZE: usize = 25;
struct Entry {
    strip: gtk::Box,
    details: gtk::Label,
    status: gtk::Label,
    rates: gtk::Label,
    priority: gtk::ComboBoxText,
    syncing: Rc<Cell<bool>>,
}
fn combo(items: &[&str]) -> gtk::ComboBoxText {
    let c = gtk::ComboBoxText::new();
    for item in items {
        c.append_text(item);
    }
    c.set_active(Some(0));
    c
}
fn value(p: Option<Priority>) -> u32 {
    match p {
        None => 0,
        Some(Priority::High) => 1,
        Some(Priority::Normal) => 2,
        Some(Priority::Low) => 3,
    }
}
fn selected(v: Option<u32>) -> Option<Priority> {
    match v {
        Some(1) => Some(Priority::High),
        Some(2) => Some(Priority::Normal),
        Some(3) => Some(Priority::Low),
        _ => None,
    }
}
fn active(app: &App) -> bool {
    app.rx_bps.unwrap_or(0) > 0 || app.tx_bps.unwrap_or(0) > 0
}
fn activity(app: &App) -> &'static str {
    if active(app) {
        "Transferring"
    } else if app.connections > 0 {
        "Connected"
    } else {
        "No observed flow"
    }
}

pub struct Apps {
    pub page: gtk::Box,
    list: gtk::Box,
    search: gtk::SearchEntry,
    priority: gtk::ComboBoxText,
    activity: gtk::ComboBoxText,
    sort: gtk::ComboBoxText,
    index: Cell<usize>,
    count: gtk::Label,
    back: gtk::Button,
    next: gtk::Button,
    data: RefCell<Vec<App>>,
    entries: RefCell<HashMap<String, Entry>>,
    icons: HashMap<String, gio::Icon>,
    bus: Bus,
}
impl Apps {
    pub fn new(bus: &Bus) -> Rc<Self> {
        let page = page();
        page.append(&title("Applications"));
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search by application, identifier or PID"));
        page.append(&search);
        let bar = row();
        page.append(&bar);
        let priority = combo(&["All priorities", "High", "Normal", "Low"]);
        let activity = combo(&[
            "All activity",
            "Transferring",
            "Connected",
            "No observed flow",
        ]);
        let sort = combo(&["Most bandwidth", "Name", "Most download", "Most upload"]);
        for (widget, tip) in [
            (&priority, "Filter by effective priority"),
            (&activity, "Filter by observed activity"),
            (&sort, "Sort applications"),
        ] {
            widget.set_tooltip_text(Some(tip));
            bar.append(widget);
        }
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        page.append(&scroll(&list));
        let foot = row();
        page.append(&foot);
        let count = label("");
        count.set_hexpand(true);
        foot.append(&count);
        let back = gtk::Button::with_label("Previous");
        let next = gtk::Button::with_label("Next");
        foot.append(&back);
        foot.append(&next);
        let reset = gtk::Button::with_label("Reset all priorities…");
        foot.append(&reset);
        let send = bus.clone();
        reset.connect_clicked(move |button| {
            let dialog = gtk::MessageDialog::builder()
                .modal(true)
                .message_type(gtk::MessageType::Question)
                .text("Reset every application to Automatic?")
                .secondary_text("This clears all saved manual priorities.")
                .build();
            if let Some(win) = button.root().and_downcast::<gtk::Window>() {
                dialog.set_transient_for(Some(&win));
            }
            dialog.add_button("Cancel", gtk::ResponseType::Cancel);
            dialog.add_button("Reset priorities", gtk::ResponseType::Accept);
            let send = send.clone();
            dialog.connect_response(move |dialog, response| {
                if response == gtk::ResponseType::Accept {
                    request(&send, Request::ResetAll)
                }
                dialog.close();
            });
            dialog.present();
        });
        let mut icons = HashMap::new();
        for info in gio::AppInfo::all() {
            if let Some(icon) = info.icon() {
                let exec = info.executable();
                if let Some(key) = exec.file_name().and_then(|s| s.to_str()) {
                    icons.entry(key.to_lowercase()).or_insert(icon.clone());
                }
                if let Some(key) = info.id() {
                    icons.insert(key.trim_end_matches(".desktop").to_lowercase(), icon);
                }
            }
        }
        let model = Rc::new(Self {
            page,
            list,
            search,
            priority,
            activity,
            sort,
            index: Cell::default(),
            count,
            back,
            next,
            data: RefCell::default(),
            entries: RefCell::default(),
            icons,
            bus: bus.clone(),
        });
        let weak = Rc::downgrade(&model);
        model.search.connect_search_changed(move |_| {
            if let Some(s) = weak.upgrade() {
                s.index.set(0);
                s.render()
            }
        });
        for combo in [&model.priority, &model.activity, &model.sort] {
            let weak = Rc::downgrade(&model);
            combo.connect_changed(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.index.set(0);
                    s.render()
                }
            });
        }
        let weak = Rc::downgrade(&model);
        model.back.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.index.set(s.index.get().saturating_sub(1));
                s.render()
            }
        });
        let weak = Rc::downgrade(&model);
        model.next.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.index.set(s.index.get() + 1);
                s.render()
            }
        });
        model
    }

    pub fn update(&self, apps: &[App]) {
        self.data.replace(apps.to_vec());
        self.render();
    }
    fn entry(&self, a: &App) -> Entry {
        let strip = row();
        strip.set_margin_top(5);
        strip.set_margin_bottom(5);
        let icon = gtk::Image::from_icon_name("application-x-executable-symbolic");
        let last = Path::new(&a.id)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&a.id);
        for key in [&a.id[..], last, &a.name[..]] {
            if let Some(i) = self.icons.get(&key.to_lowercase()) {
                icon.set_from_gicon(i);
                break;
            }
        }
        icon.set_pixel_size(28);
        strip.append(&icon);
        let block = gtk::Box::new(gtk::Orientation::Vertical, 2);
        block.set_hexpand(true);
        let name = label(&a.name);
        name.add_css_class("heading");
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name.set_width_chars(12);
        name.set_max_width_chars(36);
        name.set_tooltip_text(Some(&a.id));
        block.append(&name);
        let details = label("");
        details.set_ellipsize(gtk::pango::EllipsizeMode::End);
        details.add_css_class("dim-label");
        block.append(&details);
        strip.append(&block);
        let rates = label("");
        rates.set_width_chars(16);
        strip.append(&rates);
        let status = label("");
        status.set_width_chars(19);
        strip.append(&status);
        let priority = combo(&["Automatic", "High", "Normal", "Low"]);
        priority.set_tooltip_text(Some("Set application priority"));
        strip.append(&priority);
        let syncing = Rc::new(Cell::new(false));
        let guard = syncing.clone();
        let bus = self.bus.clone();
        let id = a.id.clone();
        priority.connect_changed(move |c| {
            if !guard.get() {
                request(
                    &bus,
                    Request::SetPriority {
                        id: id.clone(),
                        priority: selected(c.active()),
                    },
                )
            }
        });
        Entry {
            strip,
            details,
            status,
            rates,
            priority,
            syncing,
        }
    }
    fn render(&self) {
        let term = self.search.text().to_lowercase();
        let data = self.data.borrow();
        let prio = selected(self.priority.active());
        let act = self.activity.active().unwrap_or(0);
        let mut matches: Vec<_> = data
            .iter()
            .filter(|a| {
                let ok = term.is_empty()
                    || a.name.to_lowercase().contains(&term)
                    || a.id.to_lowercase().contains(&term)
                    || a.pids.iter().any(|p| p.to_string() == term);
                ok && prio.is_none_or(|p| p == a.effective)
                    && match act {
                        1 => active(a),
                        2 => a.connections > 0,
                        3 => a.connections == 0,
                        _ => true,
                    }
            })
            .collect();
        let sort = self.sort.active();
        matches.sort_by(|a, b| {
            let score = |a: &App| match sort {
                Some(1) => 0,
                Some(2) => a.rx_bps.unwrap_or(0),
                Some(3) => a.tx_bps.unwrap_or(0),
                _ => a.rx_bps.unwrap_or(0).saturating_add(a.tx_bps.unwrap_or(0)),
            };
            score(b)
                .cmp(&score(a))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        let n = matches.len();
        let end = n.saturating_sub(1) / PAGE_SIZE;
        let page = self.index.get().min(end);
        self.index.set(page);
        self.back.set_sensitive(page > 0);
        self.next.set_sensitive(page < end);
        self.count.set_text(&if n == 0 {
            "No matching applications".into()
        } else {
            format!(
                "{}–{} of {n} applications",
                page * PAGE_SIZE + 1,
                ((page + 1) * PAGE_SIZE).min(n)
            )
        });
        let slice = &matches[(page * PAGE_SIZE)..((page + 1) * PAGE_SIZE).min(n)];
        let mut entries = self.entries.borrow_mut();
        entries.retain(|id, e| {
            let keep = slice.iter().any(|a| &a.id == id);
            if !keep {
                self.list.remove(&e.strip);
            }
            keep
        });
        let mut prev: Option<gtk::Box> = None;
        for a in slice {
            let e = entries.entry(a.id.clone()).or_insert_with(|| {
                let e = self.entry(a);
                self.list.append(&e.strip);
                e
            });
            self.list.reorder_child_after(&e.strip, prev.as_ref());
            prev = Some(e.strip.clone());
            let pids = a
                .pids
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            e.details.set_text(&format!(
                "{} · {} PID{}",
                activity(a),
                a.pids.len(),
                if a.pids.len() == 1 { "" } else { "s" }
            ));
            e.details.set_tooltip_text(Some(&format!("PIDs {pids}")));
            e.rates
                .set_text(&format!("↓ {}\n↑ {}", rate(a.rx_bps), rate(a.tx_bps)));
            e.status.set_text(&format!(
                "{} ({})\nDetected {}",
                priority(a.effective),
                if a.manual.is_some() { "manual" } else { "auto" },
                priority(a.auto)
            ));
            e.status.set_tooltip_text(Some(&a.reason));
            e.syncing.set(true);
            e.priority.set_active(Some(value(a.manual)));
            e.syncing.set(false);
        }
    }
}
