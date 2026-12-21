#!/bin/bash
set -euo pipefail

export PATH="/usr/sbin:/sbin:$PATH"
export LC_ALL=C
die() { echo "make-armbian-payload: $*" >&2; exit 1; }
[[ $# == 5 ]] || die "usage: $0 ARMBIAN_IMG BRANCH COMMIT VERSION OUTPUT_DIR"
image=$1 branch=$2 commit=$3 version=$4 output=$5
[[ -f "$image" ]] || die "missing Armbian image: $image"
[[ "$commit" =~ ^[0-9a-f]{7,40}$ ]] || die "invalid Git revision"
for value in "$branch" "$version"; do
    [[ "$value" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || die "invalid branch or version: $value"
done
epoch=${SOURCE_DATE_EPOCH:-$(stat -Lc %Y -- "$image")}
[[ "$epoch" =~ ^[0-9]+$ ]] || die "invalid build timestamp"
printf 'make-armbian-payload: %s (%s %s) -> %s\n' "$image" "$branch" "$commit" "$output"

repo=$(cd "$(dirname "$(realpath "$0")")/.." && pwd -P)
work=$(mktemp -d -- "$(dirname "$output")/.sg-armbian.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir -- "$work/payload"
rootfs=$work/payload/rootfs.ext4
geometry=$(sfdisk --json "$image" | python3 -c '
import json, sys
table = json.load(sys.stdin)["partitiontable"]
parts = table["partitions"]
if table["unit"] != "sectors" or table["sectorsize"] != 512 or len(parts) != 1:
    sys.exit("expected one partition on a 512-byte-sector Armbian image")
part, = parts
if part["type"].lower() not in ("83", "0fc63daf-8483-4772-8e79-3d69d8477de4"):
    sys.exit("expected a Linux root partition")
if part["start"] <= 0 or part["size"] <= 0:
    sys.exit("invalid root partition geometry")
print(part["start"] * 512, part["size"] * 512)
')
read -r offset size <<< "$geometry"
(( offset + size <= $(stat -Lc %s -- "$image") )) || die "truncated Armbian image"
dd if="$image" of="$rootfs" bs=4M iflag=skip_bytes,count_bytes skip="$offset" count="$size" \
    conv=sparse status=none
[[ $(blkid -p -s TYPE -o value "$rootfs") == ext4 ]] || die "expected ext4 in the root partition"
uuid=$(blkid -p -s UUID -o value "$rootfs")
e2fsck -fn "$rootfs"
features=$(dumpe2fs -h "$rootfs" 2>/dev/null | sed -n 's/^Filesystem features:[[:space:]]*//p')
[[ -n "$features" ]] || die "cannot read ext4 features"
for feature in $features; do
    case "$feature" in
        inline_data|encrypt|casefold) die "on-device U-Boot cannot read ext4 with $feature" ;;
    esac
done
python3 - "$rootfs" "$work" "$uuid" "$repo/src/single-extlinux.env" \
    "$work/payload/u-boot-env-single-extlinux.bin" <<'PY'
import posixpath
import re
import struct
import subprocess
import sys
import zlib
from pathlib import Path

rootfs, work, uuid, env, output = sys.argv[1:]
work = Path(work)

def debugfs(command):
    result = subprocess.run(["debugfs", "-R", command, rootfs], check=True,
                            capture_output=True, text=True)
    if len(result.stderr.splitlines()) > 1:
        sys.exit(result.stderr)
    return result.stdout

def extract(path, destination):
    for _ in range(40):
        if not path.startswith("/boot/") or not re.fullmatch(r"[A-Za-z0-9/._+@-]+", path):
            sys.exit(f"invalid /boot path: {path}")
        current = ""
        for component in path.split("/")[1:]:
            current += "/" + component
            info = debugfs(f"stat {current}")
            link = re.search(r'^Fast link dest: "(.*)"$', info, re.M)
            if link:
                target = posixpath.join(posixpath.dirname(current), link[1])
                path = posixpath.normpath(target + path[len(current):])
                break
        else:
            if "Type: regular" not in info:
                sys.exit(f"expected a regular boot file: {path}")
            debugfs(f'dump {path} "{destination}"')
            return
    sys.exit("too many symbolic links under /boot")

extract("/boot/extlinux/extlinux.conf", work / "extlinux.conf")
fields = {}
for line in (work / "extlinux.conf").read_text().splitlines():
    words = line.strip().split(maxsplit=1)
    if len(words) != 2:
        continue
    key, value = words
    key = key.lower()
    if key in ("linux", "kernel", "initrd", "fdt", "append"):
        key = "kernel" if key == "linux" else key
        if key in fields:
            sys.exit(f"extlinux.conf has more than one {key} entry")
        fields[key] = value

def boot_file(field):
    value = fields.get(field, "")
    path = work / field
    extract(value, path)
    return path

append = fields.get("append", "")
if f"root=UUID={uuid}" not in append.split() or len(append.encode()) > 1024:
    sys.exit("extlinux.conf must name the ext4 UUID within the U-Boot APPEND limit")
if not {"console=ttyS2,1500000", "console=ttyS2,1500000n8"}.intersection(append.split()):
    sys.exit("extlinux.conf is missing the Shadow Ghost serial console")

kernel = boot_file("kernel")
with kernel.open("rb") as stream:
    header = stream.read(64)
if len(header) != 64 or header[56:60] != b"ARM\x64":
    sys.exit("expected an uncompressed arm64 kernel")
size, = struct.unpack_from("<Q", header, 16)
if not kernel.stat().st_size <= size <= 0x08400000 - 0x02080000:
    sys.exit("the kernel does not fit below OP-TEE")

initrd = boot_file("initrd")
with initrd.open("rb") as stream:
    header = stream.read(64)
if (len(header) != 64 or header[:4] != b"\x27\x05\x19\x56" or header[29:31] != b"\x16\x03"
    or struct.unpack_from(">I", header, 12)[0] + 64 != initrd.stat().st_size):
    sys.exit("expected a legacy arm64 U-Boot ramdisk")

dtb = boot_file("fdt")
with dtb.open("rb") as stream:
    if (posixpath.basename(fields["fdt"]) != "rk3399-shadow-ghost.dtb"
        or stream.read(4) != b"\xd0\x0d\xfe\xed"
        or dtb.stat().st_size >= 0x02080000 - 0x01f00000):
        sys.exit("expected a Shadow Ghost DTB that fits the load window")

data = b"\0".join(Path(env).read_bytes().splitlines()) + b"\0\0"
if len(data) > 32768 - 4:
    sys.exit("single-extlinux environment exceeds the U-Boot environment region")
data = data.ljust(32768 - 4, b"\xff")
Path(output).write_bytes(struct.pack("<I", zlib.crc32(data)) + data)
PY

digest() { sha256sum < "$1" | cut -d ' ' -f 1; }
cat > "$work/payload/manifest" <<EOF_MANIFEST
format=1
mode=single-full
profile=armbian
target=full-disk
final_env=single-extlinux
build_system=armbian
branch=$branch
commit=$commit
date=$(date -u -d "@$epoch" +%F)
version=$version
min_emmc_sectors=15269888
part.3=32768,end,0FC63DAF-8483-4772-8E79-3D69D8477DE4,534C4756-0000-4000-8001-000000000003,rootfs,
image.3=rootfs.ext4,$size,$(digest "$rootfs")
environment=u-boot-env-single-extlinux.bin,32768,$(digest "$work/payload/u-boot-env-single-extlinux.bin")
EOF_MANIFEST
touch -d "@$epoch" "$work/payload/"*
if [[ -e "$output" || -L "$output" ]]; then
    [[ -d "$output" && ! -L "$output" ]] && diff -qr -- "$work/payload" "$output" ||
        die "the output already exists with different contents: $output"
else
    mv -T -- "$work/payload" "$output"
fi
printf 'make-armbian-payload: %s bytes, ext4 UUID %s\n' "$size" "$uuid"
