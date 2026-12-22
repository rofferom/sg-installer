SUMMARY = "Shadow Ghost USB installer"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://LICENSE;md5=570a9b3749dd0463a1778803b12a6dce"

COMPATIBLE_MACHINE = "^shadow-ghost$"

# Build the checkout that holds this layer.
FILESEXTRAPATHS:prepend := "${SG_INSTALLER_SOURCE}:"
SRC_URI = "file://Cargo.toml file://Cargo.lock file://LICENSE file://src file://usb"
S = "${UNPACKDIR}"

inherit cargo
require sg-installer-crates.inc

# /init is a shell entry point. The installer remains a normal binary so
# it can also be inspected and invoked from the rescue shell.
do_install:append() {
    install -m 0755 ${S}/usb/init ${D}/init
}

# sg-update runs on an installed system. Keep it out of the initramfs.
PACKAGES =+ "${PN}-update"
FILES:${PN}-update = "${bindir}/sg-update"
FILES:${PN} += "/init"
