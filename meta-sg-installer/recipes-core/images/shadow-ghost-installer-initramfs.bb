SUMMARY = "Shadow Ghost USB installer initramfs"

require recipes-core/images/core-image-initramfs-boot.bb

COMPATIBLE_MACHINE = "^shadow-ghost$"

PACKAGE_INSTALL = "base-files base-passwd busybox sg-installer kmod kernel-module-usb-storage \
                   util-linux-blkid util-linux-blkdiscard util-linux-sfdisk \
                   util-linux-mount util-linux-umount e2fsprogs-e2fsck e2fsprogs-resize2fs \
                   shadow-ghost-fw-env"
INITRAMFS_FSTYPES = "cpio.gz"
