# Shadow Ghost installer: implementation

This document describes how the installer and the updater work. For how to
use them, see [README.md](README.md).

## Components

| Path | Role |
|---|---|
| `src/main.rs` | `sg-installer`: the eMMC installer, run on the box by the updater initramfs, and its host commands (`verify`, `plan`, `simulate`) |
| `src/bin/sg-update.rs` | `sg-update`: the A/B updater, run on a box that already runs the Yocto image |
| `src/lib.rs`, `src/*.rs` | Shared core: manifest parsing, image verification, GPT and disk writes with read-back, ext4 handling, U-Boot environment handling |
| `usb/init` | BusyBox PID 1 of the updater initramfs |
| `usb/arm-deploy` | Arming hook of the deploy stick, also installed as `sg-arm-deploy` on the Yocto image |
| `usb/make-payload.sh` | Stages a Yocto payload and writes its manifest; used by the Yocto recipe |
| `scripts/make-deploy-usb.sh` | Assembles the deploy or dry-run stick image |
| `scripts/write-usb.sh` | Writes a stick image to a USB disk and reads it back |
| `scripts/make-live-usb.sh` | Assembles the live stick image of the Yocto system |
| `scripts/make-armbian-live-usb.sh` | Turns an Armbian image into an armed live stick image |
| `scripts/shadow-session-hook` | Arming hook of the live sticks |
| `scripts/make-armbian-payload.sh` | Turns an Armbian image into a payload |
| `scripts/sg-push-update.sh` | Runs `sg-update` on a box over SSH |
| `scripts/flash.sh` | Writes one slot over USB OTG with `rkdeveloptool` |
| `Makefile` | Builds the kernel, the Armbian image and the sticks with `setup.sh` and `scripts/` |
| `setup.sh` | Sets up the Yocto build directory from the templates in `meta-sg-installer` |
| `container/` | Debian container for the Yocto build: `container/run.sh COMMAND`, or `make CONTAINER=yes` |
| `armbian-loopless/` | Armbian configuration that builds the image without loop devices: `make LOOPLESS=yes` |
| `meta-sg-installer/` | Yocto layer that builds the updater kernel from this checkout |
| `meta-shadow-ghost/` | Submodule: the BSP layer under `meta-sg-installer` |
| `sources/` | Submodules: `openembedded-core`, `bitbake` and `meta-yocto`, pinned to Yocto 6.0.4 |
| `armbian/` | Submodule: the Armbian fork that builds the Armbian image |

The installer and the updater work with the on-device U-Boot as it is. Nothing
here rebuilds or writes the bootloader.

## Deploy

### Boot chain

1. The pre-installed system runs `/shadow-session-hook` as root, from any GPT
   partition named `data`, at its first session after a cold boot. The
   stick must be in the lower USB 3.0 port.
2. On the deploy stick, that file is `usb/arm-deploy`. It accepts only the
   expected current `bootcmd` (`run shadow_bootcmd`), then writes
   `usbupd_try=0`, `usbupd_limit=3`, `usbupd_boot` and
   `bootcmd=run usbupd_boot; run shadow_bootcmd` to the eMMC environment and
   reboots. It changes no A/B variable.
3. At each boot, `usbupd_boot` increments `usbupd_try` and saves it. While the
   count is within `usbupd_limit`, it starts USB and, if partition 2 holds the
   marker `/shadow-ghost-deploy`, runs `sysboot` on that partition's
   `extlinux.conf`. Past the limit, it restores U-Boot's built-in default
   environment and resets.
4. The updater kernel boots with its initramfs built in. `/init` mounts
   devtmpfs, procfs and sysfs and runs `sg-installer` in the mode named on the
   kernel command line: `sg_installer=deploy`, `sg_installer=dry-run`, or
   `probe` when neither is given. It powers off on success, and on failure
   prints the error on the console and opens a rescue shell on `ttyS2` at
   1,500,000 baud.

On a box that runs the Yocto image, `sg-arm-deploy` writes the same counter
and hook, with `sg_bootcmd` as the fallback, and does not reboot. On expiry,
it restores `bootcmd` instead of the default environment.

A live stick armed with `--arm` sets `preboot` to boot
`/extlinux/extlinux.conf` from USB partition 1. The deploy stick's `data`
partition is partition 1 and carries a copy of the updater kernel, DTB and
`extlinux.conf`, so a box armed by a live stick boots the deploy stick too,
in any Type-A port. Those files are written to the ext4 partition with no
holes and in extents held in the inode, which the on-device U-Boot can read.

### Installer steps

`sg-installer deploy`:

1. Waits for the USB partition 3 named `payload`, and mounts it read-only with
   ext4 journal replay disabled.
2. Verifies the manifest and every image against its byte count and SHA-256.
3. Checks the eMMC: its size against `min_emmc_sectors`, the vendor storage
   tag `DVKR` at LBA 7168, and the GPT entries 1 `uboot` (LBA 16384) and 2
   `trust` (LBA 24576), 8192 sectors each.
4. Resets `usbupd_try` in the current environment, so the armed hook does not
   expire during the install.
5. Writes the new GPT: entries 1 and 2 copied, then the payload's entries.
   Discards the eMMC from LBA 32768 (16 MiB) to the end.
6. Writes the images, evicts them from the page cache, and reads them back to
   check their SHA-256.
7. Writes the payload's U-Boot environment at offset `0x3f8000` and reads it
   back. Until this step the armed environment stays, so a failed install
   boots the stick again at the next power-on.
8. Replaces `sg-installer-deploy.log` on the stick's `sgusbdata` partition with
   the run's checks, progress and result, then powers off.

Kept: everything before LBA 32768, which holds the loaders and the vendor
storage. The U-Boot environment in that area is replaced at step 7. Erased:
everything from LBA 32768 on.

### Layouts

The Yocto payload uses mode `ab-full` (see `examples/manifest`):

| GPT | Name | Start LBA | Size |
|---|---|---|---|
| 3 | `boot-1` | 32,768 | 112 MiB |
| 4 | `rootfs-1` | 262,144 | 1 GiB |
| 5 | `boot-2` | 2,359,296 | 112 MiB |
| 6 | `rootfs-2` | 2,588,672 | 1 GiB |
| 7 | `sgdata` | 4,685,824 | 1 GiB |

The installer writes slot A (entries 3 and 4) and clears the first 4 MiB of
entries 5 to 7. The Armbian payload uses mode `single-full`: one ext4
partition as entry 3, sized to the end of the disk, which the installer grows
and checks with `resize2fs` and `e2fsck` before writing the `single-extlinux`
environment (`src/single-extlinux.env`).

### Deploy stick

| # | Name | Content |
|---|---|---|
| 1 | `data` | ext4, only the features the pre-installed kernel mounts: the arming hook, and a copy of the updater kernel, DTB and `extlinux.conf` |
| 2 | `updater` | FAT16: the updater kernel, DTB, `extlinux.conf` and the marker `shadow-ghost-deploy` or `shadow-ghost-dry-run` |
| 3 | `payload` | ext4: the manifest, the images and the U-Boot environment |
| 4 | `sgusbdata` | ext4, 16 MiB: the installer logs |

`make-deploy-usb.sh` runs as a regular user, with no loop device. It checks
that the updater kernel is a raw arm64 `Image` that fits the on-device
U-Boot's load window. The image is reproducible from its inputs
(`SOURCE_DATE_EPOCH` defaults to the manifest's modification time), and comes
with its `.sha256`.

The layer `meta-sg-installer` builds the updater kernel. The build directory
that `setup.sh` creates includes its `sg-installer.inc`; another build opts in
with `bitbake -R`. It deploys
`Image-initramfs-shadow-ghost.bin`, the kernel with the installer initramfs
built in, next to the normal kernel. When `Cargo.lock` changes, update
`sg-installer-crates.inc` in the layer to match.

### Dry run

`make-deploy-usb.sh -n` makes a dry-run stick, with no arming hook. Start it
from the serial U-Boot prompt:

```text
usb start
sysboot usb 0:2 any 0x00500000 /extlinux/extlinux.conf
```

If `sysboot` cannot open the configuration, check for `shadow-ghost-dry-run`
with `fatls usb 0:2 /`, then load both files directly. Run `setenv` and
`booti` only after both `fatload` commands succeed.

```text
fatload usb 0:2 0x02080000 /Image
fatload usb 0:2 0x01f00000 /shadow-ghost.dtb
setenv bootargs console=ttyS2,1500000n8 rdinit=/init sg_installer=dry-run
booti 0x02080000 - 0x01f00000
```

`sg-installer deploy -n` runs every check with the eMMC open read-only,
rehearses the counter reset with `fw_setenv` on a copy of the environment in
RAM, prints the result on serial and saves it as `sg-installer-dry-run.log`
on `sgusbdata`. In the rescue shell, `sg-installer probe` runs the same checks
and only prints them.

### Exit statuses

`0` success, `1` refused before any write, `2` write failed, `3` verification
failed, `4` the dry-run report could not be saved. `sg-update` uses `1` to
`3` with the same meanings.

## Live stick

`make-live-usb.sh` builds a stick that runs the image from USB without
writing the eMMC:

| # | Name | Content |
|---|---|---|
| 1 | `sgboot` | FAT16: `extlinux.conf`, `Image`, the DTB and `uInitrd` |
| 2 | `sgrootfs` | The squashfs root file system |
| 3 | `data` | Only with `--arm`: `shadow-session-hook` |
| last | `sgdata` | ext4, mounted on `/var/lib` |

The kernel has `usb-storage` as a module, so a small initramfs, wrapped as a
legacy `uInitrd` for the on-device U-Boot, loads it before mounting
`PARTLABEL=sgrootfs`. The kernel command line names `sgdata` by its fixed
PARTUUID, so the image uses the stick's state even on a box whose eMMC has an
`sgdata` too.

With `--arm`, `shadow-session-hook` sets `preboot` to
`usb start; sysboot usb 0:1 any ${scriptaddr} /extlinux/extlinux.conf` through
the pre-installed system's own `fw_setenv`, and reboots. It writes nothing
else, names no A/B variable, and exits without rebooting when `preboot` is
already set. Without the stick, `sysboot` fails and U-Boot runs `bootcmd` as
usual.

### Armbian

`make-armbian-live-usb.sh` keeps the ext4 root of the Armbian image as
partition 1, at its original offset, and adds the partition `data` with the
same hook in the free space before it. The stick has no separate boot
partition: U-Boot reads `/extlinux/extlinux.conf`, a link that the Armbian
board configuration adds, from the root itself. The root is the last partition
on the disk, so Armbian grows it over the stick at the first boot.

The script gives the root a new UUID, in the superblock, `extlinux.conf` and
`/etc/fstab`. A box can then hold the same Armbian build on its eMMC without
the stick starting that one.

With `LOOPLESS=yes`, the scripts in `armbian-loopless/` replace the two Armbian
functions that partition the image and copy the root into it. They fill the
ext4 file system with `mkfs.ext4 -d` and support only this board's layout, one
ext4 partition and no U-Boot. They are copies of the functions in
`armbian/lib/functions/image/`: compare them when the submodule changes.

## SSH update

`sg-push-update.sh` checks `MemAvailable` on the box and mounts a tmpfs of
explicit size at `/run/sg-update`. It copies `sg-update` and the four payload
files there over SFTP, starts `sg-update` as the transient service
`sg-update.service`, which keeps running if the SSH connection drops, and
follows its journal. The binary comes from the Yocto deploy directory next to
the payload; no image installs it.

`sg-update [-n] [--reboot] <payload-dir>`:

1. Takes `/run/lock/sg-update.lock`.
2. Finds the running slot from `sg_slot=`, cross-checked with `root=`.
3. Reads the environment region, checks its CRC, and refuses unless `sg_cur`
   and `sg_next` both name the running slot. This refuses a pending trial and
   a rescue boot.
4. Checks that `fw_printenv` reads the same region.
5. Verifies the payload as the installer does.
6. Compares GPT entries 3 to 7 in sysfs with the manifest, and refuses a
   mounted target partition.
7. With `-n`, stops here and prints the plan.
8. Writes `boot.vfat` and then `rootfs.squashfs` to the other slot's
   partitions, opened with `O_EXCL`. Evicts each written range from the page
   cache and reads it back to check its SHA-256.
9. Switches with the batch `sg_next=<slot>`, `sg_try=0` and `sg_failed=`
   (empty, which deletes it), through `fw_setenv -s -`.
10. Reads the region back. Only those three variables may have changed.

The next boot is a trial of the new slot. `shadow-ghost-boot-ok` makes it
current once the system is up; otherwise U-Boot rolls back to the old slot
after `sg_limit` attempts. The run log replaces `/var/lib/sg-update/last.log`.

Limits:

- `sg-update` is linked dynamically against the image's oe-core glibc. The
  oe-core Rust target spec honours `crt-static` only for musl, so a box built
  from an older oe-core pin may be unable to run it.
- The payload is staged in RAM and is not signed.
- The image does not repair a corrupt environment, so a box whose environment
  fails its CRC refuses every update.

## Flashing a slot over USB OTG

`scripts/flash.sh --deploy DIR [--image RECIPE] [--slot A|B]` writes the boot
and root partitions of one slot with `rkdeveloptool`, with the board in
Rockusb mode. In Maskrom mode, `--loader` sends a loader to RAM first. It
leaves the loaders, GPT, vendor storage and U-Boot environment alone, writes
slot B unless told otherwise, shows every write and asks for a typed
confirmation, then reads each partition back. It does not change the boot
selection.

## Payload format

A Yocto payload holds `boot.vfat`, `rootfs.squashfs`,
`u-boot-env-shadow-ab.bin` and `manifest`; an Armbian payload holds
`rootfs.ext4`, `u-boot-env-single-extlinux.bin` and `manifest`.

The manifest is line-based `key=value`. Partition records (`part.N`) list
start LBA, sector count, type GUID, unique GUID, name and attributes; `end`
as the sector count fills the usable disk. Image records (`image.N`) list
filename, byte count and SHA-256, and `environment` does the same for the
U-Boot environment. To write a payload by hand, copy
[examples/manifest](examples/manifest), fill in the build provenance, and
replace the image placeholders with their byte counts and digests.

## Host verification

On Linux with Rust 1.89 or later:

```sh
cargo build --release --locked
cargo test --locked
target/release/sg-installer verify /path/to/payload
target/release/sg-installer plan /path/to/payload /path/to/disposable-emmc.img
target/release/sg-installer simulate /path/to/payload /path/to/disposable-emmc.img
```

`plan` and `simulate` need util-linux `sfdisk`. `simulate` updates the given
regular file in place and uses `fallocate` to stand in for discard, so use a
disposable file on a file system that supports hole punching. The Armbian
simulation also needs `e2fsck` and `resize2fs`.

[tests/simulation.rs](tests/simulation.rs) deploys both layouts on disk
images, checks that the loaders and vendor storage survive, and that a
corrupt payload is refused.

[tests/update.rs](tests/update.rs) rehearses `sg-update` on regular files
that stand in for sysfs, the slot partitions and the environment device. It
checks the refusals (mounted target, corrupt payload, pending trial), the
preflight and a full update, including the environment switch. It needs
libubootenv's `fw_printenv` and `fw_setenv`; point `SG_UPDATE_TEST_TOOLS` at
a directory holding them, such as a Yocto `libubootenv-native` sysroot
`usr/bin`. Without them the test is skipped.

## Not implemented

- USB `ab-update`, an update from a stick that keeps `sgdata`.
- Repair of a corrupt U-Boot environment at boot.
