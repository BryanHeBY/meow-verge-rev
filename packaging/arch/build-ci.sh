#!/usr/bin/env bash
# Repackage the tested ARM64 Debian payload with native Arch makepkg.
set -euo pipefail

fail() { printf 'Arch package validation: %s\n' "$*" >&2; exit 1; }

: "${RUNNER_TEMP:?}" "${GITHUB_SHA:?}" "${GITHUB_RUN_NUMBER:?}" "${GITHUB_RUN_ATTEMPT:?}"
[[ $(uname -m) == aarch64 ]]
repo=$(git rev-parse --show-toplevel)
[[ $(git -C "$repo" rev-parse HEAD) == "$GITHUB_SHA" ]]
PYTHONDONTWRITEBYTECODE=1 python3 "$repo/packaging/arch/test_install_hooks.py"
input=$(realpath -- "${1:?expected Actions artifact directory}")
producer_ref=$GITHUB_SHA
arch_fault_diagnostic=0
if [[ $# == 2 && $2 == --diagnostic-producer ]]; then
    [[ "$GITHUB_ACTIONS" == true && "$GITHUB_REPOSITORY" == BryanHeBY/meow-verge-rev &&
       "$GITHUB_REF" == refs/heads/ci/mvr-arch-gui-diagnostic ]] ||
        fail "prior package allowed only on the owner's diagnostic ref"
    arch_fault_diagnostic=1
    producer_ref=c9f6e63b4f1929a0f2df5f27a9eea467fcb9bc63
    git merge-base --is-ancestor "$producer_ref" "$GITHUB_SHA"
    git diff --quiet "$producer_ref" "$GITHUB_SHA" -- . \
        ':(exclude).github/workflows/meow-arch-gui-diagnostic.yml' \
        ':(exclude)packaging/arch/build-ci.sh' ':(exclude)scripts/smoke-meow-native-gui.py' ||
        fail "diagnostic ref changed package producer sources"
elif [[ $# != 1 ]]; then
    fail "unexpected artifact arguments"
fi
core=$(git -C "$repo" rev-parse "$producer_ref:vendor/meow-rs")
[[ $(cat "$input/APP_COMMIT") == "$producer_ref" ]]
[[ $(cat "$input/MEOW_COMMIT") == "$core" ]]
service_source=$(git -C "$repo" rev-parse "$producer_ref:vendor/meow-verge-service-ipc")
[[ $(cat "$input/LINUX_SERVICE_SOURCE") == "$service_source" ]]
shopt -s nullglob
packages=("$input"/*.deb)
[[ ${#packages[@]} == 1 ]]
deb=${packages[0]}
expected=$(sha256sum "$deb" | cut -d' ' -f1)
# Require the exact producer receipt for the only package, not arbitrary paths
# from untrusted checksum manifests.
(cd "$input" && sha256sum "./${deb##*/}" | cmp -s - SHA256SUMS)
epoch=$(git -C "$repo" show -s --format=%ct "$GITHUB_SHA")
revision="$epoch.$GITHUB_RUN_NUMBER.$GITHUB_RUN_ATTEMPT"
[[ $revision =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]

work=$(mktemp -d "$RUNNER_TEMP/mvr-arch.XXXXXXXX")
root="$work/root"
out="$RUNNER_TEMP/mvr-arch-artifact"
[[ ${GITHUB_ACTIONS:-} == true && "$root" == "$RUNNER_TEMP"/mvr-arch.*/root ]] \
    || fail "refusing to prepare service rehearsal outside a disposable Actions directory"
mkdir -m 700 -p "$work/gnupg"
mkdir -p "$root" "$out"
fingerprint=68B3537F39A313B3E574D06777193F152BDBE6A6
mirror=https://ca.us.mirror.archlinuxarm.org
image=ArchLinuxARM-aarch64-latest.tar.gz
download() {
    curl --fail --show-error --silent --location --retry 3 --proto '=https' \
        --proto-redir '=https' --output "$2" "$1"
}
download "$mirror/os/$image" "$work/$image"
download "$mirror/os/$image.sig" "$work/$image.sig"
download "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0x$fingerprint" "$work/key.asc"
gpg --homedir "$work/gnupg" --batch --import "$work/key.asc"
gpg --homedir "$work/gnupg" --batch --export "$fingerprint" >"$work/rootfs-keyring.gpg"
test -s "$work/rootfs-keyring.gpg"
gpgv --keyring "$work/rootfs-keyring.gpg" "$work/$image.sig" "$work/$image"
image_sha=$(sha256sum "$work/$image" | cut -d' ' -f1)
sudo tar --numeric-owner --acls --xattrs --xattrs-include='*' -xzf "$work/$image" -C "$root"
rm -- "$work/$image"
# The image's archive root can be owned by its builder; never change descendants.
sudo chown 0:0 -- "$root"
sudo chmod 0755 -- "$root"
[[ $(stat -c '%a:%u:%g' "$root") == 755:0:0 ]] || fail "Arch image root is not protected"

sudo rm -f -- "$root/etc/resolv.conf"
sudo install -m644 /etc/resolv.conf "$root/etc/resolv.conf"
printf 'Server = %s/$arch/$repo\n' "$mirror" | sudo tee "$root/etc/pacman.d/mirrorlist" >/dev/null
cleanup_mounts() {
    if mountpoint -q "$root"; then
        sudo umount -R "$root"
    fi
}
trap 'cleanup_mounts || true' EXIT
# Supply a real mount point for pacman's CheckSpace in the chroot.
sudo mount --bind "$root" "$root"
sudo mount --make-private "$root"
sudo mount --rbind /dev "$root/dev"
sudo mount --make-rslave "$root/dev"

# pacman-key and package hooks can spawn resident processes. End their PID
# namespace with each command so they cannot pin the package-build mounts.
archrun() {
    sudo unshare --mount --propagation private --pid --fork --kill-child -- \
        bash -euc '
            mount -t proc -o nodev,noexec,nosuid proc "$1/proc"
            exec chroot "$@"
        ' -- "$root" "$@"
}
archrun pacman-key --init
archrun pacman-key --populate archlinuxarm
upgrade_deps=()
if [[ ${MVR_UPGRADE_SMOKE:-0} == 1 ]]; then
    upgrade_deps=(curl iproute2 openbox xdotool xorg-server-xvfb)
    if [[ $arch_fault_diagnostic == 1 ]]; then upgrade_deps+=(dbus gdb); fi
fi
archrun pacman -Syu --needed --noconfirm --ignore linux-aarch64 base-devel binutils python "${upgrade_deps[@]}"
archrun useradd --create-home --shell /bin/bash builder
sudo install -d "$root/build"
sudo install -m644 "$deb" "$root/build/source.deb"
sudo install -m644 "$repo/packaging/arch/repack.py" "$root/build/repack.py"
sudo install -m644 "$repo/src-tauri/packages/linux/meow-postinst.sh" "$root/build/meow-postinst.sh"
archrun install -d -o builder -g builder /build/output
archrun runuser -u builder -- env LC_ALL=C.UTF-8 SOURCE_DATE_EPOCH="$epoch" \
    python /build/repack.py /build/source.deb "$expected" "$producer_ref" "$core" /build/output \
    --revision "$revision"

built=("$root"/build/output/meow-verge-rev-bin-*-aarch64.pkg.tar.zst)
[[ ${#built[@]} == 1 ]]
package=${built[0]##*/}
inside="/build/output/$package"
archrun pacman -Qip "$inside"
archrun pacman -U --noconfirm "$inside"
archrun pacman -Qkk meow-verge-rev-bin
helpers=(meow-verge-service meow-verge-service-install meow-verge-service-uninstall)
for binary in meow-verge-rev verge-meow "${helpers[@]}"; do
    [[ $(archrun stat -c '%a:%u:%g' "/usr/bin/$binary") == 755:0:0 ]]
    archrun readelf -lW "/usr/bin/$binary" >"$work/readelf"
    if grep -q INTERP "$work/readelf"; then
        archrun env LC_ALL=C ldd "/usr/bin/$binary" >"$work/ldd"
        cat "$work/ldd"
        if grep -Fq 'not found' "$work/ldd"; then exit 1; fi
    fi
done
archrun runuser -u builder -- /usr/bin/verge-meow --version
echo 'Verifying installed service helper digests and absence of automatic registration'
archrun sh -ec 'cd /usr/bin; sha256sum "$@"' -- "${helpers[@]}" > "$work/installed-helpers.sha256" \
    || fail "could not hash the installed helper binaries"
cmp "$work/installed-helpers.sha256" "$input/LINUX_SERVICE_SHA256SUMS" \
    || fail "installed helper bytes differ from the Debian producer receipt"
for path in /etc/systemd/system/meow-verge-service.service \
    /etc/systemd/system/multi-user.target.wants/meow-verge-service.service \
    /var/lib/meow-verge-service /run/meow-verge-service; do
    archrun sh -ec 'test ! -e "$1" && test ! -L "$1"' -- "$path" \
        || fail "package installation created an unexpected service path or could not verify it: $path"
done
cleanup_mounts || fail "could not release the disposable Arch package-build mount tree"

echo 'Checking the isolated service-rehearsal prerequisites'
# The privilege rehearsal has no route out, no host manager, and no bound
# host devices. Its synthetic core is only staged; it must never be started.
for mount in "$root" "$root/dev" "$root/proc" "$root/run"; do
    if mountpoint -q "$mount"; then fail "unexpected mount before service rehearsal: $mount"; fi
done
sudo install -Dm755 "$repo/packaging/arch/smoke-service.sh" "$root/ci-meow/smoke"
if [[ ! -e "$root/dev/null" ]]; then sudo mknod -m666 "$root/dev/null" c 1 3; fi
isolated() {
    sudo timeout --kill-after=5s 100s unshare --user --map-root-user --mount --propagation private \
        --pid --ipc --net --fork --kill-child -- \
        bash -euc '
            mount -t proc -o nodev,noexec,nosuid proc "$1/proc"
            mount -t tmpfs -o mode=755,nodev,nosuid,noexec tmpfs "$1/run"
            exec chroot "$1" /usr/bin/env -i PATH=/usr/bin HOME=/root /usr/bin/bash /ci-meow/smoke "$2"
        ' -- "$root" "$1"
}
# Mandatory when selected: package tests have their own private native GUI
# and never use a manager socket, host services, or a pre-approved new core.
if [[ ${MVR_UPGRADE_SMOKE:-0} == 1 ]]; then
    for file in smoke-meow-package-upgrade.sh smoke-meow-native-gui.py; do
        sudo install -m755 "$repo/scripts/$file" "$root/ci-meow/$file"
    done
    sudo install -m644 "$repo/vendor/meow-verge-service-ipc/resources/systemd_service_unit.tmpl" \
        "$root/ci-meow/systemd_service_unit.tmpl"
    upgrade_namespace() {
    sudo timeout --kill-after=8s 150s unshare --mount --propagation private \
        --pid --ipc --net --fork --kill-child -- \
        bash -euc '
            [[ $$ == 1 && $(readlink /proc/self/ns/mnt) != "$3" && $(readlink /proc/self/ns/net) != "$4" ]]
            [[ $(findmnt -rn --first-only --mountpoint / -o PROPAGATION) == private ]]
            [[ -d $1 && $1 != / && $(realpath -- "$1") == "$1" && ! -L $1 ]]
            ! mountpoint -q -- "$1"
            # The build mounts were removed above. Recreate a root mount in
            # this private namespace so pacman CheckSpace can identify /.
            mount --bind "$1" "$1"
            root_type=$(findmnt -rn --first-only --mountpoint "$1" -o FSTYPE)
            [[ -n $root_type ]]
            mount -t proc -o nodev,noexec,nosuid proc "$1/proc"
            mount -t tmpfs -o mode=755,nodev,nosuid tmpfs "$1/run"
            mount -t tmpfs -o mode=1777,nodev,nosuid tmpfs "$1/tmp"
            if [[ $5 == 1 ]]; then
                # Compare a conventional minimal desktop /dev, but never
                # bind any host device tree into the test chroot.
                [[ -d $1/dev && ! -L $1/dev ]]
                ! mountpoint -q -- "$1/dev"
                mount -t tmpfs -o mode=755,nosuid,noexec,size=8m tmpfs "$1/dev"
                mknod -m666 "$1/dev/null" c 1 3
                mknod -m666 "$1/dev/zero" c 1 5
                mknod -m666 "$1/dev/random" c 1 8
                mknod -m666 "$1/dev/urandom" c 1 9
                mkdir -m1777 "$1/dev/shm"
                mount -t tmpfs -o mode=1777,nosuid,nodev,size=128m tmpfs "$1/dev/shm"
                [[ $(findmnt -rn --first-only --mountpoint "$1/dev" -o FSTYPE,PROPAGATION) == "tmpfs private" ]]
                [[ $(findmnt -rn --first-only --mountpoint "$1/dev/shm" -o FSTYPE,PROPAGATION) == "tmpfs private" ]]
                [[ $(stat -c "%a" "$1/dev/shm") == 1777 && ! -e $1/dev/net && ! -e $1/dev/dri ]]
                printf "%s\\n" "Arch diagnostic desktop devices: private minimal pseudo-devices and shm"
            fi
            for tree in usr etc var; do
                mkdir "$1/tmp/upper-$tree" "$1/tmp/work-$tree"
                mount -t overlay overlay -o "lowerdir=$1/$tree,upperdir=$1/tmp/upper-$tree,workdir=$1/tmp/work-$tree" "$1/$tree"
                [[ $(findmnt -rn --first-only --mountpoint "$1/$tree" -o FSTYPE,PROPAGATION) == "overlay private" ]]
            done
            root_mount=$(chroot "$1" /usr/bin/env -i PATH=/usr/bin LC_ALL=C \
                /usr/bin/findmnt -rn --first-only --mountpoint / -o TARGET,FSTYPE,PROPAGATION)
            [[ $root_mount == "/ $root_type private" ]] || {
                printf "Arch upgrade fixture: unexpected root mount: %s\\n" "$root_mount" >&2
                exit 1
            }
            printf "Arch upgrade CheckSpace root: %s\\n" "$root_mount"
            : > "$1/run/mvr-upgrade-fixture"
            exec chroot "$1" /usr/bin/env -i PATH=/usr/bin HOME=/root LC_ALL=C.UTF-8 MVR_ARCH_FAULT_DIAGNOSTIC="$5" \
                /usr/bin/bash /ci-meow/smoke-meow-package-upgrade.sh arch "$2" "$4" /ci-meow/systemd_service_unit.tmpl
        ' -- "$root" "$inside" "$(readlink /proc/self/ns/mnt)" "$(readlink /proc/self/ns/net)" "$1"
    }
    if [[ $arch_fault_diagnostic == 1 ]]; then
        # Reuse the same prepared root/package/runtime, not a rolling mirror
        # from an older run. Each half gets clean overlays and namespaces.
        baseline="$out/ARCH_UPGRADE_BASELINE"
        if upgrade_namespace 0 2>&1 | tee "$baseline"; then
            echo "Arch diagnostic sparse-device baseline: GUI passed"
        else
            grep -Eq '^package_upgrade=arch .* old_process_retained=yes$' "$baseline" &&
            grep -Fq 'Arch direct GUI diagnostic: exit=-11;' "$baseline" ||
                fail "baseline fell outside the known upgrade-success/GUI-crash condition"
            echo "Arch diagnostic sparse-device baseline: known GUI SIGSEGV"
        fi
    fi
    upgrade_namespace "$arch_fault_diagnostic" | tee "$out/ARCH_UPGRADE_RECEIPT"
fi
if isolated --check-isolation; then
    echo 'Running the isolated, opt-in service lifecycle rehearsal'
    isolated --exercise || fail "isolated service lifecycle rehearsal failed"
    printf '%s\n' 'passed: isolated chroot + recorded service manager; not systemd or TUN' > "$out/LINUX_SERVICE_LIFECYCLE"
else
    echo '::warning::CI runner could not establish the private service-test namespace; installer not invoked'
    printf '%s\n' 'not run: private namespace unavailable; installer not invoked' > "$out/LINUX_SERVICE_LIFECYCLE"
fi
cp -- "$input/LINUX_SERVICE_SHA256SUMS" "$out/"

sudo install -m644 -o "$(id -u)" -g "$(id -g)" "${built[0]}" "$out/$package"
printf 'app_commit=%s\nmeow_commit=%s\nservice_source_tree=%s\ndeb_sha256=%s\narch_rootfs_sha256=%s\n' \
    "$producer_ref" "$core" "$service_source" "$expected" "$image_sha" >"$out/BUILD-INFO.txt"
if [[ $producer_ref != "$GITHUB_SHA" ]]; then
    printf 'diagnostic_recipe_commit=%s\n' "$GITHUB_SHA" >> "$out/BUILD-INFO.txt"
fi
(cd "$out" && sha256sum "$package" >SHA256SUMS)
