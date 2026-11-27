#!/bin/sh
set -eu

dest=${DESTDIR:-}
if [ -n "$dest" ]; then
    dest=$(realpath -m -- "$dest")
    if [ "$dest" = / ]; then
        echo "Use a staging directory below the filesystem root for DESTDIR." >&2
        exit 2
    fi
else
    uid=$(id -u)
    if [ "$uid" -ne 0 ]; then
        echo "System uninstall needs administrator access." >&2
        exit 1
    fi
    exec 9>/run/network-booster-install.lock
    flock -x 9
    state=$(systemctl show network-booster.service -p LoadState --value)
    active=$(systemctl show network-booster.service -p ActiveState --value)
    case $state:$active in
        loaded:*|*:active|*:activating|*:reloading|*:deactivating)
            systemctl stop network-booster.service ;;
    esac
    if [ -e /var/lib/network-booster/queue.json ]; then
        echo "Queue recovery is pending. See the README before removing the service." >&2
        exit 1
    fi
    startup=$(systemctl is-enabled network-booster.service 2>/dev/null || true)
    case $startup in
        enabled|enabled-runtime) systemctl disable network-booster.service ;;
    esac
fi

rm -f -- "$dest/usr/bin/booster-daemon" "$dest/usr/bin/booster-cli" "$dest/usr/bin/booster-gui" \
    "$dest/usr/lib/systemd/system/network-booster.service" "$dest/usr/lib/sysusers.d/network-booster.conf" \
    "$dest/usr/lib/systemd/user/network-booster-session.service" \
    "$dest/usr/share/applications/org.networkbooster.Desktop.desktop" "$dest/usr/share/applications/network-booster.desktop" "$dest/usr/share/icons/hicolor/scalable/apps/network-booster.svg" \
    "$dest/usr/share/licenses/network-booster/LICENSE"

rm -rf -- "$dest/usr/lib/network-booster/repair"

if [ -z "$dest" ]; then
    systemctl daemon-reload
fi
