# Shadow Ghost installer

Install the Shadow Ghost system on the box from a USB stick, replacing its
pre-installed system, and update it afterwards.

> **Installing erases the pre-installed system and all its data.** Only the
> bootloader and the area that holds the box's serial number are kept.
> Nothing here can bring the old system back: if you may want it, back up the
> eMMC first.

## What you need

- A Linux host that can run Yocto builds, see the
  [Yocto system requirements](https://docs.yoctoproject.org/6.0/ref-manual/system-requirements.html),
  or any Linux host with Docker.
- A USB stick. Everything on it is erased.
- On the host: `dosfstools`, `mtools`, `fdisk`, `e2fsprogs` and `python3`.

## Install Armbian

1. Get this repository with its submodules:

   ```sh
   git clone --recurse-submodules https://github.com/rofferom/sg-installer.git
   cd sg-installer
   ```

2. Build the stick image, `out/deploy.img`. This first builds the installer
   kernel with Yocto, and a minimal Debian image from the
   [`shadow-ghost` branch](https://github.com/rofferom/armbian/tree/shadow-ghost)
   of the Armbian fork:

   ```sh
   make deploy-stick
   ```

   Add `CONTAINER=yes` to run the Yocto build in a Docker container. The
   Armbian build needs loop devices, which rootless Docker does not give: add
   `LOOPLESS=yes` there, also to `make live-stick`.

3. Write it to the stick. This checks that the device is a removable USB disk
   and asks you to confirm:

   ```sh
   make write-deploy DEV=/dev/sdX
   ```

4. With the box off, plug the stick into the **lower USB 3.0** port, then
   power on.
5. The box restarts once by itself, then installs the system. Progress shows
   on the TV. When it is done, the box powers off.
6. Remove the stick and power on. The box starts the installed system.

If the installation fails, the error stays on screen. Power the box off and
on again with the stick inserted to retry. The stick keeps a log of the last
attempt, `sg-installer-deploy.log`, on its partition named `sgusbdata`.

## Try Armbian without installing it

A live stick runs the system from USB and leaves the box's own system in
place:

```sh
make live-stick
make write-live DEV=/dev/sdX
```

Start the box from it as in step 4 of the installation: the
pre-installed system sets the box up to start from the stick whenever it is
present, then restarts. To undo this, run `fw_setenv preboot` as root on the
box.

## Install the Yocto system instead

This needs the Shadow Ghost Yocto integration project, which builds the system
image and its A/B payload:

```sh
bitbake -R /path/to/shadow-ghost/meta-shadow-ghost-product/conf/include/sg-installer.inc \
    virtual/kernel shadow-ghost-deploy-payload
```

The results are in that project's build directory, under
`tmp/deploy/images/shadow-ghost`, called `$deploy` below. Make the stick from
them, then continue from step 4 of the installation:

```sh
scripts/make-deploy-usb.sh \
    --image "$deploy/Image-initramfs-shadow-ghost.bin" \
    --dtb "$deploy/rk3399-shadow-ghost.dtb" \
    --payload "$deploy/shadow-slot-a-shadow-ghost" \
    --out deploy-yocto.img
scripts/write-usb.sh deploy-yocto.img /dev/sdX
```

A live stick of that system, armed in the same way:

```sh
scripts/make-live-usb.sh --arm --image "$deploy/Image" \
    --dtb "$deploy/rk3399-shadow-ghost.dtb" \
    --initramfs "$deploy/shadow-ghost-live-initramfs-shadow-ghost.cpio.gz" \
    --rootfs "$deploy/core-image-minimal-shadow-ghost.rootfs.squashfs" \
    --out live.img
```

## On a box that already runs the Shadow Ghost system

- **Update over the network**, keeping your data. The box installs the new
  version next to the running one and switches to it at the next start; if it
  does not start, the box goes back to the previous version.

  ```sh
  scripts/sg-push-update.sh --reboot root@$BOARD "$deploy/shadow-slot-a-shadow-ghost"
  ```

  Replace `--reboot` with `-n` to only check the update.
- **Reinstall from a stick:** run `sg-arm-deploy` as root on the box, then
  restart it with the deploy stick inserted.

## More

[IMPLEMENTATION.md](IMPLEMENTATION.md) describes how the installer works, the
stick and eMMC layouts, the dry-run stick that checks a box without writing,
the update steps, flashing over USB OTG, and the tests.

The installer is licensed under GPL-2.0-only; see [LICENSE](LICENSE).
