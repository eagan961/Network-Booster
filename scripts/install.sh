#!/bin/sh
set -eu

source_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
bin_dir="$source_dir/target/release"
bundle=/usr/lib/network-booster/repair
unit=network-booster.service
unit_path="/usr/lib/systemd/system/$unit"
session_path=/usr/lib/systemd/user/network-booster-session.service
legacy_desktop=/usr/share/applications/network-booster.desktop
dest=${DESTDIR:-}
operator=
operator_mode=
repair=0

usage() {
    echo "Usage: $0 [--repair] [--operator USER | --operator-current] [built-binary-directory]" >&2
    exit 2
}

while [ "$#" -gt 0 ]; do
    case $1 in
        --repair) repair=1 ;;
        --operator-current)
            [ "$operator_mode" != named ] || usage
            operator_mode=current ;;
        --operator)
            [ "$#" -ge 2 ] || usage
            [ "$operator_mode" != current ] || usage
            operator_mode=named
            operator=$2
            shift ;;
        -*) usage ;;
        *) [ "$#" -eq 1 ] || usage; bin_dir=$1 ;;
    esac
    shift
done

if [ "$operator_mode" = current ]; then
    [ -z "$dest" ] || usage
    operator=${SUDO_USER:-}
    if [ -z "$operator" ]; then
        echo "Use sudo from your desktop account with --operator-current, or specify --operator USER." >&2
        exit 2
    fi
fi
if [ -n "$dest" ]; then
    dest=$(realpath -m -- "$dest")
    [ "$dest" != / ] && [ -z "$operator" ] || usage
    [ -d "$dest" ] || [ ! -e "$dest" ] || usage
else
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    uid=$(id -u)
    if [ "$uid" -ne 0 ]; then
        echo "Run the system installer with sudo. Use DESTDIR for package staging." >&2
        exit 1
    fi
    for dependency in ip tc nft systemctl systemd-analyze systemd-sysusers flock; do
        command -v "$dependency" >/dev/null || {
            printf 'Missing runtime command: %s\n' "$dependency" >&2
            exit 1
        }
    done
    if [ -n "$operator" ]; then
        command -v usermod >/dev/null
        if ! operator_uid=$(id -u -- "$operator") || [ "$operator_uid" -eq 0 ]; then
            printf 'The operator must be an existing non-root account: %s\n' "$operator" >&2
            exit 2
        fi
    fi
fi

for binary in booster-daemon booster-cli booster-gui; do
    if [ ! -f "$bin_dir/$binary" ] || [ ! -x "$bin_dir/$binary" ]; then
        printf 'Missing executable %s. Run cargo build --release --locked in the source checkout.\n' "$bin_dir/$binary" >&2
        exit 1
    fi
done

set -- /usr/bin/booster-daemon /usr/bin/booster-cli /usr/bin/booster-gui \
    "$unit_path" "$session_path" /usr/lib/sysusers.d/network-booster.conf \
    /usr/share/applications/org.networkbooster.Desktop.desktop \
    /usr/share/icons/hicolor/scalable/apps/network-booster.svg \
    /usr/share/licenses/network-booster/LICENSE

stage() (
    root=$1
    for binary in booster-daemon booster-cli booster-gui; do
        install -D -m 0755 -- "$bin_dir/$binary" "$root/usr/bin/$binary"
        install -D -m 0755 -- "$bin_dir/$binary" "$root$bundle/target/release/$binary"
    done
    install -D -m 0644 -- "$source_dir/packaging/$unit" "$root$unit_path"
    session_unit=$(sed 's|%h/.local/lib/network-booster/booster-daemon|/usr/bin/booster-daemon|' \
        "$source_dir/packaging/network-booster-session.service")
    install -D -m 0644 /dev/stdin "$root$session_path" <<EOF
$session_unit
EOF
    install -D -m 0644 -- "$source_dir/packaging/network-booster.sysusers" "$root/usr/lib/sysusers.d/network-booster.conf"
    install -D -m 0644 -- "$source_dir/assets/network-booster.desktop" "$root/usr/share/applications/org.networkbooster.Desktop.desktop"
    install -D -m 0644 -- "$source_dir/assets/network-booster.svg" "$root/usr/share/icons/hicolor/scalable/apps/network-booster.svg"
    install -D -m 0644 -- "$source_dir/LICENSE" "$root/usr/share/licenses/network-booster/LICENSE"
    install -D -m 0755 -- "$source_dir/scripts/install.sh" "$root$bundle/scripts/install.sh"
    for file in packaging/"$unit" packaging/network-booster-session.service \
        packaging/network-booster.sysusers assets/network-booster.desktop assets/network-booster.svg LICENSE; do
        install -D -m 0644 -- "$source_dir/$file" "$root$bundle/$file"
    done
)

if [ -n "$dest" ]; then
    stage "$dest"
    exit
fi

exec 9>/run/network-booster-install.lock
flock -x 9
state=$(systemctl show "$unit" -p LoadState -p ActiveState -p FragmentPath)
load=$(printf '%s\n' "$state" | sed -n 's/^LoadState=//p')
active=$(printf '%s\n' "$state" | sed -n 's/^ActiveState=//p')
fragment=$(printf '%s\n' "$state" | sed -n 's/^FragmentPath=//p')
if [ "$load" = masked ] || { [ -n "$fragment" ] && [ "$fragment" != "$unit_path" ] && [ "$fragment" != "/lib/systemd/system/$unit" ]; }; then
    echo "Resolve the mask or locally installed unit at ${fragment:-$unit} before continuing." >&2
    exit 1
fi
startup=$(systemctl is-enabled "$unit" 2>/dev/null || true)
case $startup in
    enabled|enabled-runtime|disabled|not-found|'') ;;
    *) echo "Unsupported existing startup setting: $startup" >&2; exit 1 ;;
esac
enable=0
if [ "$repair" -eq 1 ] || [ "$load" = not-found ] || [ "$startup" = enabled ]; then
    enable=1
fi

# Stage and back up before stopping the running service.
work=$(mktemp -d /var/tmp/network-booster-install.XXXXXXXX)
transaction=0
changed=0
new_start=0
enabled_now=0
cleanup() {
    status=$1
    shift
    failed=0
    trap - 0
    set +e
    if [ "$status" -ne 0 ] && [ "$transaction" -eq 1 ]; then
        echo "Installation failed. Restoring the previous installation." >&2
        if [ "$new_start" -eq 1 ]; then systemctl stop "$unit" || failed=1; fi
        if [ "$enabled_now" -eq 1 ]; then systemctl disable "$unit" || failed=1; fi
        if [ "$changed" -eq 1 ]; then
            for path in "$@" "$legacy_desktop" "$bundle"; do
                rm -rf -- "$path" || failed=1
                if [ -e "$work/backup$path" ] || [ -L "$work/backup$path" ]; then
                    cp -a -- "$work/backup$path" "$path" || failed=1
                fi
            done
        fi
        systemctl daemon-reload || failed=1
        if [ "$enabled_now" -eq 1 ] && [ "$startup" = enabled-runtime ]; then
            systemctl enable --runtime "$unit" || failed=1
        fi
        if [ "$active" = active ] || [ "$active" = activating ]; then
            systemctl start "$unit" || failed=1
        fi
    fi
    if [ "$failed" -eq 1 ]; then
        printf 'Rollback needs manual recovery. Backup kept at %s/backup.\n' "$work" >&2
    else
        rm -rf -- "$work"
    fi
    exit "$status"
}
trap 'cleanup "$?" "$@"' 0
trap 'exit 130' INT
trap 'exit 143' TERM
stage "$work/stage"
for path in "$@" "$legacy_desktop" "$bundle"; do
    if [ "$path" != "$bundle" ] && [ -d "$path" ]; then
        printf 'Expected a file at %s. Resolve this conflict before installing.\n' "$path" >&2
        exit 1
    fi
    if [ -e "$path" ] || [ -L "$path" ]; then
        mkdir -p -- "$work/backup$(dirname -- "$path")"
        cp -a -- "$path" "$work/backup$path"
    fi
done

transaction=1
case $load:$active in
    loaded:*|*:active|*:activating|*:reloading|*:deactivating)
        if ! systemctl stop "$unit"; then
            case $(systemctl show "$unit" -p ActiveState --value) in
                inactive|failed) ;;
                *) exit 1 ;;
            esac
        fi ;;
esac
if [ -e /var/lib/network-booster/queue.json ]; then
    if ! "$work/stage/usr/bin/booster-daemon" --restore-only; then
        echo "The existing network queue needs recovery before installing. See the README." >&2
        exit 1
    fi
fi
changed=1
for path do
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
[ "$(systemctl show "$unit" -p LoadState --value)" = loaded ]
systemctl is-active --quiet "$unit"
fragment=$(systemctl show "$unit" -p FragmentPath --value)
fragment_identity=$(stat -Lc '%d:%i' -- "$fragment")
unit_identity=$(stat -Lc '%d:%i' -- "$unit_path")
[ "$fragment_identity" = "$unit_identity" ]
BOOSTER_SOCKET=/run/network-booster/control.sock /usr/bin/booster-cli status >/dev/null
if [ "$enable" -eq 1 ]; then
    if [ "$startup" != enabled ]; then
        enabled_now=1
        systemctl enable "$unit"
    fi
    [ "$(systemctl is-enabled "$unit")" = enabled ]
fi
if [ -n "$operator" ]; then usermod -aG network-booster -- "$operator"; fi
systemctl show "$unit" -p LoadState -p ActiveState -p FragmentPath -p UnitFileState || true
