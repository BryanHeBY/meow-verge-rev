#!/usr/bin/env bash
# Explicit opt-in only: use a trusted, locally built/extracted native MVR package.
# This tests native app+service URL-test and opt-in LAN controls.
# See smoke-meow-tun.py for the TUN packet-flow regression.
set -euo pipefail
die() { echo "Native MVR GUI smoke: $*" >&2; exit 1; }
[[ $(uname -s) == Linux && $EUID == 0 ]] || die "requires root on a disposable Linux runner"
[[ ($# == 1 || $# == 3) && -d "$1/usr/bin" ]] ||
    die "usage: sudo bash $0 EXTRACTED_PACKAGE_ROOT [--cold-boot VERIFIED_CORE_SHA256 | --lan-mode sidecar|service]"
cold_digest=
lan_mode=
budget=100s
if [[ $# == 3 ]]; then
    if [[ $2 == --lan-mode && ($3 == sidecar || $3 == service) ]]; then
        lan_mode=$3
        budget=180s
    else
        [[ $2 == --cold-boot && $3 =~ ^[a-f0-9]{64}$ ]] || die "invalid cold-boot proof arguments"
        cold_digest=$3
        budget=145s
        command -v curl >/dev/null || die "missing curl"
    fi
fi
[[ -n $lan_mode || -c /dev/net/tun ]] || die "/dev/net/tun character device is required"
for command in findmnt install ip mount openbox python3 sha256sum timeout unshare WebKitWebDriver Xvfb; do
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
    "$(readlink /proc/self/ns/mnt)" "$(readlink /proc/self/ns/net)" "$package" "$driver" "$cold_digest" "$lan_mode" "${binaries[@]}" <<'BASH'
parent_mount=$1 parent_net=$2 package=$3 driver=$4 cold_digest=$5 lan_mode=$6
shift 6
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
[[ ! -e /run/systemd/system ]] || die "fixture must use its isolated OpenRC evidence"
if [[ $lan_mode == sidecar ]]; then
    [[ ! -e /etc/init.d/meow-verge-service && ! -L /etc/init.d/meow-verge-service ]] ||
        die "Sidecar fixture requires genuine absent registration"
else
    install -m755 /dev/null /etc/init.d/meow-verge-service
fi

if [[ -n $lan_mode ]]; then
    mkdir -m755 /tmp/lib /tmp/lib-work
    mount -t overlay overlay -o lowerdir=/usr/lib,upperdir=/tmp/lib,workdir=/tmp/lib-work /usr/lib
    [[ $(findmnt -rn --first-only --mountpoint /usr/lib -o FSTYPE) == overlay ]] ||
        die "expected fixture-only /usr/lib overlay"
    [[ $(findmnt -rn --first-only --mountpoint /usr/lib -o PROPAGATION) == private ]] ||
        die "resource overlay must be private"
    resources="/usr/lib/Meow Verge Rev/resources"
    mkdir -p "$resources"
    for file in Country.mmdb ASN.mmdb geoip.dat geosite.dat; do
        source="$package$resources/$file"
        [[ -s "$source" && -f "$source" && ! -L "$source" ]] || die "missing built native resource $file"
        install -m644 "$source" "$resources/$file"
    done
fi
if [[ -e /etc/resolv.conf || -L /etc/resolv.conf ]]; then
    unlink /etc/resolv.conf
fi
printf 'nameserver 127.0.0.53\noptions timeout:1 attempts:1\n' >/etc/resolv.conf
digest=$(sha256sum /usr/bin/verge-meow)
digest=${digest%% *}
[[ -z $cold_digest || $digest == "$cold_digest" ]] || die "cold package core digest does not match independent build"
# The core-only code path returns before service registration/activation.
if [[ $lan_mode != sidecar ]]; then
    meow-verge-service-install --install-core /usr/bin/verge-meow --sha256 "$digest"
fi
if [[ -n $lan_mode ]]; then
    exec python3 -I "$driver" --lan-mode "$lan_mode"
fi
if [[ -n $cold_digest ]]; then
    exec python3 -I "$driver" --cold-boot "$cold_digest"
fi
exec python3 -I "$driver"
BASH
