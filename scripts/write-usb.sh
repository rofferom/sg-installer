#!/bin/bash
# Write a prepared USB-stick image (from scripts/make-live-usb.sh, or any
# <img>+<img>.sha256 pair) to a real USB stick, with guard rails.
#
# Writing a block device destroys whatever it holds, so this is a device write
# under the project rules: the user runs it, having confirmed the target. The
# helper refuses anything that is not a whole, removable USB disk, prints the
# device and the image, requires the device name to be typed back, writes with
# dd, and reads the image length back to compare its SHA-256.
#
# Usage: scripts/write-usb.sh <image> <device>
#   e.g. scripts/write-usb.sh live-usb.img /dev/sdX
set -euo pipefail

die() { echo "write-usb: $*" >&2; exit 1; }

[ $# -eq 2 ] || die "usage: write-usb.sh <image> <device>"
img=$1 dev=$2
[ -f "$img" ] || die "image not found: $img"
[ -f "$img.sha256" ] || die "checksum not found: $img.sha256"
[ -b "$dev" ] || die "not a block device: $dev"
for t in lsblk dd sha256sum; do command -v "$t" >/dev/null || die "missing tool: $t"; done

base=$(basename "$dev")
# Must be a whole disk, removable, on the USB transport.
read -r TYPE RM TRAN < <(lsblk -dn -o TYPE,RM,TRAN "$dev")
[ "$TYPE" = "disk" ] || die "$dev is not a whole disk (type=$TYPE); refusing"
[ "$RM" = "1" ]      || die "$dev is not removable (rm=$RM); refusing"
[ "$TRAN" = "usb" ]  || die "$dev is not on the USB transport (tran=$TRAN); refusing"
# No mounted partition anywhere on the device.
if lsblk -ln -o MOUNTPOINT "$dev" | grep -q . ; then
    die "$dev has a mounted partition; unmount it first. Refusing."
fi

read -r want _ < "$img.sha256"
[[ "$want" =~ ^[[:xdigit:]]{64}$ ]] || die "invalid checksum in $img.sha256"
want=${want,,}
image_bytes=$(stat -Lc %s -- "$img")
[ "$image_bytes" -gt 0 ] || die "image is empty: $img"
stored=$(sha256sum < "$img" | cut -d ' ' -f 1)
[ "$want" = "$stored" ] || die "image checksum mismatch ($stored)"

echo "write-usb: target device"
lsblk -d -o NAME,MODEL,SERIAL,SIZE,TRAN,RM,TYPE "$dev" | sed 's/^/    /'
echo "write-usb: image"
echo "    file  : $img ($image_bytes bytes)"
echo "    sha256: $want"
echo
echo "This will ERASE everything on $dev."
printf 'Type the device name (%s) to confirm: ' "$dev"
read -r answer
[ "$answer" = "$dev" ] || die "confirmation did not match ('$answer' != '$dev'); aborting"

echo "write-usb: writing..."
dd if="$img" of="$dev" bs=4M conv=fsync status=progress
sync

echo "write-usb: verifying (reading back $(stat -c %s "$img") bytes)..."
got=$(dd if="$dev" bs=4M count="$image_bytes" iflag=count_bytes,fullblock status=none \
      | sha256sum | cut -d' ' -f 1)
if [ "$want" = "$got" ]; then
    echo "write-usb: OK — readback matches ($got)"
else
    die "readback MISMATCH: image $want, device $got"
fi
