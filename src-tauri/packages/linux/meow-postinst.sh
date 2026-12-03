#!/bin/sh
# Debian invokes configure OLD_VERSION on upgrade. Arch calls the same
# function from post_upgrade; RPM passes an installed-instance count.
# No package hook registers, starts, or restarts a daemon.
meow_path_is_protected() {
    [ ! -L "$1" ] && [ -f "$1" ] || return 1
    entry=$(/usr/bin/stat -c '%u:%g:%a' -- "$1") || return 1
    case "$entry" in
        0:0:644|0:0:755|0:0:550|0:0:555|0:0:600|0:0:700) ;;
        *) return 1 ;;
    esac
    parent=$1
    while [ "$parent" != / ]; do
        parent=${parent%/*}
        parent=${parent:-/}
        [ ! -L "$parent" ] && [ -d "$parent" ] || return 1
        # Require root (as the Rust helper does) and no writable group/other,
        # sticky, or set-ID bits. Accept private as well as public trees.
        entry=$(/usr/bin/stat -c '%u:%a' -- "$parent") || return 1
        case "$entry" in
            0:[0-7][0145][0145]) ;;
            *) return 1 ;;
        esac
    done
}

meow_standard_registration() {
    if [ -e "$unit" ] || [ -L "$unit" ]; then
        # Do not qualify alternate systemd startup overrides by merely finding
        # the expected command in the main file.
        # Standard systemd system-unit search path only. A custom manager
        # UnitPath is outside package-hook detection (we never query the manager).
        for directory in /etc/systemd/system.control /run/systemd/system.control \
            /run/systemd/transient /run/systemd/generator.early \
            /etc/systemd/system /etc/systemd/system.attached /run/systemd/system \
            /run/systemd/system.attached /run/systemd/generator \
            /usr/local/lib/systemd/system /usr/lib/systemd/system \
            /lib/systemd/system /run/systemd/generator.late; do
            if [ "$directory" != /etc/systemd/system ]; then
                alternate=$directory/meow-verge-service.service
                [ ! -e "$alternate" ] && [ ! -L "$alternate" ] || return 1
            fi
            for name in meow-verge-service.service.d meow-verge-.service.d meow-.service.d service.d; do
                override=$directory/$name
                [ ! -e "$override" ] && [ ! -L "$override" ] || return 1
            done
        done
        [ ! -e "$openrc" ] && [ ! -L "$openrc" ] || return 1
        meow_path_is_protected "$unit" || return 1
        /usr/bin/grep -Eq '^Group=[A-Za-z0-9_.-]+$' "$unit" || return 1
        actual=$(/usr/bin/sed -E 's/^Group=[A-Za-z0-9_.-]+$/Group={group}/' "$unit") || return 1
        standard=$(/usr/bin/cat <<'SYSTEMD'
[Unit]
Description=Meow Verge Service manages the pinned Meow core.
After=network-online.target nftables.service iptables.service

[Service]
Type=simple
ExecStart=/var/lib/meow-verge-service/install/meow-verge-service
Group={group}
Restart=always
RestartSec=5
RuntimeDirectory=meow-verge-service
RuntimeDirectoryMode=0755

[Install]
WantedBy=multi-user.target
SYSTEMD
) || return 1
        [ "$actual" != "$standard" ] || return 0

        # Older Meow installers registered the same daemon/unit from bin/.
        # Both versions launch the root-owned approved core in cores/. Only
        # accept this exact historical unit; no rewriting or invoking it.
        legacy=$(printf '%s\n' "$standard" | /usr/bin/sed \
            's|^ExecStart=/var/lib/meow-verge-service/install/meow-verge-service$|ExecStart=/var/lib/meow-verge-service/bin/meow-verge-service|') ||
            return 1
        [ "$actual" = "$legacy" ] || return 1
        meow_path_is_protected "$approved" && [ -x "$approved" ] || return 1
        service=$legacy_service
    else
        # Never source the registration or a local OpenRC override as root.
        override=/etc/conf.d/meow-verge-service
        [ ! -e "$override" ] && [ ! -L "$override" ] || return 1
        meow_path_is_protected "$openrc" || return 1
        actual=$(/usr/bin/sed -E 's/^command_user="root:[A-Za-z0-9_.-]+"$/command_user="root:{group}"/' "$openrc") || return 1
        [ "$actual" = "$(/usr/bin/cat <<'OPENRC'
#!/sbin/openrc-run

description="Meow Verge Service helps to launch Clash Core."
supervisor="supervise-daemon"
command="/var/lib/meow-verge-service/install/meow-verge-service"
command_user="root:{group}"
respawn_delay=5
respawn_max=0

depend() {
	after net
	use nftables iptables
}
OPENRC
)" ]
    fi
}

meow_stage_installed_core() {
    unit=/etc/systemd/system/meow-verge-service.service
    openrc=/etc/init.d/meow-verge-service
    service=/var/lib/meow-verge-service/install/meow-verge-service
    legacy_service=/var/lib/meow-verge-service/bin/meow-verge-service
    approved=/var/lib/meow-verge-service/cores/verge-meow
    core=/usr/bin/verge-meow
    installer=/usr/bin/meow-verge-service-install
    if [ ! -e "$unit" ] && [ ! -L "$unit" ] && [ ! -e "$openrc" ] && [ ! -L "$openrc" ]; then
        return 0
    fi
    if ! meow_standard_registration ||
        ! meow_path_is_protected "$service" || [ ! -x "$service" ] ||
        ! meow_path_is_protected "$core" || [ ! -x "$core" ] ||
        ! meow_path_is_protected "$installer" || [ ! -x "$installer" ]; then
        printf '%s\n' 'MeowZ Verge Reg: core not staged: existing service or package files are not trusted. Use the app to repair the service before next activation.' >&2
        return 0
    fi
    digest=$(/usr/bin/sha256sum -- "$core") && digest=$(printf '%s\n' "$digest" | /usr/bin/cut -d ' ' -f 1) &&
        "$installer" --install-core "$core" --sha256 "$digest" && return 0
    printf '%s\n' 'MeowZ Verge Reg: core staging failed. The running service was not restarted. Use the app to repair the service before next activation.' >&2
    # Package remains installed; the app must compare actual approved bytes.
    return 0
}

# Package manager post-install entry point
case "${1-}" in
    configure)
        # Debian passes an old version only on upgrade.
        if [ -n "${2-}" ]; then
            meow_stage_installed_core
        fi
        ;;
    ''|*[!0-9]*)
        ;;
    *)
        # RPM passes 1 on first install and >1 while replacing an old package.
        if [ "$#" -eq 1 ] && [ "$1" -gt 1 ] 2>/dev/null; then
            meow_stage_installed_core
        fi
        ;;
esac
