# Opt in with bitbake -R <path>/sg-installer.inc virtual/kernel.
# Yocto bundles this initramfs into a separate uncompressed Image.
INITRAMFS_IMAGE = "shadow-ghost-installer-initramfs"
INITRAMFS_IMAGE_BUNDLE = "1"
