# Network Booster

Network Booster is a Linux desktop app for seeing which applications are using your network and deciding which ones get priority when your upload connection is busy. It can help keep a voice call responsive while a large file uploads in the background.

## Features

- **Live dashboard and traffic history** show upload and download rates, TCP latency when available, and whether upload optimization is active.
- **Per-app monitoring** shows traffic for applications the service can identify.
- **Automatic and manual priorities** let the service choose priorities or let you assign High, Normal, or Low yourself. Automatic mode also honors your overrides.
- **Desktop and terminal controls** let you use the GTK 4 app or inspect traffic, change settings, and run diagnostics with `booster-cli`.

## How it works

The desktop app can run a private monitoring service without administrator access. Upload prioritization requires the optional system service. When enabled, it manages the outgoing queue on a supported interface during detected upload congestion. Set your measured upload capacity so the service knows where to limit the outgoing queue.

Network Booster prioritizes **upload traffic only**. Results depend on the network interface, kernel support, and whether the service can match traffic to an application. Download traffic can be monitored, and some per-app rates may be unavailable.

## Try it from source

You'll need a Linux desktop with systemd, a stable Rust toolchain with Cargo, a C compiler, pkg-config, and the GTK 4 development libraries.

Run the scripts directly from your terminal. Linux uses the `/bin/sh` interpreter named in each script, so the same commands work across login shells, including Bash, Fish, and Zsh.

### Desktop monitoring

From the repository directory, build the app and install the launcher as your regular user.

```sh
cargo build --release --locked
./scripts/install-desktop.sh
```

Open **Network Booster** from your application menu. It starts the private monitor on demand when the system service is unavailable.

### Upload prioritization

Install the `ip`, `tc`, and `nft` tools, then run the system installer from your desktop user’s terminal after building.

```sh
sudo ./scripts/install.sh --operator-current
```

`--operator-current` grants access to the account that ran `sudo`. To name a different account, use `--operator USERNAME`. Sign out and back in for the operator group membership to take effect. Open **Network Booster**, enter your measured upload capacity in **Settings**, and select **Automatic** or **Manual**. Upload optimization starts disabled on a fresh install. The dashboard reports when it becomes active.

## Troubleshooting and removal

- Check service and connection status with `systemctl status network-booster.service` and `booster-cli diagnostics`.
- Run `booster-cli disable` to turn off upload optimization and keep monitoring.
- Run `sudo ./scripts/uninstall.sh` to remove the system installation. The script keeps local settings for reinstall.
- If installation or removal reports pending queue recovery, inspect `journalctl -u network-booster.service`. With the service stopped, run the installed daemon with `sudo /usr/bin/booster-daemon --restore-only` and retry the original operation after recovery succeeds.

See the [development guide](docs/development.md) for the Rust workspace layout, tests, benchmarks, and packaging notes.

## License

[MIT](LICENSE)
