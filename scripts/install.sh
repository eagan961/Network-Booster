#!/usr/bin/env bash
set -euo pipefail

source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
bin_dir="$source_dir/target/release"
bundle=/usr/lib/network-booster/repair
unit=network-booster.service
unit_path="/usr/lib/systemd/system/$unit"
session_path=/usr/lib/systemd/user/network-booster-session.service
legacy_desktop=/usr/share/applications/network-booster.desktop
dest=${DESTDIR:-}
operator=
repair=0

usage() {
    echo "Usage: $0 [--repair] [--operator USER] [built-binary-directory]" >&2
    exit 2
}

while (( $# )); do
    case $1 in
        --repair) repair=1 ;;
        --operator)
            (( $# >= 2 )) || usage
            operator=$2
            shift ;;
        -*) usage ;;
        *) (( $# == 1 )) || usage; bin_dir=$1 ;;
    esac
    shift
done

if [[ -n $dest ]]; then
    dest=$(realpath -m -- "$dest")
    [[ $dest != / && -z $operator ]] || usage
    [[ -d $dest || ! -e $dest ]] || usage
else
    if (( EUID != 0 )); then
        echo "Run the system installer with sudo. Use DESTDIR for package staging." >&2
        exit 1
    fi
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    for dependency in ip tc nft systemctl systemd-analyze systemd-sysusers flock; do
        command -v "$dependency" >/dev/null || {
            printf 'Missing runtime command: %s\n' "$dependency" >&2
            exit 1
        }
    done
    if [[ -n $operator ]]; then
        command -v usermod >/dev/null
        [[ $(id -u -- "$operator") != 0 ]]
    fi
fi

for binary in booster-daemon booster-cli booster-gui; do
    if [[ ! -f $bin_dir/$binary || ! -x $bin_dir/$binary ]]; then
        printf 'Missing executable %s. Run cargo build --release --locked in the source checkout.\n' "$bin_dir/$binary" >&2
        exit 1
    fi
done

paths=(/usr/bin/booster-daemon /usr/bin/booster-cli /usr/bin/booster-gui
       "$unit_path" "$session_path" /usr/lib/sysusers.d/network-booster.conf
       /usr/share/applications/org.networkbooster.Desktop.desktop
       /usr/share/icons/hicolor/scalable/apps/network-booster.svg
       /usr/share/licenses/network-booster/LICENSE)

stage() {
    local root=$1 binary
    for binary in booster-daemon booster-cli booster-gui; do
        install -D -m 0755 -- "$bin_dir/$binary" "$root/usr/bin/$binary"
        install -D -m 0755 -- "$bin_dir/$binary" "$root$bundle/target/release/$binary"
    done
    install -D -m 0644 -- "$source_dir/packaging/$unit" "$root$unit_path"
    sed 's|%h/.local/lib/network-booster/booster-daemon|/usr/bin/booster-daemon|' \
        "$source_dir/packaging/network-booster-session.service" |
        install -D -m 0644 /dev/stdin "$root$session_path"
    install -D -m 0644 -- "$source_dir/packaging/network-booster.sysusers" "$root/usr/lib/sysusers.d/network-booster.conf"
    install -D -m 0644 -- "$source_dir/assets/network-booster.desktop" "$root/usr/share/applications/org.networkbooster.Desktop.desktop"
    install -D -m 0644 -- "$source_dir/assets/network-booster.svg" "$root/usr/share/icons/hicolor/scalable/apps/network-booster.svg"
    install -D -m 0644 -- "$source_dir/LICENSE" "$root/usr/share/licenses/network-booster/LICENSE"
    install -D -m 0755 -- "$source_dir/scripts/install.sh" "$root$bundle/scripts/install.sh"
    for file in packaging/"$unit" packaging/network-booster-session.service \
        packaging/network-booster.sysusers assets/network-booster.desktop assets/network-booster.svg LICENSE; do
        install -D -m 0644 -- "$source_dir/$file" "$root$bundle/$file"
    done
}

if [[ -n $dest ]]; then
    stage "$dest"
    exit
fi

exec 9>/run/network-booster-install.lock
flock -x 9
state=$(systemctl show "$unit" -p LoadState -p ActiveState -p FragmentPath)
load=$(sed -n 's/^LoadState=//p' <<< "$state")
active=$(sed -n 's/^ActiveState=//p' <<< "$state")
fragment=$(sed -n 's/^FragmentPath=//p' <<< "$state")
if [[ $load == masked || ( -n $fragment && $fragment != "$unit_path" && $fragment != "/lib/systemd/system/$unit" ) ]]; then
    echo "Resolve the mask or locally installed unit at ${fragment:-$unit} before continuing." >&2
    exit 1
fi
startup=$(systemctl is-enabled "$unit" 2>/dev/null || true)
case $startup in
    enabled|enabled-runtime|disabled|not-found|'') ;;
    *) echo "Unsupported existing startup setting: $startup" >&2; exit 1 ;;
esac
enable=0
if (( repair )) || [[ $load == not-found || $startup == enabled ]]; then
    enable=1
fi

# Stage and back up before stopping the running service.
work=$(mktemp -d /var/tmp/network-booster-install.XXXXXXXX)
transaction=0
changed=0
new_start=0
enabled_now=0
cleanup() {
    local status=$? path failed=0
    trap - EXIT
    set +e
    if (( status != 0 && transaction )); then
        echo "Installation failed. Restoring the previous installation." >&2
        if (( new_start )); then systemctl stop "$unit" || failed=1; fi
        if (( enabled_now )); then systemctl disable "$unit" || failed=1; fi
        if (( changed )); then
            for path in "${paths[@]}" "$legacy_desktop" "$bundle"; do
                rm -rf -- "$path" || failed=1
                if [[ -e $work/backup$path || -L $work/backup$path ]]; then
                    cp -a -- "$work/backup$path" "$path" || failed=1
                fi
            done
        fi
        systemctl daemon-reload || failed=1
        if (( enabled_now )) && [[ $startup == enabled-runtime ]]; then
            systemctl enable --runtime "$unit" || failed=1
        fi
        if [[ $active == active || $active == activating ]]; then
            systemctl start "$unit" || failed=1
        fi
    fi
    if (( failed )); then
        printf 'Rollback needs manual recovery. Backup kept at %s/backup.\n' "$work" >&2
    else
        rm -rf -- "$work"
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
stage "$work/stage"
for path in "${paths[@]}" "$legacy_desktop" "$bundle"; do
    if [[ $path != "$bundle" && -d $path ]]; then
        printf 'Expected a file at %s. Resolve this conflict before installing.\n' "$path" >&2
        exit 1
    fi
    if [[ -e $path || -L $path ]]; then
        mkdir -p -- "$work/backup$(dirname -- "$path")"
        cp -a -- "$path" "$work/backup$path"
    fi
done

transaction=1
if [[ $load == loaded || $active =~ ^(active|activating|reloading|deactivating)$ ]] && ! systemctl stop "$unit"; then
    case $(systemctl show "$unit" -p ActiveState --value) in
        inactive|failed) ;;
        *) exit 1 ;;
    esac
fi
if [[ -e /var/lib/network-booster/queue.json ]]; then
    if ! "$work/stage/usr/bin/booster-daemon" --restore-only; then
        echo "The existing network queue needs recovery before installing. See the README." >&2
        exit 1
    fi
fi
changed=1
for path in "${paths[@]}"; do
    install -D -T -m "$(stat -c %a -- "$work/stage$path")" -- "$work/stage$path" "$path"
done
rm -f -- "$legacy_desktop"
rm -rf -- "$bundle"
mkdir -p -- "$(dirname -- "$bundle")"
cp -a -- "$work/stage$bundle" "$bundle"

systemd-sysusers /usr/lib/sysusers.d/network-booster.conf
systemd-analyze verify "$unit_path" "$session_path"
systemctl daemon-reload
new_start=1
systemctl start "$unit"
[[ $(systemctl show "$unit" -p LoadState --value) == loaded ]]
systemctl is-active --quiet "$unit"
fragment=$(systemctl show "$unit" -p FragmentPath --value)
[[ -n $fragment && $fragment -ef $unit_path ]]
BOOSTER_SOCKET=/run/network-booster/control.sock /usr/bin/booster-cli status >/dev/null
if (( enable )); then
    if [[ $startup != enabled ]]; then
        enabled_now=1
        systemctl enable "$unit"
    fi
    [[ $(systemctl is-enabled "$unit") == enabled ]]
fi
if [[ -n $operator ]]; then usermod -aG network-booster -- "$operator"; fi
systemctl show "$unit" -p LoadState -p ActiveState -p FragmentPath -p UnitFileState || true
