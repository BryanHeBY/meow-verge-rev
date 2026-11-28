#!/usr/bin/env bash
# Explicit opt-in only: use a trusted, locally built/extracted native MVR package.
# This tests the native app+service and URL-test controls, not kernel ingress
# traffic; see smoke-meow-tun.py for the separate TUN packet-flow regression.
set -euo pipefail
die() { echo "Native MVR GUI smoke: $*" >&2; exit 1; }
[[ $(uname -s) == Linux && $EUID == 0 ]] || die "requires root on a disposable Linux runner"
[[ $# == 1 && -d "$1/usr/bin" ]] || die "usage: sudo bash $0 EXTRACTED_PACKAGE_ROOT"
[[ -c /dev/net/tun ]] || die "/dev/net/tun character device is required"
for command in findmnt install ip mount openbox python3 sha256sum timeout unshare WebKitWebDriver Xvfb; do
    command -v "$command" >/dev/null || die "missing $command"
done
driver=$(realpath "$(dirname "$0")/smoke-meow-native-gui.py")
package=$(realpath "$1")
binaries=(meow-verge-rev verge-meow meow-verge-service meow-verge-service-install meow-verge-service-uninstall)
for binary in "${binaries[@]}"; do
    [[ -f "$package/usr/bin/$binary" && ! -L "$package/usr/bin/$binary" ]] || die "missing packaged $binary"
done

timeout --kill-after=8s 100s unshare --mount --propagation private --net --ipc \
    --pid --fork --mount-proc --kill-child bash -es -- \
    "$(readlink /proc/self/ns/mnt)" "$(readlink /proc/self/ns/net)" "$package" "$driver" "${binaries[@]}" <<'BASH'
parent_mount=$1 parent_net=$2 package=$3 driver=$4
shift 4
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
for overlay in bin etc; do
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
digest=$(sha256sum /usr/bin/verge-meow)
# The core-only code path returns before service registration/activation.
meow-verge-service-install --install-core /usr/bin/verge-meow --sha256 "${digest%% *}"
exec python3 -I "$driver"
BASH
