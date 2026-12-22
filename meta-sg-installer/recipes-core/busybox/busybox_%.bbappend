# The systemd BusyBox config omits poweroff, which the installer
# initramfs's /init calls directly.
FILESEXTRAPATHS:prepend:shadow-ghost := "${THISDIR}/${BPN}:"
SRC_URI:append:shadow-ghost = "${@' file://installer-poweroff.cfg' if d.getVar('INITRAMFS_IMAGE') == 'shadow-ghost-installer-initramfs' else ''}"
