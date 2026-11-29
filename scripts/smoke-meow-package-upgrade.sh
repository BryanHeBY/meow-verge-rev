#!/usr/bin/env bash
# Disposable ARM64 CI root only. The old core fixture is stock native sleep,
# not an old release: it provides distinct approved bytes and a live old inode.
set -euo pipefail
die() { printf 'MVR package upgrade: %s\n' "$*" >&2; exit 1; }
[[ $# == 4 && $EUID == 0 && $(uname -m) == aarch64 ]] || die 'expect format, package, parent net namespace, and exact unit template'
mode=$1 package=$2 parent_net=$3 template=$4
[[ $(readlink /proc/self/ns/net) != "$parent_net" ]]
[[ $(findmnt -rn --first-only --mountpoint /run -o FSTYPE,PROPAGATION) == 'tmpfs private' ]]
[[ $(awk -F: 'NR > 2 {gsub(/ /, "", $1); print $1}' /proc/net/dev) == lo ]]
[[ ! -S /run/systemd/private && ! -S /run/dbus/system_bus_socket ]]
[[ -f /run/mvr-upgrade-fixture && -f "$package" && -f "$template" ]]
case "$mode" in
    deb) gui_command=WebKitWebDriver ;;
    arch) gui_command=xdotool ;;
    *) die 'unknown package format' ;;
esac
for command in curl ip openbox python3 "$gui_command" Xvfb; do
    command -v "$command" >/dev/null || die "missing native GUI prerequisite $command"
done
state=/var/lib/meow-verge-service
approved="$state/cores/verge-meow"
unit=/etc/systemd/system/meow-verge-service.service
enable=/etc/systemd/system/multi-user.target.wants/meow-verge-service.service
work=$(mktemp -d /run/mvr-upgrade.XXXXXXXX)
digest() { sha256sum "$1" | cut -d ' ' -f1; }
absent() { [[ ! -e "$1" && ! -L "$1" ]]; }
old_pid=
trap 'if [[ -n $old_pid ]]; then kill "$old_pid" 2>/dev/null || :; wait "$old_pid" 2>/dev/null || :; fi' EXIT
cat > "$work/reject-manager" <<'MANAGER'
#!/usr/bin/env bash
echo invoked >> /run/mvr-upgrade-manager-attempt
exit 99
MANAGER
chmod 755 "$work/reject-manager"
[[ ! -f /usr/bin/systemctl ]] || mount --bind "$work/reject-manager" /usr/bin/systemctl

case "$mode" in
deb)
    pkgname=$(dpkg-deb -f "$package" Package)
    version=$(dpkg-deb -f "$package" Version)
    [[ $(dpkg-deb -f "$package" Architecture) == arm64 ]]
    dpkg --compare-versions 0.0.0 lt "$version"
    if dpkg-query -W "$pkgname" >/dev/null 2>&1; then die 'candidate already installed'; fi
    package_install() { dpkg -i "$1"; }
    package_version() { dpkg-query -W -f '${Version}' "$pkgname"; }
    old_version=0.0.0
    package_install "$package"
    ;;
arch)
    meta=$(bsdtar -xOf "$package" .PKGINFO)
    pkgname=$(sed -n 's/^pkgname = //p' <<<"$meta")
    version=$(sed -n 's/^pkgver = //p' <<<"$meta")
    [[ $(sed -n 's/^arch = //p' <<<"$meta") == aarch64 ]] && [[ $(vercmp 0.0.0-1 "$version") == -1 ]]
    package_install() { pacman -U --noconfirm "$1"; }
    package_version() { pacman -Q "$pkgname" | cut -d ' ' -f2; }
    old_version=0.0.0-1
    # Arch build CI has already installed the exact candidate once.
    ;;
*) die 'unknown package format';;
esac
[[ $(package_version) == "$version" ]]
absent "$unit"; absent "$state"; absent "$enable"; absent /run/mvr-upgrade-manager-attempt
candidate=$(digest /usr/bin/verge-meow)
old=$(digest /usr/bin/sleep)
[[ $candidate != "$old" ]]
staging="$work/old"
install -Dm755 /usr/bin/sleep "$staging/usr/bin/verge-meow"
# The real core-only helper checks the entire package identity before
# installing any core. A same-name downgrade would remove omitted files.
package_executables=(meow-verge-rev meow-verge-service meow-verge-service-install meow-verge-service-uninstall)
for binary in "${package_executables[@]}"; do
    install -m755 "/usr/bin/$binary" "$staging/usr/bin/$binary"
done
if [[ $mode == deb ]]; then
    mkdir "$staging/DEBIAN"
    printf 'Package: %s\nVersion: %s\nArchitecture: arm64\nMaintainer: CI <ci@example.invalid>\nDescription: Synthetic previous MVR\n' "$pkgname" "$old_version" > "$staging/DEBIAN/control"
    fixture="$work/old.deb"
    dpkg-deb --build --root-owner-group "$staging" "$fixture"
else
    printf 'pkgname = %s\npkgver = %s\narch = aarch64\nsize = 0\n' "$pkgname" "$old_version" > "$staging/.PKGINFO"
    fixture="$work/old.pkg.tar.gz"
    bsdtar -czf "$fixture" -C "$staging" .PKGINFO usr
fi
# Exercise the historical registration first while the current daemon path
# is absent. Keep current last for the separate native GUI smoke.
absent "$state/install/meow-verge-service"
for registration in bin install; do
    package_install "$fixture"
    [[ $(package_version) == "$old_version" && $(digest /usr/bin/verge-meow) == "$old" ]]
    # Mirror the installer's protected parent/file requirements, with an
    # additional deterministic mode check for all the old fixture executables.
    for parent in / /usr /usr/bin; do
        [[ -d $parent && ! -L $parent && $(stat -c %u "$parent") == 0 ]]
        (( (8#$(stat -c %a "$parent") & 07022) == 0 ))
    done
    for binary in "${package_executables[@]}" verge-meow; do
        executable="/usr/bin/$binary"
        [[ -f $executable && ! -L $executable && $(stat -c '%a:%u:%g' "$executable") == 755:0:0 ]]
        cmp -s "$executable" "$staging/usr/bin/$binary"
    done
    service="$state/$registration/meow-verge-service"
    install -d -m700 "$state" "$state/$registration"
    install -m550 /usr/bin/meow-verge-service "$service"
    registered_daemon=$(digest "$service")
    install -d -m755 "$(dirname "$unit")"
    sed -e "s|{exec_start}|$service|g" -e 's/{group}/root/g' \
        -e 's/{runtime_directory}/meow-verge-service/g' "$template" > "$unit"
    chmod 644 "$unit"
    registered_unit=$(digest "$unit")
    meow-verge-service-install --install-core /usr/bin/verge-meow --sha256 "$old"
    [[ $(digest "$approved") == "$old" ]]
    "$approved" 90 &
    old_pid=$!
    for ((i=0; i<30; i++)); do
        [[ $(readlink "/proc/$old_pid/exe") == "$approved" ]] && break
        sleep .05
    done
    [[ $(digest "/proc/$old_pid/exe") == "$old" ]]

    # The fixture must not call the approval helper for candidate bytes.
    package_install "$package"
    [[ $(package_version) == "$version" ]]
    absent /run/mvr-upgrade-manager-attempt; absent "$enable"
    [[ $(digest "/proc/$old_pid/exe") == "$old" ]]
    [[ $(digest "$unit") == "$registered_unit" && $(digest "$service") == "$registered_daemon" ]]
    [[ $(digest /usr/bin/verge-meow) == "$candidate" && $(digest "$approved") == "$candidate" ]]
    if [[ $registration == bin ]]; then
        # An interrupted package transaction may replay the same upgrade.
        # The real helper should leave its newly staged inode in place.
        staged_inode=$(stat -c '%d:%i' "$approved")
        package_install "$package"
        [[ $(stat -c '%d:%i' "$approved") == "$staged_inode" ]]
        [[ $(digest "$approved") == "$candidate" && $(digest "/proc/$old_pid/exe") == "$old" ]]
        [[ $(digest "$unit") == "$registered_unit" && $(digest "$service") == "$registered_daemon" ]]
        absent /run/mvr-upgrade-manager-attempt; absent "$enable"
    fi
    kill "$old_pid"; wait "$old_pid" || :; old_pid=
    printf 'package_upgrade=%s registration=%s old_sha256=%s installed_and_approved_sha256=%s old_process_retained=yes\n' \
        "$mode" "$registration" "$old" "$candidate"
done
printf '%s\n' "$candidate" > /run/mvr-upgrade-approved-sha256
# Mark service registration for the GUI without starting or enabling a host
# service. The actual installed daemon is started by the isolated GUI driver.
mkdir -p /run/openrc /etc/init.d
install -m755 /dev/null /etc/init.d/meow-verge-service
python3 -I "$(dirname "$0")/smoke-meow-native-gui.py" --verify-package-upgrade "$mode"
