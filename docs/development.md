# Development

The Rust workspace keeps classification and config models in `booster-core`, procfs and socket diagnostics in `booster-monitor`, queue handling in `booster-network`, and the optional socket-cookie classifier in `booster-ebpf`. The daemon combines them and serves `booster-ipc` requests from the CLI and GTK clients. GUI work and IPC run on separate threads.

System mode uses a root-owned socket with operator-group access. The client validates the peer UID on the default system path. The unit scopes Linux capabilities to traffic control, optional BPF, and process inspection. Session mode uses a private directory owned by the caller.

Before changing a queue, the shaper journals the device identity, boot and network namespace, and queue information in its private state directory. It refuses custom root queues and removes a root queue only when its kind and handle match the one it recorded. A restart, clean stop, or systemd stop hook can recover an interrupted change. Keep queue experiments inside a disposable namespace.

```sh
cargo test --workspace --locked
dbus-run-session -- cargo test -p booster-gui --locked -- --ignored
unshare --user --map-root-user --net -- sh -c \
  'ip link set lo up && cargo test -p booster-monitor --locked --test loopback -- --ignored'
cargo run --release --locked -p booster-network --example queue_bench
cargo build --release --locked
python3 tests/priority-traffic.py
```

The isolated D-Bus test checks the interactive authorization flag, the exact unit name, early job-completion signals, boot enablement, and failure feedback. Both units wait for the daemon to signal readiness after it opens its control socket. The GUI waits for the matching systemd job and then queries the resulting state. System service calls use the distribution's existing Polkit policy and limit each request to `network-booster.service`.

To verify the graphical prompt on a desktop with the system unit installed, choose a system service operation in Settings, dismiss the Polkit dialog, and check that the service status stays accurate. A desktop session without an agent should display the matching terminal command. Systemd versions that report a dismissed prompt as access denied produce a combined cancellation or denial message.

The benchmark creates its own network namespace. It reports loopback RTT, jitter, probe loss, delivered bulk traffic and, when shaping works, class counters and queue recovery. If the kernel rejects HTB, the benchmark reports the failure and checks rollback. A successful rollback alone does not validate latency or throughput under shaping. The loopback benchmark does not represent Wi-Fi, VPN or ISP conditions.

### Sample loopback run

On the initial CachyOS development machine, a release benchmark with a 4 Mbit/s bottleneck produced these measurements.

| Scenario | Probes answered | RTT p95 for answered probes | Mean absolute RTT change | Bulk delivered |
| --- | ---: | ---: | ---: | ---: |
| Idle | 246/246 | 0.155 ms | 0.027 ms | 0 Mbit/s |
| Unshaped load with no bottleneck | 247/247 | 0.117 ms | 0.017 ms | 17.12 Mbit/s |
| FIFO bottleneck under load | 2/16 | 59.83 ms | 59.76 ms | 4.05 Mbit/s |
| HTB and FQ-CoDel under load | 246/246 | 0.161 ms | 0.030 ms | 3.81 Mbit/s |

Each phase runs for roughly three seconds. The probe loop waits for a reply or timeout before sending another probe, so fewer probes are attempted when the queue drops them. The FIFO RTT is based on two replies. The kernel counted 22,632 bytes in High and 1,547,532 bytes in Low. After simulating a daemon exit, a new shaper instance recovered the journal and the benchmark confirmed the original queue. The namespace disallowed eBPF map creation, so these results validate the flower classifier path.

The priority traffic test runs the actual daemon and CLI in new user, network, mount and PID namespaces. It checks that an attributed TCP stream increments the High class in Automatic mode and the Low class after a Manual override. It also checks desktop monitoring, persisted preferences, and queue restoration.

Build release binaries using the lockfile. Stage them with `DESTDIR` and check the unit, desktop entry and icons before preparing a package. System packages should create the operator group through the supplied sysusers rule and keep service enablement opt-in.
