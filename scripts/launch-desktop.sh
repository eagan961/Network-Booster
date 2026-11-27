#!/usr/bin/env bash
set -eu

app_dir=$(dirname -- "$0")
if [[ -x /usr/bin/booster-gui ]]; then
    exec /usr/bin/booster-gui "$@"
fi
exec "$app_dir/booster-gui" "$@"
