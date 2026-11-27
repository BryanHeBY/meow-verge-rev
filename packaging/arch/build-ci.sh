#!/usr/bin/env bash
# Repackage the tested ARM64 Debian payload with native Arch makepkg.
set -euo pipefail

: "${RUNNER_TEMP:?}" "${GITHUB_SHA:?}" "${GITHUB_RUN_NUMBER:?}" "${GITHUB_RUN_ATTEMPT:?}"
[[ $(uname -m) == aarch64 ]]
repo=$(git rev-parse --show-toplevel)
[[ $(git -C "$repo" rev-parse HEAD) == "$GITHUB_SHA" ]]
input=$(realpath -- "${1:?expected Actions artifact directory}")
core=$(git -C "$repo" rev-parse "$GITHUB_SHA:vendor/meow-rs")
[[ $(cat "$input/APP_COMMIT") == "$GITHUB_SHA" ]]
[[ $(cat "$input/MEOW_COMMIT") == "$core" ]]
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

sudo rm -f -- "$root/etc/resolv.conf"
sudo install -m644 /etc/resolv.conf "$root/etc/resolv.conf"
printf 'Server = %s/$arch/$repo\n' "$mirror" | sudo tee "$root/etc/pacman.d/mirrorlist" >/dev/null
cleanup_mounts() {
    sudo umount "$root/proc" 2>/dev/null || true
    sudo umount -R "$root/dev" 2>/dev/null || true
    sudo umount "$root" 2>/dev/null || true
}
trap cleanup_mounts EXIT
# Supply a real mount point for pacman's CheckSpace in the chroot.
sudo mount --bind "$root" "$root"
sudo mount --rbind /dev "$root/dev"
sudo mount --make-rslave "$root/dev"
sudo mount -t proc proc "$root/proc"

archrun() { sudo chroot "$root" "$@"; }
archrun pacman-key --init
archrun pacman-key --populate archlinuxarm
archrun pacman -Syu --needed --noconfirm --ignore linux-aarch64 base-devel binutils python
archrun useradd --create-home --shell /bin/bash builder
sudo install -d "$root/build"
sudo install -m644 "$deb" "$root/build/source.deb"
sudo install -m644 "$repo/packaging/arch/repack.py" "$root/build/repack.py"
archrun install -d -o builder -g builder /build/output
archrun runuser -u builder -- env LC_ALL=C.UTF-8 SOURCE_DATE_EPOCH="$epoch" \
    python /build/repack.py /build/source.deb "$expected" "$GITHUB_SHA" "$core" /build/output \
    --revision "$revision"

built=("$root"/build/output/meow-verge-rev-bin-*-aarch64.pkg.tar.zst)
[[ ${#built[@]} == 1 ]]
package=${built[0]##*/}
inside="/build/output/$package"
archrun pacman -Qip "$inside"
archrun pacman -U --noconfirm "$inside"
archrun pacman -Qkk meow-verge-rev-bin
for binary in meow-verge-rev verge-meow; do
    archrun env LC_ALL=C ldd "/usr/bin/$binary" >"$work/ldd"
    cat "$work/ldd"
    if grep -Fq 'not found' "$work/ldd"; then exit 1; fi
done
archrun runuser -u builder -- /usr/bin/verge-meow --version
sudo install -m644 -o "$(id -u)" -g "$(id -g)" "${built[0]}" "$out/$package"
printf 'app_commit=%s\nmeow_commit=%s\ndeb_sha256=%s\narch_rootfs_sha256=%s\n' \
    "$GITHUB_SHA" "$core" "$expected" "$image_sha" >"$out/BUILD-INFO.txt"
(cd "$out" && sha256sum "$package" >SHA256SUMS)
