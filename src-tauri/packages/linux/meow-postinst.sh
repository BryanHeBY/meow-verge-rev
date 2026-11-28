#!/bin/sh
# Debian invokes configure OLD_VERSION on upgrade. Arch calls the same
# function from post_upgrade. Neither package registers or starts a daemon.
meow_path_is_protected() {
    [ ! -L "$1" ] && [ -f "$1" ] || return 1
    entry=$(/usr/bin/stat -c '%u:%g:%a' -- "$1") || return 1
    case "$entry" in
        0:0:644|0:0:755|0:0:550|0:0:555|0:0:600|0:0:700) return 0 ;;
    esac
    return 1
}

meow_stage_installed_core() {
    unit=/etc/systemd/system/meow-verge-service.service
    openrc=/etc/init.d/meow-verge-service
    service=/var/lib/meow-verge-service/install/meow-verge-service
    core=/usr/bin/verge-meow
    installer=/usr/bin/meow-verge-service-install
    if [ ! -e "$unit" ] && [ ! -L "$unit" ] && [ ! -e "$openrc" ] && [ ! -L "$openrc" ]; then
        return 0
    fi
    if ! { meow_path_is_protected "$unit" || meow_path_is_protected "$openrc"; } ||
        ! meow_path_is_protected "$service" ||
        ! meow_path_is_protected "$core" || [ ! -x "$core" ] ||
        ! meow_path_is_protected "$installer" || [ ! -x "$installer" ]; then
        printf '%s\n' 'Meow Verge Rev: core not staged: existing service or package files are not trusted. Use the app to repair the service before next activation.' >&2
        return 0
    fi
    digest=$(/usr/bin/sha256sum -- "$core") && digest=$(printf '%s\n' "$digest" | /usr/bin/cut -d ' ' -f 1) &&
        "$installer" --install-core "$core" --sha256 "$digest" && return 0
    printf '%s\n' 'Meow Verge Rev: core staging failed. The running service was not restarted. Use the app to repair the service before next activation.' >&2
    # Package remains installed; the app must compare actual approved bytes.
    return 0
}

# Debian maintainer-script entry point
if [ "${1-}" = configure ] && [ -n "${2-}" ]; then
    meow_stage_installed_core
fi
