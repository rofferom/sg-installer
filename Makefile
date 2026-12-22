# Build the installer kernel and the Armbian image.
# "make help" lists the targets. Everything but the kernel goes to $(OUT).

SHELL := /bin/bash
.DELETE_ON_ERROR:
.NOTPARALLEL:

OUT ?= out
ARMBIAN_REV := $(shell git -C armbian rev-parse HEAD)
# One image per Armbian commit. Delete it to build it again.
ARMBIAN_IMG ?= $(OUT)/armbian-$(ARMBIAN_REV).img

# Keep the variables of this Makefile out of the BitBake and Armbian builds.
CLEAN_ENV := env -u MAKEFLAGS -u MFLAGS -u MAKELEVEL -u MAKEOVERRIDES \
	-u OUT -u ARMBIAN_IMG

.PHONY: help
help:
	@echo 'make kernel                    Build the installer kernel with Yocto'
	@echo 'make armbian                   Build the Armbian image'

# BitBake finds out by itself what to build again.
.PHONY: kernel
kernel:
	$(CLEAN_ENV) bash -c '. ./setup.sh && bitbake virtual/kernel'

.PHONY: armbian
armbian: $(ARMBIAN_IMG)

$(ARMBIAN_IMG):
	@test -x armbian/compile.sh || \
		{ echo 'armbian/ is empty, run: git submodule update --init' >&2; exit 1; }
	mkdir -p $(@D)
	cd armbian && $(CLEAN_ENV) ./compile.sh build BOARD=shadow-ghost BRANCH=current \
		RELEASE=trixie BUILD_MINIMAL=yes BUILD_DESKTOP=no KERNEL_CONFIGURE=no
	cp --sparse=always --preserve=timestamps \
		"$$(ls -t armbian/output/images/Armbian-*_Shadow-ghost_*.img | head -n 1)" $@
