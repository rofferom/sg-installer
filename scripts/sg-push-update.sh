#!/bin/bash
# Push an A/B update to a running Shadow Ghost over SSH.
#
# Copies sg-update and the slot payload to a sized tmpfs on the box over SFTP
# then runs sg-update as a transient systemd service, so a
# dropped connection does not stop a write, and follows its journal.
# Without -n this WRITES the box's inactive slot and its U-Boot environment:
# a device write under the project rules, run only on purpose. The running
# slot, the loaders and sgdata (/var/lib) are not written.
#
# Usage: scripts/sg-push-update.sh [-n] [--reboot] [--updater FILE] HOST PAYLOAD_DIR
#   -n         preflight on the box; nothing is written
#   --reboot   reboot into the trial slot once the switch is verified
#   --updater  the sg-update binary (default: sg-update next to PAYLOAD_DIR,
#              as Yocto deploys both)
#   HOST       ssh destination, e.g. root@192.168.2.100
#   PAYLOAD_DIR  e.g. <build>/tmp/deploy/images/shadow-ghost/shadow-slot-a-shadow-ghost
# SG_SSH_OPTS replaces the default ssh/sftp options "-o BatchMode=yes
# -o ConnectTimeout=10".
set -euo pipefail

export LC_ALL=C
die() { echo "sg-push-update: $*" >&2; exit 1; }
usage() { sed -n '2,/^set -euo/{/^set -euo/d; s/^# \{0,1\}//; p}' "$0"; }

# Everything sg-update reads from a payload (Payload::verify).
files=(manifest boot.vfat rootfs.squashfs u-boot-env-shadow-ab.bin)
stage=/run/sg-update
# tmpfs room beyond the files, and RAM left to the running system.
slack=$((16 * 1024 * 1024)) headroom=$((128 * 1024 * 1024))

args=() updater=
while [ $# -gt 0 ]; do
    case "$1" in
        -h|--help) usage; exit 0 ;;
        -n|--reboot) args+=("$1") ;;
        --updater) [ $# -ge 2 ] || die "missing value for --updater"; updater=$2; shift ;;
        -*) die "unknown option $1" ;;
        *) break ;;
    esac
    shift
done
[ $# -eq 2 ] || { usage >&2; exit 1; }
host=$1 payload=${2%/}
updater=${updater:-$(dirname -- "$payload")/sg-update}
read -r -a ssh_opts <<< "${SG_SSH_OPTS:--o BatchMode=yes -o ConnectTimeout=10}"
for tool in ssh sftp stat; do
    command -v "$tool" >/dev/null || die "missing $tool"
done

[ -f "$updater" ] && [ -x "$updater" ] || die "updater not found or not executable: $updater"
bytes=$(stat -L -c %s -- "$updater")
for file in "${files[@]}"; do
    [ -f "$payload/$file" ] || die "payload file not found: $payload/$file"
    bytes=$((bytes + $(stat -L -c %s -- "$payload/$file")))
done
size=$((bytes + slack))
version=$(sed -n 's/^version=//p' "$payload/manifest")
[ -n "$version" ] || die "no version in $payload/manifest"

echo "sg-push-update: inputs"
echo "    host    : $host"
echo "    payload : $payload ($version, $bytes bytes with the updater)"
echo "    updater : $updater"
echo "    mode    : ${args[*]:-write and switch, no reboot}"

remote() { ssh "${ssh_opts[@]}" "$host" "$@"; }

# Stage on a tmpfs of explicit size, after checking that the box can spare
# the memory. A leftover staging mount from an earlier push is
# replaced.
echo "sg-push-update: staging $size bytes in $stage"
remote sh -s -- "$stage" "$size" "$headroom" <<'EOF'
set -eu
stage=$1 size=$2 headroom=$3
if systemctl is-active --quiet sg-update.service; then
    echo "sg-update is already running on this box" >&2
    exit 1
fi
available=$(awk '/^MemAvailable:/ { printf "%.0f", $2 * 1024 }' /proc/meminfo)
if [ "$available" -lt $((size + headroom)) ]; then
    echo "MemAvailable is $available bytes; staging needs $size plus $headroom" >&2
    exit 1
fi
if mountpoint -q "$stage"; then umount "$stage"; fi
mkdir -p "$stage"
mount -t tmpfs -o "size=$size,mode=0700,nodev,nosuid" sg-update "$stage"
mkdir "$stage/payload"
EOF

echo "sg-push-update: copying over SFTP"
{
    printf 'put "%s" %s/sg-update\n' "$updater" "$stage"
    printf 'chmod 0700 %s/sg-update\n' "$stage"
    for file in "${files[@]}"; do
        printf 'put "%s" %s/payload/%s\n' "$payload/$file" "$stage" "$file"
    done
} | sftp "${ssh_opts[@]}" -b - "$host" >/dev/null

# Run detached from this session, show its journal while it runs, then
# print the log it saved on sgdata.
echo "sg-push-update: running sg-update ${args[*]:-}"
status=0
remote sh -s -- "$stage" "${args[@]}" <<'EOF' || status=$?
set -u
stage=$1
shift
# This script arrives on stdin: keep the commands from reading it.
journalctl -f -n 0 -o cat -u sg-update.service </dev/null &
follow=$!
systemd-run --wait --quiet --collect --unit=sg-update \
    --description="Shadow Ghost A/B update" \
    "$stage/sg-update" "$@" "$stage/payload" </dev/null
status=$?
sleep 1
kill "$follow" 2>/dev/null
tail -n 1 /var/lib/sg-update/last.log 2>/dev/null
case " $* " in
    *" --reboot "*) [ "$status" -ne 0 ] || exit 0 ;;
esac
umount "$stage" 2>/dev/null || true
exit "$status"
EOF

case $status in
    0) echo "sg-push-update: done" ;;
    255)
        if [[ " ${args[*]:-} " == *" --reboot "* ]]; then
            echo "sg-push-update: the connection closed, as the box reboots."
            echo "After boot, check: cat /proc/cmdline; fw_printenv sg_cur sg_next sg_try"
            exit 0
        fi
        die "ssh failed; sg-update may still be running: journalctl -u sg-update" ;;
    *) die "sg-update ended with status $status; log: /var/lib/sg-update/last.log" ;;
esac
