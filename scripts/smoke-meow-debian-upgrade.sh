#!/usr/bin/env bash
# Trusted package; run only on the disposable ARM64 CI runner.
set -euo pipefail
[[ $EUID == 0 && $# == 1 && $(uname -m) == aarch64 ]]
here=$(realpath "$(dirname "$0")")
package=$(realpath "$1")
[[ -f $package ]]
exec timeout --kill-after=8s 150s unshare --mount --propagation private --net \
    --ipc --pid --fork --mount-proc --kill-child -- \
    env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root LC_ALL=C.UTF-8 bash -eu -s -- \
    "$(readlink /proc/self/ns/mnt)" "$(readlink /proc/self/ns/net)" "$here" "$package" <<'INNER'
[[ $$ == 1 && $(readlink /proc/self/ns/mnt) != "$1" && $(readlink /proc/self/ns/net) != "$2" ]]
[[ $(findmnt -rn --first-only --mountpoint / -o PROPAGATION) == private ]]
mount -t tmpfs -o mode=1777,nosuid,nodev tmpfs /tmp
mount -t tmpfs -o mode=755,nosuid,nodev tmpfs /run
mount -t tmpfs -o mode=700,nosuid,nodev tmpfs /root
mkdir -m1777 /tmp/.X11-unix
for tree in usr etc var; do
    mkdir "/tmp/upper-$tree" "/tmp/work-$tree"
    mount -t overlay overlay -o "lowerdir=/$tree,upperdir=/tmp/upper-$tree,workdir=/tmp/work-$tree" "/$tree"
    [[ $(findmnt -rn --first-only --mountpoint "/$tree" -o FSTYPE,PROPAGATION) == 'overlay private' ]]
done
[[ ! -S /run/systemd/private && ! -S /run/dbus/system_bus_socket ]]
printf '#!/bin/sh\nexit 101\n' >/usr/sbin/policy-rc.d
chmod 755 /usr/sbin/policy-rc.d
# dpkg requires these maintainer-script tools in the same clean PATH.
for command in dpkg dpkg-deb dpkg-query ldconfig start-stop-daemon; do
    command -v "$command" >/dev/null || {
        printf 'Debian upgrade fixture: missing required command %s\n' "$command" >&2
        exit 1
    }
done
: > /run/mvr-upgrade-fixture
bash "$3/smoke-meow-package-upgrade.sh" deb "$4" "$2" \
    "$3/../vendor/meow-verge-service-ipc/resources/systemd_service_unit.tmpl"
INNER
