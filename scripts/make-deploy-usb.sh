#!/bin/bash
# Assemble an unprivileged Shadow Ghost deploy stick.
set -euo pipefail

export PATH="/usr/sbin:/sbin:$PATH"
export LC_ALL=C
installer=$(cd "$(dirname "$(realpath "$0")")/.." && pwd -P)
die() { echo "make-stick: $*" >&2; exit 1; }
usage() {
    echo "Usage: $0 [-n] --image UPDATER --dtb DTB --payload DIR --out FILE"
    echo "       $0 [-n] --deploy-dir DIR --rootfs FILE --commit REV --version VERSION --out FILE"
}

kernel= dtb= payload= deploy_dir= rootfs= commit= version= out= mode=deploy
while [ $# -gt 0 ]; do
    case "$1" in
        -h|--help) usage; exit 0 ;;
        -n) mode=dry-run; shift; continue ;;
    esac
    [ $# -ge 2 ] || die "missing value for $1"
    case "$1" in
        --image) kernel=$2 ;;
        --dtb) dtb=$2 ;;
        --payload) payload=$2 ;;
        --deploy-dir) deploy_dir=$2 ;;
        --rootfs) rootfs=$2 ;;
        --commit) commit=$2 ;;
        --version) version=$2 ;;
        --out) out=$2 ;;
        *) die "unknown argument $1" ;;
    esac
    shift 2
done
[ -n "$out" ] || { usage >&2; exit 1; }
test -d "$(dirname "$out")" || die "output directory does not exist"
[ ! -e "$out" ] || [ -f "$out" ] || die "output must be a regular file"
for tool in mkfs.vfat mcopy mkfs.ext4 dumpe2fs debugfs sfdisk dd sha256sum python3; do
    command -v "$tool" >/dev/null || die "missing $tool"
done

work=$(mktemp -d -- "$(dirname "$out")/.sg-deploy.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
if [ -n "$deploy_dir" ]; then
    [ -z "$kernel$dtb$payload" ] && [ -n "$rootfs" ] || die "choose one input form"
    kernel=$deploy_dir/Image-initramfs-shadow-ghost.bin
    dtb=$deploy_dir/rk3399-shadow-ghost.dtb
    payload=$work/legacy-payload
    "$installer/usb/make-payload.sh" "$installer/examples/manifest" \
        "$deploy_dir/shadow-ghost-bootfs-shadow-ghost.vfat" "$rootfs" \
        "$deploy_dir/u-boot-env-shadow-ab.bin" "$commit" "$version" "$payload"
else
    [ -z "$rootfs$commit$version" ] && [ -n "$kernel" ] && [ -n "$dtb" ] && [ -n "$payload" ] \
        || { usage >&2; exit 1; }
fi
for file in "$kernel" "$dtb" "$payload/manifest"; do
    [ -f "$file" ] || die "missing input: $file"
done
printf 'make-stick: mode %s\n  kernel %s\n  DTB %s\n  payload %s\n  output %s\n' \
    "$mode" "$kernel" "$dtb" "$payload" "$out"

python3 - "$kernel" "$dtb" <<'PY'
import os
import struct
import sys
kernel, dtb = sys.argv[1:]
with open(kernel, "rb") as stream:
    header = stream.read(64)
size, = struct.unpack_from("<Q", header, 16)
if header[56:60] != b"ARM\x64" or not 0 < size <= 0x08400000 - 0x02080000:
    raise SystemExit("updater must be a raw arm64 Image that fits below OP-TEE")
if not os.path.getsize(kernel) <= size:
    raise SystemExit("arm64 image is larger than its in-memory size")
with open(dtb, "rb") as stream:
    if stream.read(4) != b"\xd0\x0d\xfe\xed" or os.path.getsize(dtb) >= 0x02080000 - 0x01f00000:
        raise SystemExit("invalid or oversized updater DTB")
print(f"make-stick: updater uses {size} bytes of the on-device U-Boot load window")
PY

SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(stat -L -c %Y -- "$payload/manifest")}
[[ "$SOURCE_DATE_EPOCH" =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH must be a timestamp"
export SOURCE_DATE_EPOCH
export E2FSPROGS_FAKE_TIME="$SOURCE_DATE_EPOCH"
export TZ=UTC

mkdir -p "$work/data/extlinux" "$work/updater/extlinux" "$work/payload"

if [ "$mode" = deploy ]; then
    install -m 0755 "$installer/usb/arm-deploy" "$work/data/shadow-session-hook"
    touch "$work/updater/shadow-ghost-deploy"
else
    touch "$work/updater/shadow-ghost-dry-run"
fi
cat > "$work/updater/extlinux/extlinux.conf" <<EOF_CONFIG
DEFAULT installer
LABEL installer
    LINUX /Image
    FDT /shadow-ghost.dtb
    APPEND console=ttyS2,1500000n8 console=tty0 rdinit=/init sg_installer=$mode
EOF_CONFIG
cp -- "$kernel" "$work/updater/Image"
cp -- "$dtb" "$work/updater/shadow-ghost.dtb"

bytes() { stat -L -c %s -- "$1"; }
digest() { sha256sum < "$1" | cut -d ' ' -f 1; }
# Stage the flat payload in filename order without changing its contents.
payload_bytes=0
shopt -s dotglob nullglob
for input in "$payload/"*; do
    [ -f "$input" ] && [ ! -L "$input" ] || die "payload must contain regular files: $input"
    cp -- "$input" "$work/payload/"
    payload_bytes=$((payload_bytes + $(bytes "$work/payload/${input##*/}")))
done
shopt -u dotglob nullglob
# FAT cannot represent dates before 1980. Preserve the normalized source times on copy.
fat_epoch=$(( SOURCE_DATE_EPOCH >= 315532800 ? SOURCE_DATE_EPOCH : 315532800 ))
find "$work/data" "$work/payload" -exec touch -d "@$SOURCE_DATE_EPOCH" {} +
find "$work/updater" -exec touch -d "@$fat_epoch" {} +

sector=512
mib=1048576
align=$((mib / sector))
boot_mib=$((($(bytes "$kernel") + $(bytes "$dtb") + mib - 1) / mib + 8))
[ "$boot_mib" -ge 64 ] || boot_mib=64
boot_size=$((boot_mib * align))
# The data partition also holds the updater boot files.
data_size=$boot_size
payload_size=$(( ((payload_bytes + mib - 1) / mib + 64) * align ))
data_start=$align
boot_start=$((data_start + data_size))
payload_start=$((boot_start + boot_size))
log_start=$((payload_start + payload_size))
log_size=$((16 * align))
disk_size=$((log_start + log_size + align))

if [ "$mode" = dry-run ]; then
    guid=8003
else
    guid=8002
fi
uuid() { printf '534C4756-0000-4000-%s-%012d' "$guid" "$1"; }

data_part=$work/data.ext4
boot_part=$work/updater.fat
payload_part=$work/payload.ext4
truncate -s "$((data_size * sector))" "$data_part"
truncate -s "$((payload_size * sector))" "$payload_part"
mkfs.ext4 -F -q -b 4096 -L data -U "$(uuid 4)" \
    -O none,has_journal,extent,filetype,flex_bg,sparse_super,large_file,dir_index,ext_attr \
    -E "hash_seed=$(uuid 6),lazy_itable_init=0,lazy_journal_init=0" -d "$work/data" "$data_part"
data_features=$(dumpe2fs -h "$data_part" 2>/dev/null | sed -n 's/^Filesystem features:[[:space:]]*//p')
[ -n "$data_features" ] || die "cannot verify data partition features"
for feature in $data_features; do
    case "$feature" in
        has_journal|extent|filetype|flex_bg|sparse_super|large_file|dir_index|ext_attr) ;;
        *) die "unexpected feature on the installed system's data partition: $feature" ;;
    esac
done
# A preboot armed by a live stick boots /extlinux/extlinux.conf of partition 1.
# Write the boot files with no holes, in extents held in the inode.
python3 - "$data_part" "$work" "$SOURCE_DATE_EPOCH" <<'PY'
import re
import subprocess
import sys
from pathlib import Path

fs, work, epoch = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]

def debugfs(command):
    return subprocess.run(["debugfs", "-R", command, str(fs)], check=True,
                          capture_output=True).stdout

def debugfs_write(*commands):
    subprocess.run(["debugfs", "-w", "-f", "/dev/stdin", str(fs)], check=True,
                   input="\n".join(commands).encode() + b"\n", capture_output=True)

block_size = int(re.search(rb"^Block size:\s*(\d+)", debugfs("stats"), re.M)[1])
dense = work / "dense"
for name in ("Image", "shadow-ghost.dtb", "extlinux/extlinux.conf"):
    data = (work / "updater" / name).read_bytes()
    # mkfs.ext4 -d and debugfs write leave a hole for each zero block. Write no zero bytes.
    dense.write_bytes(data.replace(b"\0", b"\xff"))
    path = "/" + name
    fields = [f"sif {path} {field} {value}" for field, value in
              (("mode", "0100644"), ("uid", "0"), ("gid", "0"), ("atime", "@" + epoch),
               ("ctime", "@" + epoch), ("mtime", "@" + epoch))]
    debugfs_write(f"write {dense} {path}", *fields)
    lines = debugfs(f"dump_extents -l {path}").decode().splitlines()[1:]
    expected = 0
    with fs.open("r+b") as image:
        for line in lines:
            numbers = list(map(int, re.findall(r"\d+", line)))
            if len(numbers) != 9 or numbers[0] != 0 or numbers[1] != 0 or "Uninit" in line:
                sys.exit(f"{path} needs an extent tree outside the inode: {line}")
            first, last, start, length = numbers[4], numbers[5], numbers[6], numbers[8]
            if first != expected or last - first + 1 != length:
                sys.exit(f"{path} has a hole: {line}")
            image.seek(start * block_size)
            image.write(data[first * block_size:(last + 1) * block_size])
            expected = last + 1
    if expected * block_size < len(data):
        sys.exit(f"{path} is incomplete")
    if debugfs(f"cat {path}") != data:
        sys.exit(f"{path} does not read back")
dense.unlink()
PY
mkfs.ext4 -F -q -L payload -U "$(uuid 5)" \
    -E "hash_seed=$(uuid 7),lazy_itable_init=0,lazy_journal_init=0" -d "$work/payload" "$payload_part"
mkfs.vfat --invariant -F 16 -S "$sector" -n SGUPDATER -C "$boot_part" "$((boot_size / 2))" >/dev/null
mcopy -s -m -i "$boot_part" "$work/updater/"* ::/

log_part=$work/sgusbdata.ext4
truncate -s "$((log_size * sector))" "$log_part"
mkfs.ext4 -F -q -L sgusbdata -U "$(uuid 9)" \
    -E "hash_seed=$(uuid 10),lazy_itable_init=0,lazy_journal_init=0" "$log_part"

image=$work/stick.img
truncate -s "$((disk_size * sector))" "$image"
cat > "$work/gpt" <<EOF_GPT
label: gpt
label-id: $(uuid 0)
unit: sectors

start=$data_start, size=$data_size, type=L, uuid=$(uuid 1), name="data"
start=$boot_start, size=$boot_size, type=U, uuid=$(uuid 2), name="updater"
start=$payload_start, size=$payload_size, type=L, uuid=$(uuid 3), name="payload"
start=$log_start, size=$log_size, type=L, uuid=$(uuid 8), name="sgusbdata"
EOF_GPT
sfdisk --quiet --no-tell-kernel "$image" < "$work/gpt"
dd if="$data_part" of="$image" bs="$mib" seek="$((data_start / align))" conv=notrunc,sparse status=none
dd if="$boot_part" of="$image" bs="$mib" seek="$((boot_start / align))" conv=notrunc,sparse status=none
dd if="$payload_part" of="$image" bs="$mib" seek="$((payload_start / align))" conv=notrunc,sparse status=none
dd if="$log_part" of="$image" bs="$mib" seek="$((log_start / align))" conv=notrunc,sparse,fsync status=none
sfdisk --verify "$image"

checksum=$(digest "$image")
printf '%s  %s\n' "$checksum" "$(basename "$out")" > "$work/stick.sha256"
mv -T -- "$image" "$out"
mv -T -- "$work/stick.sha256" "$out.sha256"
printf 'make-stick: %s (%s bytes)\n  SHA-256 %s\n' "$out" "$(bytes "$out")" "$checksum"
