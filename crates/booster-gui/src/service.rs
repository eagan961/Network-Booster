use async_io::Timer;
use futures_lite::{future, StreamExt};
use std::{fmt, time::Duration};
use zbus::{
    connection::Builder,
    proxy::{CacheProperties, MethodFlags},
    zvariant::OwnedObjectPath,
    Connection, Error, Proxy,
};

const DESTINATION: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Desktop,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
}

impl Action {
    pub const LIFECYCLE: [Self; 3] = [Self::Start, Self::Stop, Self::Restart];
    pub const STARTUP: [Self; 2] = [Self::Enable, Self::Disable];

    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Enable => "Enable",
            Self::Disable => "Disable",
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::Start => "StartUnit",
            Self::Stop => "StopUnit",
            Self::Restart => "RestartUnit",
            Self::Enable => "EnableUnitFiles",
            Self::Disable => "DisableUnitFiles",
        }
    }

    fn matches(self, state: &State) -> bool {
        match self {
            Self::Start | Self::Restart => state.active == "active",
            Self::Stop => state.active == "inactive",
            Self::Enable => state.at_startup == "enabled",
            Self::Disable => state.at_startup == "disabled",
        }
    }
}

impl Service {
    pub fn unit(self) -> &'static str {
        match self {
            Self::Desktop => "network-booster-session.service",
            Self::System => "network-booster.service",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop monitor",
            Self::System => "System service",
        }
    }

    pub fn run(self, action: Option<Action>) -> (String, String) {
        future::block_on(async {
            let connection = match self.connect().await {
                Ok(connection) => connection,
                Err(error) => return ("Status unavailable".into(), error.to_string()),
            };
            let manager = match Proxy::new(&connection, DESTINATION, MANAGER_PATH, MANAGER).await {
                Ok(proxy) => proxy,
                Err(error) => return ("Status unavailable".into(), error.to_string()),
            };
            let result = match action {
                Some(action) => self.apply(&manager, action).await,
                None => Ok(()),
            };
            let state = self.read_state(&manager).await;
            let status = match &state {
                Ok(Some(state)) => state.to_string(),
                Ok(None) => "Unit not installed".into(),
                Err(error) => format!("Status unavailable · {error}"),
            };
            let feedback = match (action, result, state) {
                (Some(action), Err(error), _) => error.feedback(self, action),
                (Some(action), Ok(()), Ok(Some(state))) if action.matches(&state) => {
                    format!("{} completed.", action.label())
                }
                (Some(action), Ok(()), _) => {
                    format!(
                        "{} was accepted. The requested state could not be confirmed.",
                        action.label()
                    )
                }
                (None, _, _) => String::new(),
            };
            (status, feedback)
        })
    }

    async fn connect(self) -> zbus::Result<Connection> {
        let builder = match self {
            Self::Desktop => Builder::session()?,
            Self::System => Builder::system()?,
        };
        builder
            .method_timeout(Duration::from_secs(120))
            .build()
            .await
    }

    fn authorization_flag(self) -> Option<MethodFlags> {
        (self == Self::System).then_some(MethodFlags::AllowInteractiveAuth)
    }

    async fn apply(self, manager: &Proxy<'_>, action: Action) -> Result<(), Failure> {
        let flags = self
            .authorization_flag()
            .map_or_else(Default::default, Into::into);
        if Action::LIFECYCLE.contains(&action) {
            // Subscribe before enqueueing so even an immediately finished job is observed.
            let mut jobs = manager
                .receive_signal_with_args("JobRemoved", &[(2, self.unit())])
                .await?;
            manager.call::<_, _, ()>("Subscribe", &()).await?;
            let job: Option<OwnedObjectPath> = manager
                .call_with_flags(action.method(), flags, &(self.unit(), "fail"))
                .await?;
            let job = job.ok_or(Failure::Unconfirmed)?;
            let completed = async {
                while let Some(signal) = jobs.next().await {
                    let (_, path, unit, result): (u32, OwnedObjectPath, String, String) =
                        signal.body().deserialize()?;
                    if path == job && unit == self.unit() {
                        return if result == "done" {
                            Ok(())
                        } else {
                            Err(Failure::Job(result))
                        };
                    }
                }
                Err(Failure::Unconfirmed)
            };
            let timeout = async {
                Timer::after(Duration::from_secs(45)).await;
                Err(Failure::Unconfirmed)
            };
            future::race(completed, timeout).await?;
        } else {
            type Changes = Vec<(String, String, String)>;
            let units = vec![self.unit()];
            if action == Action::Enable {
                let _: Option<(bool, Changes)> = manager
                    .call_with_flags(action.method(), flags, &(units, false, false))
                    .await?;
            } else {
                let _: Option<Changes> = manager
                    .call_with_flags(action.method(), flags, &(units, false))
                    .await?;
            }
            if self == Self::Desktop {
                manager.call::<_, _, ()>("Reload", &()).await?;
            }
        }
        Ok(())
    }

    async fn read_state(self, manager: &Proxy<'_>) -> zbus::Result<Option<State>> {
        let at_startup: String = match manager.call("GetUnitFileState", &(self.unit(),)).await {
            Ok(state) => state,
            Err(error) if unit_missing(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let path: OwnedObjectPath = match manager.call("GetUnit", &(self.unit(),)).await {
            Ok(path) => path,
            Err(error) if unit_missing(&error) => {
                return Ok(Some(State {
                    active: "inactive".into(),
                    at_startup,
                }));
            }
            Err(error) => return Err(error),
        };
        let unit: Proxy<'_> = zbus::proxy::Builder::new(manager.connection())
            .destination(DESTINATION)?
            .path(path)?
            .interface(UNIT)?
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        Ok(Some(State {
            active: unit.get_property("ActiveState").await?,
            at_startup,
        }))
    }
}

struct State {
    active: String,
    at_startup: String,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} · Startup {}", self.active, self.at_startup)
    }
}

#[derive(Debug)]
enum Failure {
    Bus(Error),
    Job(String),
    Unconfirmed,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Bus(error)
    }
}

fn unit_missing(error: &Error) -> bool {
    matches!(error, Error::MethodError(name, _, _) if matches!(
        name.as_str(),
        "org.freedesktop.systemd1.NoSuchUnit" | "org.freedesktop.DBus.Error.FileNotFound"
    ))
}

impl Failure {
    fn feedback(self, service: Service, action: Action) -> String {
        let error = match self {
            Self::Job(result) => {
                return format!(
                    "{} did not complete. systemd reported {result}.",
                    action.label()
                )
            }
            Self::Unconfirmed => {
                return format!(
                    "No completion result from systemd for {}.",
                    action.label().to_lowercase()
                )
            }
            Self::Bus(error) => error,
        };
        if unit_missing(&error) {
            return format!("{} is not installed.", service.unit());
        }
        if service == Service::System {
            let name = match &error {
                Error::MethodError(name, _, _) => name.as_str(),
                _ => "",
            };
            let command = format!(
                "systemctl --system {} {}",
                action.label().to_lowercase(),
                service.unit()
            );
            return match name {
                "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired" =>
                    format!("No Polkit agent answered the authentication request. Run this in a terminal:\n{command}"),
                "org.freedesktop.PolicyKit1.Error.Cancelled" | "org.freedesktop.DBus.Error.Cancelled" =>
                    "Authentication was cancelled.".into(),
                "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.PolicyKit1.Error.NotAuthorized" =>
                    format!("Authorization was denied or cancelled. If your desktop has no authentication agent, run this in a terminal:\n{command}"),
                _ => format!("{} failed · {error}", action.label()),
            };
        }
        format!("{} failed · {error}", action.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use zbus::{
        fdo,
        message::{Flags, Header},
        object_server::SignalEmitter,
    };

    const SYSTEM_UNIT: &str = "network-booster.service";
    const JOB: &str = "/org/freedesktop/systemd1/job/1";
    const UNIT_PATH: &str = "/org/freedesktop/systemd1/unit/network_2dbooster_2eservice";

    struct TestManager {
        subscribed: AtomicBool,
        enabled: AtomicBool,
    }

    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl TestManager {
        fn subscribe(&self) {
            self.subscribed.store(true, Ordering::Relaxed);
        }

        async fn start_unit(
            &self,
            unit: &str,
            mode: &str,
            #[zbus(header)] header: Header<'_>,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> OwnedObjectPath {
            assert_eq!(mode, "fail");
            assert_interactive(unit, &header);
            assert!(self.subscribed.load(Ordering::Relaxed));
            let job = OwnedObjectPath::try_from(JOB).unwrap();
            // Send the result before the method reply to exercise the enqueue race.
            Self::job_removed(&emitter, 1, &job, unit, "done")
                .await
                .unwrap();
            job
        }

        async fn restart_unit(
            &self,
            unit: &str,
            _mode: &str,
            #[zbus(header)] header: Header<'_>,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> OwnedObjectPath {
            assert_interactive(unit, &header);
            let job = OwnedObjectPath::try_from(JOB).unwrap();
            Self::job_removed(&emitter, 1, &job, unit, "failed")
                .await
                .unwrap();
            job
        }

        fn stop_unit(
            &self,
            unit: &str,
            _mode: &str,
            #[zbus(header)] header: Header<'_>,
        ) -> fdo::Result<OwnedObjectPath> {
            assert_interactive(unit, &header);
            Err(fdo::Error::InteractiveAuthorizationRequired(
                "No agent".into(),
            ))
        }

        fn enable_unit_files(
            &self,
            units: Vec<String>,
            runtime: bool,
            force: bool,
            #[zbus(header)] header: Header<'_>,
        ) -> (bool, Vec<(String, String, String)>) {
            assert_eq!(units, [SYSTEM_UNIT]);
            assert_interactive(&units[0], &header);
            assert!(!runtime && !force);
            self.enabled.store(true, Ordering::Relaxed);
            (true, vec![])
        }

        fn disable_unit_files(
            &self,
            units: Vec<String>,
            runtime: bool,
            #[zbus(header)] header: Header<'_>,
        ) -> Vec<(String, String, String)> {
            assert_eq!(units, [SYSTEM_UNIT]);
            assert_interactive(&units[0], &header);
            assert!(!runtime);
            self.enabled.store(false, Ordering::Relaxed);
            vec![]
        }

        fn get_unit_file_state(
            &self,
            unit: &str,
            #[zbus(header)] header: Header<'_>,
        ) -> &'static str {
            assert_eq!(unit, SYSTEM_UNIT);
            assert!(!header
                .primary()
                .flags()
                .contains(Flags::AllowInteractiveAuth));
            if self.enabled.load(Ordering::Relaxed) {
                "enabled"
            } else {
                "disabled"
            }
        }

        fn get_unit(&self, unit: &str) -> OwnedObjectPath {
            assert_eq!(unit, SYSTEM_UNIT);
            OwnedObjectPath::try_from(UNIT_PATH).unwrap()
        }

        #[zbus(signal)]
        async fn job_removed(
            emitter: &SignalEmitter<'_>,
            id: u32,
            job: &OwnedObjectPath,
            unit: &str,
            result: &str,
        ) -> zbus::Result<()>;
    }

    struct TestUnit;

    #[zbus::interface(name = "org.freedesktop.systemd1.Unit")]
    impl TestUnit {
        #[zbus(property)]
        fn active_state(&self) -> &str {
            "active"
        }
    }

    fn assert_interactive(unit: &str, header: &Header<'_>) {
        assert_eq!(unit, SYSTEM_UNIT);
        assert!(header
            .primary()
            .flags()
            .contains(Flags::AllowInteractiveAuth));
    }

    #[test]
    #[ignore = "run with dbus-run-session -- cargo test -p booster-gui -- --ignored"]
    fn systemd_calls_authorize_only_the_booster_and_verify_results() {
        future::block_on(async {
            let _server = Builder::session()
                .unwrap()
                .name(DESTINATION)
                .unwrap()
                .serve_at(
                    MANAGER_PATH,
                    TestManager {
                        subscribed: AtomicBool::new(false),
                        enabled: AtomicBool::new(false),
                    },
                )
                .unwrap()
                .serve_at(UNIT_PATH, TestUnit)
                .unwrap()
                .build()
                .await
                .unwrap();
            let client = Service::Desktop.connect().await.unwrap();
            let manager = Proxy::new(&client, DESTINATION, MANAGER_PATH, MANAGER)
                .await
                .unwrap();
            let service = Service::System;

            service.apply(&manager, Action::Start).await.unwrap();
            assert!(Action::Start.matches(&service.read_state(&manager).await.unwrap().unwrap()));

            for action in Action::STARTUP {
                service.apply(&manager, action).await.unwrap();
                assert!(action.matches(&service.read_state(&manager).await.unwrap().unwrap()));
            }

            assert!(
                matches!(service.apply(&manager, Action::Restart).await, Err(Failure::Job(result)) if result == "failed")
            );
            let error = service.apply(&manager, Action::Stop).await.unwrap_err();
            assert!(error
                .feedback(service, Action::Stop)
                .contains("systemctl --system stop network-booster.service"));
        });
    }

    #[test]
    fn authorization_errors_distinguish_cancellation_when_systemd_does() {
        let denied = Failure::from(method_error("org.freedesktop.DBus.Error.AccessDenied"));
        let denied_feedback = denied.feedback(Service::System, Action::Enable);
        assert!(denied_feedback.contains("denied or cancelled"));
        assert!(denied_feedback.contains("systemctl --system enable network-booster.service"));

        let cancelled = method_error("org.freedesktop.PolicyKit1.Error.Cancelled");
        assert_eq!(
            Failure::from(cancelled).feedback(Service::System, Action::Start),
            "Authentication was cancelled."
        );
    }

    fn method_error(name: &'static str) -> Error {
        Error::MethodError(
            name.try_into().unwrap(),
            None,
            zbus::Message::method_call(MANAGER_PATH, "StartUnit")
                .unwrap()
                .build(&())
                .unwrap(),
        )
    }
}

pub fn repair_installation() -> String {
    use std::path::Path;
    use std::process::Command;

    const INSTALLER: &str = "/usr/lib/network-booster/repair/scripts/install.sh";
    const PKEXEC: &str = "/usr/bin/pkexec";
    const COMPONENTS: &[&str] = &[
        "/usr/bin/booster-daemon",
        "/usr/bin/booster-cli",
        "/usr/bin/booster-gui",
        "/usr/lib/systemd/system/network-booster.service",
        "/usr/lib/systemd/user/network-booster-session.service",
        "/usr/lib/sysusers.d/network-booster.conf",
        "/usr/share/applications/org.networkbooster.Desktop.desktop",
        "/usr/share/icons/hicolor/scalable/apps/network-booster.svg",
    ];
    let missing: Vec<_> = COMPONENTS
        .iter()
        .filter(|path| !Path::new(path).is_file())
        .copied()
        .collect();
    let summary = if missing.is_empty() {
        String::new()
    } else {
        format!("Missing components · {}\n", missing.join(", "))
    };
    if !Path::new(INSTALLER).is_file() {
        return format!(
            "{summary}Run these commands in the trusted Network Booster source checkout.\n\
             cargo build --release --locked\n\
             sudo ./scripts/install.sh --repair --operator \"$(id -un)\""
        );
    }
    match Command::new(PKEXEC).arg(INSTALLER).arg("--repair").output() {
        Ok(output) if output.status.success() => {
            format!("{summary}Repair verified. The system service is running and enabled.")
        }
        Ok(output) => format!(
            "{summary}Repair failed or authorization was cancelled.\n{}\n\
             To retry in a terminal, run sudo {INSTALLER} --repair",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => format!(
            "{summary}Could not open the authorization prompt · {error}\n\
             Run sudo {INSTALLER} --repair in a terminal."
        ),
    }
}
