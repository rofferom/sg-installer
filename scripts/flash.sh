#!/bin/bash
# Write the boot and root partitions of one A/B slot on the Shadow Ghost eMMC.
#
# The on-device bootloader, GPT, vendor storage, U-Boot environment
# and configuration partitions are left alone. Only two partitions of the
# chosen slot are overwritten:
#
#   slot  boot partition                root partition
#   A     boot-1, LBA 32,768            rootfs-1, LBA 262,144
#   B     boot-2, LBA 2,359,296         rootfs-2, LBA 2,588,672
#         229,376 sectors (112 MiB)     2,097,152 sectors (1 GiB)
#
#
# Slot B is the default (empty in the pre-installed image). Check which
# slot is in use before writing. Writing slot A needs --slot A.
# This script leaves the boot selection alone. See README.md for a
# one-time boot of slot B using the on-device U-Boot.
#
# Runs on the host (not in the build container) and needs rkdeveloptool and
# the board in Rockusb "Loader" mode, as shown by "rkdeveloptool ld". In
# "Maskrom" mode, pass --loader <rk3399 loader .bin> (public rkbin loader);
# it is sent with "rkdeveloptool db", which loads it into RAM only.
#
# Every write is shown first and needs a typed confirmation. After writing,
# each partition is read back and compared.
#
# Usage: scripts/flash.sh --deploy DIR [--image RECIPE] [--slot A|B] [--loader FILE]
#                         [--no-verify] [--dry-run]
#   --deploy  deploy directory of the build to flash
#   --image   name of the image recipe (default: core-image-minimal)
#   --dry-run check the files and print the commands, touch no device
set -euo pipefail

slot=B
deploy=
image=core-image-minimal
loader=
verify=1
dry_run=0

while [ $# -gt 0 ]; do
    case "$1" in
        --slot) slot=${2:?}; shift 2 ;;
        --deploy)
            [ "$#" -ge 2 ] && [ -n "$2" ] || { echo "flash.sh: --deploy needs a directory" >&2; exit 2; }
            deploy=$2
            shift 2 ;;
        --image) image=${2:?}; shift 2 ;;
        --loader) loader=${2:?}; shift 2 ;;
        --no-verify) verify=0; shift ;;
        --dry-run) dry_run=1; shift ;;
        -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
        *) echo "flash.sh: unknown argument: $1" >&2; exit 2 ;;
    esac
done
[ -n "$deploy" ] || { echo "flash.sh: specify the build's image directory with --deploy DIR" >&2; exit 2; }
case "$image" in
    *[!a-zA-Z0-9._+-]*) echo "flash.sh: --image must be an image recipe name" >&2; exit 2 ;;
esac

#
boot_sectors=229376
root_sectors=2097152
case "$slot" in
    A) boot_part=boot-1; boot_lba=32768;   root_part=rootfs-1; root_lba=262144 ;;
    B) boot_part=boot-2; boot_lba=2359296; root_part=rootfs-2; root_lba=2588672 ;;
    *) echo "flash.sh: --slot must be A or B" >&2; exit 2 ;;
esac

echo "flash.sh: slot        $slot"
echo "flash.sh: deploy dir  $deploy"

# Resolve the deploy symlinks so the plan names the exact files written.
resolve_image() {
    local f
    f=$(readlink -f "$1") || { echo "flash.sh: missing $1" >&2; exit 1; }
    [ -f "$f" ] && [ -s "$f" ] || { echo "flash.sh: missing or empty image: $1" >&2; exit 1; }
    printf '%s\n' "$f"
}

image_sectors() {  # <file> <size in bytes> <max sectors>
    local sectors=$(( ($2 + 511) / 512 ))
    if [ "$sectors" -gt "$3" ]; then
        echo "flash.sh: $1 is $sectors sectors, partition holds $3" >&2
        exit 1
    fi
    printf '%s\n' "$sectors"
}

boot_file=$(resolve_image "$deploy/shadow-ghost-bootfs-shadow-ghost.vfat")
root_file=$(resolve_image "$deploy/$image-shadow-ghost.rootfs.squashfs")
boot_size=$(stat -c %s -- "$boot_file")
root_size=$(stat -c %s -- "$root_file")
boot_used=$(image_sectors "$boot_file" "$boot_size" "$boot_sectors")
root_used=$(image_sectors "$root_file" "$root_size" "$root_sectors")

cat <<EOF

Plan: overwrite two partitions of slot $slot on the eMMC. Nothing else is written.

  $boot_part  LBA $boot_lba, $boot_used of $boot_sectors sectors
      <- $boot_file ($boot_size bytes)
      sha256 $(sha256sum "$boot_file" | cut -d' ' -f1)
  $root_part  LBA $root_lba, $root_used of $root_sectors sectors
      <- $root_file ($root_size bytes)
      sha256 $(sha256sum "$root_file" | cut -d' ' -f1)

Commands:
EOF
[ -n "$loader" ] && printf '  rkdeveloptool db %q  (Maskrom only: loads into RAM)\n' "$loader"
printf '  rkdeveloptool wl %s %q\n' "$boot_lba" "$boot_file"
printf '  rkdeveloptool wl %s %q\n' "$root_lba" "$root_file"
[ "$verify" = 1 ] && echo "  rkdeveloptool rl ... (read back and compare)"
echo

if [ "$dry_run" = 1 ]; then
    echo "flash.sh: dry run, no device touched"
    exit 0
fi

command -v rkdeveloptool >/dev/null || { echo "flash.sh: rkdeveloptool not found" >&2; exit 1; }

devices=$(rkdeveloptool ld 2>&1 | grep -c 'DevNo=' || true)
if [ "$devices" != 1 ]; then
    rkdeveloptool ld >&2 || true
    echo "flash.sh: expected exactly one Rockusb device, found $devices" >&2
    exit 1
fi
mode=$(rkdeveloptool ld 2>&1 | grep 'DevNo=' | awk '{print $NF}')
echo "flash.sh: device mode $mode"
case "$mode" in
    Loader) ;;
    Maskrom)
        if [ -z "$loader" ]; then
            echo "flash.sh: device is in Maskrom mode; pass --loader <rk3399 loader .bin>" >&2
            exit 1
        fi ;;
    *) echo "flash.sh: unexpected device mode '$mode'" >&2; exit 1 ;;
esac

confirm="flash slot $slot"
[ "$slot" = A ] && confirm="overwrite installed slot A"
read -r -p "Type '$confirm' to write the eMMC: " answer
if [ "$answer" != "$confirm" ]; then
    echo "flash.sh: not confirmed, nothing written"
    exit 1
fi

if [ "$mode" = Maskrom ]; then
    rkdeveloptool db "$loader"
    sleep 2
fi

write_partition() {
    local name=$1 lba=$2 used=$3 file=$4 size=$5
    rkdeveloptool wl "$lba" "$file"
    if [ "$verify" = 1 ]; then
        rkdeveloptool rl "$lba" "$(( used * read_length_per_sector ))" "$tmp/$name"
        # The last sector may be padded: compare the original image length.
        cmp -n "$size" "$file" "$tmp/$name" || { echo "flash.sh: $name read-back differs" >&2; exit 1; }
        echo "flash.sh: $name verified"
    fi
}

if [ "$verify" = 1 ]; then
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    # The Debian fork uses bytes for rl's length argument, while upstream
    # uses sectors. Probe before writing either partition.
    timeout 30 rkdeveloptool rl 0 512 "$tmp/probe"
    case "$(stat -c %s "$tmp/probe")" in
        512) read_length_per_sector=512 ;;
        262144) read_length_per_sector=1 ;;
        *) echo "flash.sh: could not determine rkdeveloptool read-back length units" >&2; exit 1 ;;
    esac
fi
write_partition "$boot_part" "$boot_lba" "$boot_used" "$boot_file" "$boot_size"
write_partition "$root_part" "$root_lba" "$root_used" "$root_file" "$root_size"

echo "flash.sh: slot $slot written. Boot selection is unchanged. See README.md for the slot B test."
