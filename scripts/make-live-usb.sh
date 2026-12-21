#!/bin/bash
# Build a *live-boot* USB-stick image for the Shadow Ghost: a stick that boots
# our built image straight off USB through the on-device U-Boot, without touching
# the eMMC. This is the path (usb start; sysboot usb 0:1 any
# ${scriptaddr} /extlinux/extlinux.conf), driven by hand from the U-Boot serial
# prompt. It is NOT the deploy/updater stick.
#
# The stick is a GPT disk with these partitions:
#   1  "sgboot"    FAT16  /extlinux/extlinux.conf, /Image, /shadow-ghost.dtb, /uInitrd
#   2  "sgrootfs"  raw    the image's squashfs root filesystem
#   3  "data"      ext4   only with --arm: the installed system's session hook (see below)
#   last "sgdata"  ext4   empty; mounted on /var/lib, the image's persistent
# state
#
# The kernel command line names the sgdata partition by its fixed PARTUUID
# (systemd.mount-extra=PARTUUID=...:/var/lib:ext4:data=ordered,...), so the
# image uses the data partition of the stick it booted from, even on a box
# whose eMMC has one too. Writing the stick again resets that state.
#
# Our kernel has usb-storage as a module, so the root cannot be
# mounted from USB with no initramfs. The uInitrd (built here from the
# shadow-ghost-live-initramfs image) loads usb-storage, then the
# initramfs-framework rootfs module mounts root=PARTLABEL=sgrootfs. The on-device
# U-Boot rejects a raw cpio initrd but accepts a legacy uInitrd, which is
# why the initramfs is wrapped with mkimage.
#
# No root is needed: FAT is built with mtools, the GPT is written on a regular
# file with sfdisk, and the partitions are dd'd in by byte offset. The output
# is a plain disk image plus its .sha256; scripts/write-usb.sh writes it to a
# real stick (that step is a device write and is run by the user).
#
# Re-running with the same inputs yields a byte-identical image (fixed UUIDs,
# fixed FAT volume id, SOURCE_DATE_EPOCH from the rootfs mtime).
#
# Usage:
#   scripts/make-live-usb.sh \
#       --image    <uncompressed arm64 Image> \
#       --dtb      <rk3399-shadow-ghost.dtb> \
#       --initramfs <shadow-ghost-live-initramfs...cpio.gz> \
#       --rootfs   <core-image-minimal...squashfs> \
#       --out      <live-usb.img> \
#       [--boot-mib <N>]        # FAT partition size, default: auto
#       [--data-mib <N>]        # sgdata partition size, default: 256
#       [--arm]                 # also add a GPT "data" partition carrying
#                               # shadow-session-hook, so the pre-installed
#                               # system arms the U-Boot env at boot and
#                               # reboots
#       [--hook <file>]         # hook script for --arm (default:
#                               # <scriptdir>/shadow-session-hook)
#
# All inputs are read-only; only --out and <out>.sha256 are written.
set -euo pipefail

# mkfs.vfat and sfdisk live in /usr/sbin, which a non-root login shell often
# drops from PATH; add it so the tool check below finds them.
export PATH="/usr/sbin:/sbin:$PATH"

die() { echo "make-live-usb: $*" >&2; exit 1; }

image= dtb= initramfs= rootfs= out= boot_mib= sgdata_mib=256 arm=0 hook=
scriptdir=$(cd "$(dirname "$0")" && pwd -P)
while [ $# -gt 0 ]; do
    case "$1" in
        --image)     image=$2; shift 2 ;;
        --dtb)       dtb=$2; shift 2 ;;
        --initramfs) initramfs=$2; shift 2 ;;
        --rootfs)    rootfs=$2; shift 2 ;;
        --out)       out=$2; shift 2 ;;
        --boot-mib)  boot_mib=$2; shift 2 ;;
        --data-mib)  sgdata_mib=$2; shift 2 ;;
        --arm)       arm=1; shift ;;
        --hook)      hook=$2; shift 2 ;;
        *) die "unknown argument: $1" ;;
    esac
done
hook=${hook:-$scriptdir/shadow-session-hook}

[ -n "$image" ]     || die "--image is required"
[ -n "$dtb" ]       || die "--dtb is required"
[ -n "$initramfs" ] || die "--initramfs is required"
[ -n "$rootfs" ]    || die "--rootfs is required"
[ -n "$out" ]       || die "--out is required"
for f in "$image" "$dtb" "$initramfs" "$rootfs"; do
    [ -f "$f" ] || die "input not found: $f"
done
tools="mkfs.vfat mcopy sfdisk dd sha256sum python3 mkfs.ext4"
if [ "$arm" = 1 ]; then
    [ -f "$hook" ] || die "hook script not found: $hook"
fi
for t in $tools; do
    command -v "$t" >/dev/null || die "missing tool: $t"
done

# Deterministic timestamps and ids.
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(stat -L -c %Y "$rootfs")}
export SOURCE_DATE_EPOCH
DISK_GUID="534C4756-0000-4000-8000-000000000001"   # "SGLV"...
BOOT_GUID="534C4756-0000-4000-8000-000000000002"
ROOT_GUID="534C4756-0000-4000-8000-000000000003"
DATA_GUID="534C4756-0000-4000-8000-000000000004"
DATA_FS_UUID="534c4756-0000-4000-8000-000000000005" # ext4 fs UUID (fixed)
DATA_HASH_SEED="534c4756-0000-4000-8000-000000000006"
SGDATA_GUID="534C4756-0000-4000-8000-000000000007"
SGDATA_FS_UUID="534c4756-0000-4000-8000-000000000008"
SGDATA_HASH_SEED="534c4756-0000-4000-8000-000000000009"
# ext4 with ordered data (data=ordered): metadata is journalled, so the
# file system never corrupts on the box's frequent unclean power-off, and
# apps save through a temp file renamed in place, which stays atomic
# (data=journal would halve write throughput and double flash writes).
# nofail: without the partition, /var/lib falls
# back to RAM (shadow-ghost-persistence).
SGDATA_MOUNT="systemd.mount-extra=PARTUUID=${SGDATA_GUID,,}:/var/lib:ext4:data=ordered,noatime,nosuid,nodev,noexec,nofail,x-systemd.device-timeout=10s"
FAT_VOLID="534C4756"                               # mkfs.vfat -i (hex)
SECTOR=512
ALIGN=2048                                          # 1 MiB
DATA_MIB=16                                          # the data/hook partition

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT

echo "make-live-usb: inputs"
echo "  Image     : $image ($(stat -L -c %s "$image") bytes)"
echo "  DTB       : $dtb ($(stat -L -c %s "$dtb") bytes)"
echo "  initramfs : $initramfs ($(stat -L -c %s "$initramfs") bytes)"
echo "  rootfs    : $rootfs ($(stat -L -c %s "$rootfs") bytes)"
echo "  output    : $out"

# ---- 1. Wrap the initramfs as a legacy U-Boot ramdisk (uInitrd) ----
# The on-device U-Boot (2017.09, no CONFIG_SUPPORT_RAW_INITRD) rejects a raw cpio
# initrd but accepts a legacy uImage ramdisk. The legacy
# format is a fixed 64-byte big-endian header (struct image_header) followed by
# the payload, with the same zlib CRC-32 mkimage uses -- so we build it here
# directly and carry no dependency on u-boot-tools.
uinitrd="$workdir/uInitrd"
python3 -I - "$initramfs" "$uinitrd" "$SOURCE_DATE_EPOCH" <<'PY'
import sys, struct, zlib
src, dst, epoch = sys.argv[1], sys.argv[2], int(sys.argv[3])
data = open(src, 'rb').read()
name = b'shadow-ghost-live'[:32].ljust(32, b'\0')
# magic,hcrc,time,size,load,ep,dcrc, os,arch,type,comp, name[32]  (big-endian)
IH_MAGIC = 0x27051956
IH_OS_LINUX, IH_ARCH_ARM64, IH_TYPE_RAMDISK, IH_COMP_GZIP = 5, 22, 3, 1
dcrc = zlib.crc32(data) & 0xffffffff
def header(hcrc):
    return struct.pack('>7I4B32s', IH_MAGIC, hcrc, epoch, len(data),
                       0, 0, dcrc, IH_OS_LINUX, IH_ARCH_ARM64,
                       IH_TYPE_RAMDISK, IH_COMP_GZIP, name)
hcrc = zlib.crc32(header(0)) & 0xffffffff
open(dst, 'wb').write(header(hcrc) + data)
PY
echo "make-live-usb: wrapped uInitrd ($(stat -L -c %s "$uinitrd") bytes, legacy arm64 ramdisk)"

# ---- 2. extlinux.conf ----
mkdir -p "$workdir/extlinux"
cat > "$workdir/extlinux/extlinux.conf" <<CONF
# Live boot of the Shadow Ghost image from this USB stick, through the on-device
# U-Boot. Boot it by hand from the U-Boot serial prompt (ttyS2, 1500000 baud):
#     => usb start
#     => sysboot usb 0:1 any \${scriptaddr} /extlinux/extlinux.conf
# Root is the squashfs on partition 2 (PARTLABEL sgrootfs); the uInitrd loads
# usb-storage so the stick is reachable before root is mounted. /var/lib is
# the ext4 sgdata partition of this stick.
DEFAULT sg-live
PROMPT 0
TIMEOUT 10
LABEL sg-live
    KERNEL /Image
    FDT /shadow-ghost.dtb
    INITRD /uInitrd
    APPEND root=PARTLABEL=sgrootfs rootfstype=squashfs ro roottimeout=30 console=ttyS2,1500000 $SGDATA_MOUNT
CONF

# ---- 3. size the partitions ----
mib() { echo $(( ( $1 + 1048575 ) / 1048576 )); }   # bytes -> MiB, rounded up
if [ -z "$boot_mib" ]; then
    need=$(( $(stat -L -c %s "$image") + $(stat -L -c %s "$dtb") + $(stat -L -c %s "$uinitrd") ))
    boot_mib=$(( $(mib "$need") + 8 ))              # +8 MiB FAT overhead/margin
    [ "$boot_mib" -ge 64 ] || boot_mib=64
fi
root_bytes=$(stat -L -c %s "$rootfs")
root_mib=$(mib "$root_bytes")

p1_start=$ALIGN
p1_sectors=$(( boot_mib * 1024 * 1024 / SECTOR ))
p2_start=$(( p1_start + p1_sectors ))               # already MiB-aligned
p2_sectors=$(( root_mib * 1024 * 1024 / SECTOR ))
end=$(( p2_start + p2_sectors ))                    # first free sector
layout="p1 sgboot ${boot_mib} MiB @ ${p1_start}; p2 sgrootfs ${root_mib} MiB @ ${p2_start}"
if [ "$arm" = 1 ]; then
    p3_start=$end
    p3_sectors=$(( DATA_MIB * 1024 * 1024 / SECTOR ))
    end=$(( p3_start + p3_sectors ))
    layout="$layout; p3 data ${DATA_MIB} MiB @ ${p3_start}"
fi
sgdata_start=$end
sgdata_sectors=$(( sgdata_mib * 1024 * 1024 / SECTOR ))
end=$(( sgdata_start + sgdata_sectors ))
layout="$layout; sgdata ${sgdata_mib} MiB @ ${sgdata_start}"
total_sectors=$(( end + ALIGN ))                    # + backup-GPT margin

echo "make-live-usb: layout  $layout"

# ---- 4. build the FAT boot partition ----
fat="$workdir/sgboot.fat"
mkfs.vfat -F 16 -S $SECTOR -i "$FAT_VOLID" -n SGBOOT -C "$fat" $(( p1_sectors / 2 )) >/dev/null
mcopy -i "$fat" "$image"    ::/Image
mcopy -i "$fat" "$dtb"      ::/shadow-ghost.dtb
mcopy -i "$fat" "$uinitrd"  ::/uInitrd
mmd   -i "$fat" ::/extlinux
mcopy -i "$fat" "$workdir/extlinux/extlinux.conf" ::/extlinux/extlinux.conf
echo "make-live-usb: FAT contents:"; mdir -i "$fat" -/ ::/ | sed 's/^/    /'

# ---- 4b. build the ext4 "data" partition carrying the arming hook ----
# Only with --arm. The installed system's root session hook runs
# /shadow-session-hook from a partition named literally "data" and mounts it
# read-only. mkfs.ext4 -d populates it with no root. The feature set
# is trimmed so the installed system's Linux 4.4 can mount it (at least orphan_file
# must be off). Fixed UUID + hash_seed + SOURCE_DATE_EPOCH keep it reproducible.
if [ "$arm" = 1 ]; then
    datadir="$workdir/data"
    mkdir -p "$datadir"
    install -m 0755 "$hook" "$datadir/shadow-session-hook"
    data="$workdir/data.ext4"
    truncate -s $(( p3_sectors * SECTOR )) "$data"
    mkfs.ext4 -F -q -L data -U "$DATA_FS_UUID" \
        -O ^orphan_file,^metadata_csum_seed \
        -E "hash_seed=$DATA_HASH_SEED" \
        -d "$datadir" "$data" >/dev/null
    echo "make-live-usb: data partition features:"; { dumpe2fs -h "$data" 2>/dev/null | sed -n 's/^Filesystem features:/    features:/p'; } || true
fi

# ---- 4c. build the empty ext4 "sgdata" partition ----
# Mounted on /var/lib by our image, never by the installed system, so the full ext4 feature
# set of our kernel is fine. Fixed UUID + hash_seed + SOURCE_DATE_EPOCH keep
# it reproducible.
sgdata="$workdir/sgdata.ext4"
truncate -s $(( sgdata_sectors * SECTOR )) "$sgdata"
mkfs.ext4 -F -q -L sgdata -U "$SGDATA_FS_UUID" \
    -E "hash_seed=$SGDATA_HASH_SEED" "$sgdata" >/dev/null
echo "make-live-usb: sgdata partition features:"; { dumpe2fs -h "$sgdata" 2>/dev/null | sed -n 's/^Filesystem features:/    features:/p'; } || true

# ---- 5. assemble the GPT disk image ----
# sfdisk (util-linux) writes the GPT on a plain file, no root. GPT partition
# names give us root=PARTLABEL=sgrootfs. Partition 1 carries the
# LegacyBIOSBootable attribute, as the slot-A boot partition does;
# harmless to U-Boot either way. Type U = EFI System, L = Linux filesystem.
parts="start=$p1_start, size=$p1_sectors, type=U, uuid=$BOOT_GUID, name=\"sgboot\", attrs=\"LegacyBIOSBootable\"
start=$p2_start, size=$p2_sectors, type=L, uuid=$ROOT_GUID, name=\"sgrootfs\""
if [ "$arm" = 1 ]; then
    parts="$parts
start=$p3_start, size=$p3_sectors, type=L, uuid=$DATA_GUID, name=\"data\""
fi
parts="$parts
start=$sgdata_start, size=$sgdata_sectors, type=L, uuid=$SGDATA_GUID, name=\"sgdata\""
: > "$out"
truncate -s $(( total_sectors * SECTOR )) "$out"
printf 'label: gpt\nlabel-id: %s\nunit: sectors\n%s\n' "$DISK_GUID" "$parts" \
    | sfdisk --quiet --no-tell-kernel "$out"

dd if="$fat"    of="$out" bs=$SECTOR seek=$p1_start conv=notrunc,fsync status=none
dd if="$rootfs" of="$out" bs=$SECTOR seek=$p2_start conv=notrunc,fsync status=none
if [ "$arm" = 1 ]; then
    dd if="$data" of="$out" bs=$SECTOR seek=$p3_start conv=notrunc,fsync status=none
fi
dd if="$sgdata" of="$out" bs=$SECTOR seek=$sgdata_start conv=notrunc,fsync status=none

# ---- 6. checksum ----
( cd "$(dirname "$out")" && sha256sum "$(basename "$out")" > "$(basename "$out").sha256" )

echo "make-live-usb: done"
echo "  image : $out ($(stat -L -c %s "$out") bytes)"
echo "  sha256: $(cut -d' ' -f1 "$out.sha256")"
echo "  final GPT:"; sfdisk -l "$out" | sed 's/^/    /'
