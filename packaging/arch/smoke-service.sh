#!/usr/bin/env bash
# Only run inside the isolated CI chroot. Record manager behavior without a real systemd.
set -euo pipefail
umask 022
[[ $EUID == 0 && -e /ci-meow/smoke && ! -S /run/systemd/private && ! -e /dev/net/tun ]]
[[ $(awk '{print $1,$2,$3}' /proc/self/uid_map) != "0 0 4294967295" ]]
[[ $(find /run -mindepth 1 -print -quit) == "" && -c /dev/null ]]
: </dev/null
[[ $(awk -F: 'NR > 2 {gsub(/ /, "", $1); print $1}' /proc/net/dev) == lo ]]
if [[ ${1:-} == --check-isolation ]]; then exit 0; fi
[[ ${1:-} == --exercise ]]

state=/var/lib/meow-verge-service
service="$state/install/meow-verge-service"
core="$state/cores/verge-meow"
unit=/etc/systemd/system/meow-verge-service.service
[[ ! -e "$unit" && ! -e "$state" ]]

mv /usr/bin/systemctl /ci-meow/systemctl-original
cat >/usr/bin/systemctl <<'MANAGER'
#!/usr/bin/bash
set -euo pipefail
printf '%s\n' "$*" >> /run/meow-verge-ci-commands
runtime=/run/meow-verge-service
pidfile=/run/meow-verge-ci.pid
case "$*" in
    daemon-reload|'enable meow-verge-service.service'|'disable meow-verge-service.service') ;;
    'start meow-verge-service.service')
        install -d -m755 "$runtime"
        /var/lib/meow-verge-service/install/meow-verge-service \
            </dev/null >/run/meow-verge-ci-daemon.log 2>&1 &
        echo "$!" > "$pidfile"
        ;;
    'stop meow-verge-service.service')
        if [[ -f "$pidfile" ]]; then
            pid=$(cat "$pidfile")
            [[ $pid =~ ^[0-9]+$ && "$(readlink "/proc/$pid/exe")" == /var/lib/meow-verge-service/install/meow-verge-service ]]
            kill -TERM "$pid"
            for ((i=0; i<50; i++)); do
                [[ -e "/proc/$pid/exe" ]] || break
                sleep 0.1
            done
            [[ ! -e "/proc/$pid/exe" ]]
            rm -rf -- "$runtime"
            rm -f -- "$pidfile"
        fi
        ;;
    *) exit 1 ;;
esac
MANAGER
chmod 755 /usr/bin/systemctl

mv /usr/bin/verge-meow /ci-meow/verified-package-core
cat >/usr/bin/verge-meow <<'CORE'
#!/usr/bin/bash
touch /run/meow-verge-ci-core-started
exit 99
CORE
chmod 755 /usr/bin/verge-meow
trap 'if [[ -f /run/meow-verge-ci-daemon.log ]]; then cat /run/meow-verge-ci-daemon.log; fi' EXIT
SUDO_UID=0 SUDO_GID=0 /usr/bin/meow-verge-service-install \
    --install-service --install-core /usr/bin/verge-meow

[[ $(stat -c '%a:%u:%g' "$unit") == 644:0:0 ]]
[[ $(stat -c '%a:%u:%g' "$service") == 550:0:0 ]]
[[ $(stat -c '%a:%u:%g' "$core") == 550:0:0 ]]
grep -Fx "ExecStart=$service" "$unit"
grep -Fx 'RuntimeDirectory=meow-verge-service' "$unit"
cmp "$service" /usr/bin/meow-verge-service
cmp "$core" /usr/bin/verge-meow
test -S /run/meow-verge-service/service.sock
test ! -e /run/meow-verge-ci-core-started

/usr/bin/meow-verge-service-uninstall
[[ ! -e "$unit" && ! -e "$service" && ! -e "$core" ]]
[[ ! -e /run/meow-verge-service && ! -e /run/meow-verge-ci.pid ]]
test ! -e /run/meow-verge-ci-core-started
sed '1{/^stop meow-verge-service\.service$/d;}' /run/meow-verge-ci-commands > /run/meow-verge-ci-normalized
diff -u - /run/meow-verge-ci-normalized <<'COMMANDS'
daemon-reload
enable meow-verge-service.service
start meow-verge-service.service
stop meow-verge-service.service
disable meow-verge-service.service
daemon-reload
COMMANDS

mv /ci-meow/verified-package-core /usr/bin/verge-meow
mv /ci-meow/systemctl-original /usr/bin/systemctl
