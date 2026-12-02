#!/usr/bin/env bash
# Explicit opt-in only: use a trusted, locally built/extracted native MVR package.
# This tests the native app+service and URL-test controls, not kernel ingress
# traffic; see smoke-meow-tun.py for the separate TUN packet-flow regression.
set -euo pipefail
die() { echo "Native MVR GUI smoke: $*" >&2; exit 1; }
[[ $(uname -s) == Linux && $EUID == 0 ]] || die "requires root on a disposable Linux runner"
[[ ($# == 1 || $# == 3) && -d "$1/usr/bin" ]] ||
    die "usage: sudo bash $0 EXTRACTED_PACKAGE_ROOT [--cold-boot VERIFIED_CORE_SHA256]"
scoped_off=${MVR_TEST_SCOPED_OFFLINE_TUN:-0}
legacy_helper=${MVR_TEST_SCOPED_LEGACY_HELPER:-}
if [[ $scoped_off == 1 ]]; then
    if [[ -n $legacy_helper ]]; then legacy_helper=$(realpath -e -- "$legacy_helper"); fi
    [[ ${GITHUB_ACTIONS-} == true && ${RUNNER_ENVIRONMENT-} == github-hosted ]] ||
        die "scoped OFF smoke requires a disposable GitHub-hosted Linux runner"
fi
cold_digest=
budget=100s
if [[ $# == 3 ]]; then
    [[ $2 == --cold-boot && $3 =~ ^[a-f0-9]{64}$ ]] || die "invalid cold-boot proof arguments"
    cold_digest=$3
    budget=145s
    command -v curl >/dev/null || die "missing curl"
    if [[ -n ${MVR_TEST_RECOVERED_SETTINGS-} ]]; then
        [[ ${GITHUB_ACTIONS-} == true && ${RUNNER_ENVIRONMENT-} == github-hosted ]] ||
            die "recovery settings test requires a disposable GitHub-hosted Linux runner"
        [[ ${MVR_TEST_RECOVERED_SETTINGS} == on || ${MVR_TEST_RECOVERED_SETTINGS} == off ]] ||
            die "invalid recovered setting case"
        [[ ${MVR_TEST_RECOVERED_REATTACH-} == 1 ]] || die "missing reattach mode"
        command -v dbus-daemon >/dev/null && command -v gsettings >/dev/null ||
            die "missing private dconf session dependencies"
        budget=170s
    fi
fi
[[ -c /dev/net/tun ]] || die "/dev/net/tun character device is required"
for command in findmnt install ip mount mountpoint openbox python3 sha256sum timeout umount unshare WebKitWebDriver Xvfb; do
    command -v "$command" >/dev/null || die "missing $command"
done
driver=$(realpath "$(dirname "$0")/smoke-meow-native-gui.py")
package=$(realpath "$1")
binaries=(meow-verge-rev verge-meow meow-verge-service meow-verge-service-install meow-verge-service-uninstall)
for binary in "${binaries[@]}"; do
    [[ -f "$package/usr/bin/$binary" && ! -L "$package/usr/bin/$binary" ]] || die "missing packaged $binary"
done

timeout --kill-after=8s "$budget" unshare --mount --propagation private --net --ipc \
    --pid --fork --mount-proc --kill-child bash -es -- \
    "$(readlink /proc/self/ns/mnt)" "$(readlink /proc/self/ns/net)" "$package" "$driver" "$cold_digest" "$scoped_off" "$legacy_helper" "${binaries[@]}" <<'BASH'
parent_mount=$1 parent_net=$2 package=$3 driver=$4 cold_digest=$5 scoped_off=$6 legacy_helper=$7
shift 7
set -Eeuo pipefail
trap 'printf "Native MVR GUI namespace setup failed at line %s: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR
die() { printf "Native MVR GUI namespace setup: %s\n" "$*" >&2; exit 1; }
[[ $(readlink /proc/self/ns/mnt) != "$parent_mount" ]] || die "mount namespace was not isolated"
[[ $(readlink /proc/self/ns/net) != "$parent_net" ]] || die "network namespace was not isolated"
root_propagation=$(findmnt -rn --first-only --mountpoint / -o PROPAGATION)
[[ $root_propagation == private ]] || die "root propagation is '$root_propagation', expected private"

# Keep all native install/runtime locations disposable. Do not use systemctl,
# reach the host service, or run the service registration/uninstall branches.
mount -t tmpfs -o mode=1777,nosuid,nodev tmpfs /tmp
mkdir -m1777 /tmp/.X11-unix
for overlay in bin etc sbin; do
    mkdir -m755 "/tmp/$overlay" "/tmp/$overlay-work"
done
mount -t overlay overlay -o lowerdir=/usr/bin,upperdir=/tmp/bin,workdir=/tmp/bin-work /usr/bin
mount -t overlay overlay -o lowerdir=/etc,upperdir=/tmp/etc,workdir=/tmp/etc-work /etc
for state in /run /var/lib /var/log; do
    mount -t tmpfs -o mode=755,nosuid,nodev tmpfs "$state"
    state_type=$(findmnt -rn --first-only --mountpoint "$state" -o FSTYPE)
    state_propagation=$(findmnt -rn --first-only --mountpoint "$state" -o PROPAGATION)
    [[ $state_type == tmpfs && $state_propagation == private ]] ||
        die "$state is '$state_type $state_propagation', expected private tmpfs"
done
for binary in "$@"; do
    install -m755 "$package/usr/bin/$binary" "/usr/bin/$binary"
done
# The app's Linux registration probe supports OpenRC. Provide only the marker,
# then run the real Unix daemon directly inside the fixture.
mkdir -p /run/openrc /etc/init.d
install -m755 /dev/null /etc/init.d/meow-verge-service
if [[ -e /etc/resolv.conf || -L /etc/resolv.conf ]]; then
    unlink /etc/resolv.conf
fi
printf 'nameserver 127.0.0.53\noptions timeout:1 attempts:1\n' >/etc/resolv.conf
if [[ $scoped_off == 1 ]]; then
    mount --bind /etc/resolv.conf /etc/resolv.conf
    mount -o remount,bind,ro /etc/resolv.conf
    findmnt --mountpoint /etc/resolv.conf -nro VFS-OPTIONS | grep -Eq '(^|,)ro(,|$)'
fi
export MVR_TEST_SCOPED_OFFLINE_TUN=$scoped_off
digest=$(sha256sum /usr/bin/verge-meow)
digest=${digest%% *}
[[ -z $cold_digest || $digest == "$cold_digest" ]] || die "cold package core digest does not match independent build"
# The core-only code path returns before service registration/activation.
meow-verge-service-install --install-core /usr/bin/verge-meow --sha256 "$digest"
if [[ $scoped_off == 1 && -n $legacy_helper ]]; then
    # Test actual helper repair in the existing private PID/mount/net
    # fixture. The OpenRC adapter starts only this fixture's installed path.
    mount -t overlay overlay -o lowerdir=/usr/sbin,upperdir=/tmp/sbin,workdir=/tmp/sbin-work /usr/sbin
    # Match ServicePaths::install_dir; OpenRC must run the installer-published file.
    installed=/var/lib/meow-verge-service/bin/meow-verge-service
    socket=/run/meow-verge-service/service.sock
    archive_helper=$package/usr/bin/meow-verge-service
    cmp "$archive_helper" /usr/bin/meow-verge-service
    pidfile=/run/mvr-scoped-fixture-daemon.pid
    mkdir -p -m700 "$(dirname "$installed")"
    install -m550 "$legacy_helper" "$installed"
    cmp "$installed" "$legacy_helper"
    ! cmp -s "$installed" /usr/bin/meow-verge-service
    /usr/bin/bash -c 'exec "$1"' -- "$installed" > /run/mvr-scoped-legacy.log 2>&1 &
    legacy_pid=$!
    printf '%s\n' "$legacy_pid" > "$pidfile"
    protocol() {
        curl --noproxy '*' --silent --show-error --max-time 1 --unix-socket "$socket" \
            -H 'X-IPC-Magic: A thing of beauty is a joy for ever. Its loveliness increases; it will never pass into nothingness.' \
            http://localhost/version |
            python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["protocol"]["revision"])'
    }
    await_revision() {
        local observed=
        for _ in {1..35}; do
            observed=$(protocol 2>/dev/null) || observed=unavailable
            if [[ $observed == "$1" ]]; then
                printf 'fixture helper protocol revision=%s\n' "$observed"
                return 0
            fi
            sleep .15
        done
        die "runtime helper did not advertise protocol revision $1 (observed: ${observed:-empty})"
    }
    await_revision 9
    # The deployed core-only hook is intentionally not a daemon upgrade.
    meow-verge-service-install --install-core /usr/bin/verge-meow --sha256 "$digest"
    await_revision 9
    cmp "/proc/$legacy_pid/exe" "$legacy_helper"
    cat >/usr/sbin/rc-update <<'RCUPDATE'
#!/usr/bin/env bash
set -euo pipefail
[[ $# == 3 && $1 == add && $2 == meow-verge-service && $3 == default ]]
RCUPDATE
    cat >/usr/sbin/rc-service <<'RCSERVICE'
#!/usr/bin/env bash
set -euo pipefail
[[ $# == 2 && $1 == meow-verge-service && -d /run/openrc ]]
pidfile=/run/mvr-scoped-fixture-daemon.pid
case "$2" in
    stop)
        if [[ -f $pidfile ]]; then
            read -r pid <"$pidfile"
            [[ $pid =~ ^[0-9]+$ ]]
            [[ $(readlink "/proc/$pid/exe") == /var/lib/meow-verge-service/bin/meow-verge-service ]]
            kill -TERM "$pid"
            for _ in {1..30}; do
                [[ ! -S /run/meow-verge-service/service.sock ]] && break
                sleep .15
            done
            [[ ! -S /run/meow-verge-service/service.sock ]]
        fi
        ;;
    restart)
        # Verify the real installer generated the exact expected OpenRC command.
        grep -Fx 'command="/var/lib/meow-verge-service/bin/meow-verge-service"' /etc/init.d/meow-verge-service
        /var/lib/meow-verge-service/bin/meow-verge-service >/run/mvr-scoped-repaired.log 2>&1 < /dev/null &
        printf '%s\n' "$!" > "$pidfile"
        ;;
    *) exit 1 ;;
esac
RCSERVICE
    chmod 755 /usr/sbin/{rc-service,rc-update}
    CLASH_VERGE_SERVICE_GID=0 meow-verge-service-install --install-service --install-core /usr/bin/verge-meow --sha256 "$digest"
    wait "$legacy_pid"
    read -r repaired_pid < "$pidfile"
    [[ $repaired_pid =~ ^[0-9]+$ && $repaired_pid != "$legacy_pid" ]] ||
        die "the fixture adapter did not record a new helper PID"
    sha256sum "$archive_helper" /usr/bin/meow-verge-service "$legacy_helper" "$installed"
    [[ -e /proc/$repaired_pid/exe ]] || die "the newly started fixture helper exited before protocol inspection"
    sha256sum "/proc/$repaired_pid/exe" /var/lib/meow-verge-service/cores/verge-meow
    cmp "$installed" "$archive_helper" || die "the installer did not publish the archived helper"
    cmp "/proc/$repaired_pid/exe" "$archive_helper" || die "the fixture adapter did not execute the published helper"
    cmp /var/lib/meow-verge-service/cores/verge-meow /usr/bin/verge-meow
    await_revision 10
    kill -TERM "$repaired_pid"
    for _ in {1..35}; do
        [[ ! -S $socket && ! -e /proc/$repaired_pid/exe ]] && break
        sleep .15
    done
    [[ ! -S $socket && ! -e /proc/$repaired_pid/exe ]]
    export MVR_SCOPED_SERVICE_EXE=$installed
    printf 'VERIFIED core-only refresh kept revision 9 and approved helper repair installed exact revision 10\n'
fi
if [[ -n $cold_digest ]]; then
    exec python3 -I "$driver" --cold-boot "$cold_digest"
fi
exec python3 -I "$driver"
BASH
