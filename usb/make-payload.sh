#!/bin/bash
# Stage the Wrynose slot-A deploy payload from Yocto artifacts.
set -euo pipefail

[ "$#" -eq 7 ] || {
    echo "Usage: $0 TEMPLATE BOOT ROOTFS ENVIRONMENT COMMIT VERSION OUTPUT_DIR" >&2
    exit 1
}
template=$1 boot=$2 rootfs=$3 env_image=$4 commit=$5 version=$6 output=$7
die() { echo "make-payload: $*" >&2; exit 1; }

[[ "$commit" =~ ^[0-9a-f]{7,40}$ ]] || die "commit must be a Git revision in hexadecimal"
[[ "$version" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || die "version must be a release identifier"
for input in "$template" "$boot" "$rootfs" "$env_image"; do
    [ -f "$input" ] || die "missing input: $input"
done
epoch=${SOURCE_DATE_EPOCH:-$(stat -L -c %Y -- "$rootfs")}
[[ "$epoch" =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH must be a timestamp"

mkdir -p -- "$output"
install -m 0644 -- "$boot" "$output/boot.vfat"
install -m 0644 -- "$rootfs" "$output/rootfs.squashfs"
install -m 0644 -- "$env_image" "$output/u-boot-env-shadow-ab.bin"

bytes() { stat -c %s -- "$1"; }
digest() { sha256sum < "$1" | cut -d ' ' -f 1; }
boot_bytes=$(bytes "$output/boot.vfat")
root_bytes=$(bytes "$output/rootfs.squashfs")
[ "$boot_bytes" -ge 512 ] && [ "$boot_bytes" -le 117440512 ] || die "invalid bootfs size"
[ "$root_bytes" -ge 96 ] && [ "$root_bytes" -le 1073741824 ] || die "invalid rootfs size"
[ "$(bytes "$output/u-boot-env-shadow-ab.bin")" -eq 32768 ] || die "invalid shadow-ab environment size"

sed -e "s/^commit=.*/commit=$commit/" \
    -e "s/^date=.*/date=$(date -u -d "@$epoch" +%F)/" \
    -e "s/^version=.*/version=$version/" \
    -e "s/BOOT_BYTES/$boot_bytes/" -e "s/BOOT_SHA256/$(digest "$output/boot.vfat")/" \
    -e "s/ROOT_BYTES/$root_bytes/" -e "s/ROOT_SHA256/$(digest "$output/rootfs.squashfs")/" \
    -e "s/ENV_SHA256/$(digest "$output/u-boot-env-shadow-ab.bin")/" \
    "$template" > "$output/manifest"
touch -d "@$epoch" "$output/manifest"
echo "make-payload: $version at $output"
