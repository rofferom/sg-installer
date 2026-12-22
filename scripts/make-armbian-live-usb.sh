#!/bin/bash
# Turn an Armbian image for the Shadow Ghost into an armed live stick.
#
# The stick is a GPT disk with these partitions:
#   1  "rootfs"  the ext4 root of the Armbian image, at its original offset
#   2  "data"    ext4, in the free space before the root: shadow-session-hook
#
# The pre-installed system runs the hook at its first session after a cold
# boot. The hook sets preboot, which boots /extlinux/extlinux.conf from
# partition 1 of the stick. The root is the last partition on the disk, so
# Armbian grows it over the rest of the stick at the first boot.
#
# The root gets its own UUID, derived from the UUID in the image. Without it,
# a box that has the same image on its eMMC could mount the eMMC root.
#
# No root is needed. The same inputs give the same image. scripts/write-usb.sh
# writes it to a stick.
set -euo pipefail

export PATH="/usr/sbin:/sbin:$PATH"
export LC_ALL=C
die() { echo "make-armbian-live-usb: $*" >&2; exit 1; }
[[ $# == 2 ]] || die "usage: $0 ARMBIAN_IMG OUT"
image=$1 out=$2
[[ -f "$image" ]] || die "missing Armbian image: $image"
[[ ! -e "$out" || -f "$out" ]] || die "output must be a regular file"
[[ ! "$image" -ef "$out" ]] || die "the output is the input image"
hook=$(dirname "$(realpath "$0")")/shadow-session-hook
[[ -f "$hook" ]] || die "missing hook script: $hook"
for tool in sfdisk python3 mkfs.ext4 e2fsck tune2fs debugfs blkid dd sha256sum; do
    command -v "$tool" >/dev/null || die "missing tool: $tool"
done
epoch=${SOURCE_DATE_EPOCH:-$(stat -Lc %Y -- "$image")}
[[ "$epoch" =~ ^[0-9]+$ ]] || die "invalid build timestamp"
export SOURCE_DATE_EPOCH=$epoch E2FSPROGS_FAKE_TIME=$epoch E2FSCK_TIME=$epoch

work=$(mktemp -d -- "$(dirname "$out")/.sg-live.XXXXXX")
trap 'rm -rf -- "$work"' EXIT

# ---- 1. Extract the root partition ----
geometry=$(sfdisk --json "$image" | python3 -c '
import json, sys
table = json.load(sys.stdin)["partitiontable"]
parts = table["partitions"]
if table["unit"] != "sectors" or table["sectorsize"] != 512 or len(parts) != 1:
    sys.exit("expected one partition on a 512-byte-sector Armbian image")
print(parts[0]["start"], parts[0]["size"])
')
read -r root_start root_sectors <<< "$geometry"
data_start=2048
data_sectors=$((root_start - data_start))
((data_sectors >= 8192)) || die "no room for the data partition before the root"
(((root_start + root_sectors) * 512 <= $(stat -Lc %s -- "$image"))) || die "truncated Armbian image"
root=$work/rootfs.ext4
dd if="$image" of="$root" bs=4M iflag=skip_bytes,count_bytes skip=$((root_start * 512)) \
    count=$((root_sectors * 512)) conv=sparse status=none
[[ $(blkid -p -s TYPE -o value "$root") == ext4 ]] || die "expected ext4 in the root partition"
# e2fsck returns 1 when it corrects the file system.
e2fsck -fp "$root" || [[ $? == 1 ]] || die "the root file system is damaged"

# ---- 2. Give the root its own UUID ----
old_uuid=$(blkid -p -s UUID -o value "$root")
new_uuid=$(python3 -c 'import sys, uuid; print(uuid.uuid5(uuid.UUID(sys.argv[1]), "sg-live"))' "$old_uuid")
tune2fs -U "$new_uuid" "$root" >/dev/null
# The UUIDs have the same length: replace them in the data blocks of the files.
python3 - "$root" "$old_uuid" "$new_uuid" <<'PY'
import re
import subprocess
import sys

root, old, new = sys.argv[1], sys.argv[2].encode(), sys.argv[3].encode()

def debugfs(command):
    return subprocess.run(["debugfs", "-R", command, root], check=True,
                          capture_output=True).stdout

block_size = int(re.search(rb"^Block size:\s*(\d+)", debugfs("stats"), re.M)[1])
# The path that preboot names, then the file that systemd mounts from.
for path in ("/extlinux/extlinux.conf", "/etc/fstab"):
    before = debugfs(f"cat {path}")
    if b"UUID=" + old not in before:
        sys.exit(f"{path} does not name the root UUID {old.decode()}")
    with open(root, "r+b") as image:
        for block in debugfs(f"blocks {path}").split():
            image.seek(int(block) * block_size)
            data = image.read(block_size)
            image.seek(int(block) * block_size)
            image.write(data.replace(old, new))
    if debugfs(f"cat {path}") != before.replace(old, new):
        sys.exit(f"cannot replace the root UUID in {path}")
PY
e2fsck -fn "$root" >/dev/null || die "the root file system does not check"

# ---- 3. Build the data partition ----
# The pre-installed system runs Linux 4.4: set only features that it mounts.
mkdir "$work/data"
install -m 0755 "$hook" "$work/data/shadow-session-hook"
touch -d "@$epoch" "$work/data/shadow-session-hook" "$work/data"
truncate -s $((data_sectors * 512)) "$work/data.ext4"
mkfs.ext4 -q -F -L data -U 534c4756-0000-4000-8004-000000000004 \
    -O none,has_journal,ext_attr,resize_inode,dir_index,filetype,extent,64bit,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum \
    -E hash_seed=534c4756-0000-4000-8004-000000000006 \
    -d "$work/data" "$work/data.ext4"

# ---- 4. Assemble the disk ----
stick=$work/stick.img
truncate -s $(((root_start + root_sectors + 2048) * 512)) "$stick"
sfdisk --quiet --no-tell-kernel "$stick" <<EOF_GPT
label: gpt
label-id: 534C4756-0000-4000-8004-000000000000
unit: sectors

1 : start=$root_start, size=$root_sectors, type=B921B045-1DF0-41C3-AF44-4C6F280D3FAE, uuid=534C4756-0000-4000-8004-000000000001, name="rootfs"
2 : start=$data_start, size=$data_sectors, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, uuid=534C4756-0000-4000-8004-000000000002, name="data"
EOF_GPT
dd if="$work/data.ext4" of="$stick" bs=1M oflag=seek_bytes seek=$((data_start * 512)) \
    conv=notrunc,sparse status=none
dd if="$root" of="$stick" bs=4M oflag=seek_bytes seek=$((root_start * 512)) \
    conv=notrunc,sparse,fsync status=none

checksum=$(sha256sum < "$stick" | cut -d ' ' -f 1)
printf '%s  %s\n' "$checksum" "$(basename "$out")" > "$work/stick.sha256"
mv -T -- "$stick" "$out"
mv -T -- "$work/stick.sha256" "$out.sha256"
printf 'make-armbian-live-usb: %s\n  root UUID %s\n  SHA-256 %s\n' "$out" "$new_uuid" "$checksum"
sfdisk -l "$out"
