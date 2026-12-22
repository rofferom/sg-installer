# Build the installer kernel, the Armbian image and the USB sticks.
# "make help" lists the targets. Everything but the kernel goes to $(OUT).

SHELL := /bin/bash
.DELETE_ON_ERROR:
.NOTPARALLEL:

OUT ?= out
KERNEL_DIR := build/tmp/deploy/images/shadow-ghost
ARMBIAN_REV := $(shell git -C armbian rev-parse HEAD)
# One image per Armbian commit. Delete it to build it again.
ARMBIAN_IMG ?= $(OUT)/armbian-$(ARMBIAN_REV).img
# Name of the build, recorded in the payload.
VERSION ?= armbian-$(shell git -C armbian rev-parse --short HEAD)

# CONTAINER=yes builds the kernel in the container of container/Dockerfile.
CONTAINER ?= no
KERNEL_RUN := $(if $(filter yes,$(CONTAINER)),container/run.sh)
# LOOPLESS=yes builds the Armbian image without loop devices.
LOOPLESS ?= no
# Armbian adds files to its userpatches directory: give it a copy.
USERPATCHES := $(abspath $(OUT))/userpatches
ARMBIAN_LOOPLESS := $(if $(filter yes,$(LOOPLESS)),shadow-ghost-loopless USERPATCHES_PATH=$(USERPATCHES))

# Keep the variables of this Makefile out of the BitBake and Armbian builds.
CLEAN_ENV := env -u MAKEFLAGS -u MFLAGS -u MAKELEVEL -u MAKEOVERRIDES \
	-u OUT -u ARMBIAN_IMG -u VERSION -u DEV -u CONTAINER -u LOOPLESS

.PHONY: help
help:
	@echo 'make kernel                    Build the installer kernel with Yocto'
	@echo 'make armbian                   Build the Armbian image'
	@echo 'make deploy-stick              Make $(OUT)/deploy.img, which installs Armbian'
	@echo 'make live-stick                Make $(OUT)/live.img, which runs Armbian from USB'
	@echo 'make write-deploy DEV=/dev/sdX Write the deploy stick, after a confirmation'
	@echo 'make write-live DEV=/dev/sdX   Write the live stick, after a confirmation'
	@echo
	@echo 'CONTAINER=yes                  Build the kernel in a Docker container'
	@echo 'LOOPLESS=yes                   Build Armbian without loop devices, for rootless Docker'

# BitBake finds out by itself what to build again.
.PHONY: kernel
kernel:
	$(CLEAN_ENV) $(KERNEL_RUN) bash -c '. ./setup.sh && bitbake virtual/kernel'

.PHONY: armbian
armbian: $(ARMBIAN_IMG)

$(ARMBIAN_IMG):
	@test -x armbian/compile.sh || \
		{ echo 'armbian/ is empty, run: git submodule update --init' >&2; exit 1; }
	mkdir -p $(@D)
	$(if $(ARMBIAN_LOOPLESS),mkdir -p $(USERPATCHES) && cp -f armbian-loopless/* $(USERPATCHES)/)
	cd armbian && $(CLEAN_ENV) ./compile.sh $(ARMBIAN_LOOPLESS) build BOARD=shadow-ghost BRANCH=current \
		RELEASE=trixie BUILD_MINIMAL=yes BUILD_DESKTOP=no KERNEL_CONFIGURE=no
	cp --sparse=always --preserve=timestamps \
		"$$(ls -t armbian/output/images/Armbian-*_Shadow-ghost_*.img | head -n 1)" $@

.PHONY: deploy-stick
deploy-stick: kernel $(ARMBIAN_IMG)
	mkdir -p $(OUT)
	rm -rf $(OUT)/armbian-payload
	scripts/make-armbian-payload.sh $(ARMBIAN_IMG) current $(ARMBIAN_REV) \
		$(VERSION) $(OUT)/armbian-payload
	scripts/make-deploy-usb.sh --image $(KERNEL_DIR)/Image-initramfs-shadow-ghost.bin \
		--dtb $(KERNEL_DIR)/rk3399-shadow-ghost.dtb \
		--payload $(OUT)/armbian-payload --out $(OUT)/deploy.img

.PHONY: live-stick
live-stick: $(ARMBIAN_IMG)
	mkdir -p $(OUT)
	scripts/make-armbian-live-usb.sh $(ARMBIAN_IMG) $(OUT)/live.img

.PHONY: write-deploy write-live
write-deploy write-live: write-%:
	@test -n '$(DEV)' || { echo 'usage: make $@ DEV=/dev/sdX' >&2; exit 1; }
	scripts/write-usb.sh $(OUT)/$*.img $(DEV)
