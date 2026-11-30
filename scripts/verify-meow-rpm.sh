#!/usr/bin/env bash
# Validate the unsigned development package without installing or running it.
set -euo pipefail
export LC_ALL=C
test "$#" -eq 3
rpm_file=$1
deb_file=$2
hook=$3
test "$(dpkg-deb -f "$deb_file" Architecture)" = arm64
test "$(rpm -qp --qf '%{ARCH}' "$rpm_file")" = aarch64

scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
dpkg-deb -x "$deb_file" "$scratch/approved-deb"
rpm -qpl "$rpm_file" > "$scratch/files"
rpm -qp --qf '[%{FILENAMES}\t%{FILEMODES:perms}\n]' "$rpm_file" > "$scratch/modes"
rpm -qp --scripts "$rpm_file" > "$scratch/scripts"
rpm -qp --qf '%{POSTIN}' "$rpm_file" > "$scratch/postin"
python3 - "$hook" "$scratch/postin" <<'PY'
from pathlib import Path
import sys

expected, actual = (Path(path).read_bytes().rstrip(b"\n") for path in sys.argv[1:])
if actual != expected:
    raise SystemExit("RPM post-install script differs from the reviewed shared hook")
PY
sh -n "$scratch/postin"
grep -Fq 'postinstall scriptlet' "$scratch/scripts"

rpm2cpio "$rpm_file" | cpio --quiet --list > "$scratch/payload"
for name in meow-verge-rev verge-meow meow-verge-service \
    meow-verge-service-install meow-verge-service-uninstall; do
    absolute="/usr/bin/$name"
    grep -Fx -- "$absolute" "$scratch/files"
    grep -Fx -- "$(printf '%s\t-rwxr-xr-x' "$absolute")" "$scratch/modes"
    relative="usr/bin/$name"
    members=$(grep -Fx -e "$relative" -e "./$relative" "$scratch/payload")
    test "$(printf '%s\n' "$members" | wc -l)" -eq 1
    rpm2cpio "$rpm_file" | cpio --quiet --extract --to-stdout "$members" > "$scratch/$name"
    test -s "$scratch/$name"
    if [ "$name" = meow-verge-rev ]; then
        readelf -h "$scratch/$name" > "$scratch/gui-elf"
        grep -Eq '^[[:space:]]*Class:[[:space:]]*ELF64[[:space:]]*$' "$scratch/gui-elf"
        grep -Eq '^[[:space:]]*Data:[[:space:]]*2.s complement, little endian[[:space:]]*$' "$scratch/gui-elf"
        grep -Eq '^[[:space:]]*Machine:[[:space:]]*AArch64[[:space:]]*$' "$scratch/gui-elf"
    else
        cmp -- "$scratch/$name" "$scratch/approved-deb$absolute"
    fi
    digest=$(sha256sum -- "$scratch/$name")
    printf 'binary=%s sha256=%s\n' "$name" "${digest%% *}"
done
printf 'rpm_payload_verified=1 gui_elf=aarch64 helpers_match_deb=1 post_install_exact=1 package_installed=0\n'
