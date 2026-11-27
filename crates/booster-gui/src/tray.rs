//! KDE StatusNotifierItem on the user's session bus. Activation presents the GUI.
use gtk::{gio, glib, prelude::*};
use std::sync::mpsc::Sender;

const ITEM: &str = "org.kde.StatusNotifierItem";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierItem";
const XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
<property name="Category" type="s" access="read"/>
<property name="Id" type="s" access="read"/>
<property name="Title" type="s" access="read"/>
<property name="Status" type="s" access="read"/>
<property name="IconName" type="s" access="read"/>
<property name="ItemIsMenu" type="b" access="read"/>
<property name="WindowId" type="u" access="read"/>
<method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
</interface></node>"#;

// A dedicated connection gives the watcher a name whose lifetime matches the icon.
pub fn register(status: Sender<String>) -> Result<impl FnOnce(), glib::Error> {
    let addr = gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let conn = gio::DBusConnection::for_address_sync(
        &addr,
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )?;
    conn.set_exit_on_close(false);
    let info = gio::DBusNodeInfo::for_xml(XML)?
        .lookup_interface(ITEM)
        .expect("embedded tray interface");
    let obj = conn.register_object(
        PATH,
        &info,
        |_, _, _, _, _, _, reply| {
            if let Some(app) = gio::Application::default() {
                app.activate();
            }
            reply.return_value(None);
        },
        |_, _, _, _, prop| match prop {
            "Category" => "SystemServices".to_variant(),
            "Id" => "network-booster".to_variant(),
            "Title" => "Network Booster".to_variant(),
            "Status" => "Active".to_variant(),
            "IconName" => "network-booster".to_variant(),
            "WindowId" => 0u32.to_variant(),
            "ItemIsMenu" => false.to_variant(),
            _ => unreachable!("undeclared property"),
        },
        |_, _, _, _, _, _| false,
    )?;
    let lost = status.clone();
    let watch = gio::bus_watch_name_on_connection(
        &conn,
        WATCHER,
        gio::BusNameWatcherFlags::NONE,
        move |conn, _, owner| {
            let status = status.clone();
            conn.call(
                Some(owner),
                "/StatusNotifierWatcher",
                WATCHER,
                "RegisterStatusNotifierItem",
                Some(&(PATH,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                3000,
                gio::Cancellable::NONE,
                move |result| {
                    let _ = status.send(match result {
                        Ok(_) => String::new(),
                        Err(e) => format!("Tray registration failed · {e}"),
                    });
                },
            );
        },
        move |_, _| {
            let _ = lost.send("No status notifier watcher in this desktop session".into());
        },
    );
    Ok(move || {
        gio::bus_unwatch_name(watch);
        let _ = conn.unregister_object(obj);
        conn.close(gio::Cancellable::NONE, |_| {});
    })
}
