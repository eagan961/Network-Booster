#!/usr/bin/env bash
set -euo pipefail

source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
bin_dir=${1:-"$source_dir/target/release"}
app_dir="$HOME/.local/lib/network-booster"
data_dir=${XDG_DATA_HOME:-"$HOME/.local/share"}
unit_dir=${XDG_CONFIG_HOME:-"$HOME/.config"}/systemd/user
desktop_file="$data_dir/applications/org.networkbooster.Desktop.desktop"

if (( $# > 1 || EUID == 0 )); then
    echo "Run $0 [built-binary-directory] as your desktop user." >&2
    exit 2
fi
for binary in booster-gui booster-daemon booster-cli; do
    if [[ ! -x $bin_dir/$binary ]]; then
        printf 'Missing executable %s. Run cargo build --release --locked first.\n' "$bin_dir/$binary" >&2
        exit 1
    fi
done

for binary in booster-gui booster-daemon booster-cli; do
    install -D -m 0755 -- "$bin_dir/$binary" "$app_dir/$binary"
done
install -D -m 0755 -- "$source_dir/scripts/launch-desktop.sh" "$app_dir/launch-desktop"
install -D -m 0644 -- "$source_dir/packaging/network-booster-session.service" "$unit_dir/network-booster-session.service"
install -D -m 0644 -- "$source_dir/assets/network-booster.svg" "$data_dir/icons/hicolor/scalable/apps/network-booster.svg"
mkdir -p -- "$data_dir/applications"

# Desktop entries expand percent field codes and require quoting in Exec.
exec_path="$app_dir/launch-desktop"
exec_path=${exec_path//%/%%}
exec_path=${exec_path//\\/\\\\\\\\}
exec_path=${exec_path//\"/\\\\\"}
exec_path=${exec_path//\$/\\\\\$}
exec_path=${exec_path//\`/\\\\\`}
while IFS= read -r line; do
    if [[ $line == Exec=* ]]; then
        printf 'Exec="%s"\n' "$exec_path"
    else
        printf '%s\n' "$line"
    fi
done < "$source_dir/assets/network-booster.desktop" > "$desktop_file"

if command -v update-desktop-database >/dev/null; then
    update-desktop-database "$data_dir/applications"
fi
systemctl --user daemon-reload
if systemctl --user is-active --quiet network-booster-session.service; then
    systemctl --user restart network-booster-session.service
fi
printf '%s\n' 'Desktop monitor installed. For active network optimization, use the system installer.'
