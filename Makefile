# Build the installer kernel. "make help" lists the targets.

SHELL := /bin/bash
.DELETE_ON_ERROR:
.NOTPARALLEL:

# Keep the variables of make out of the BitBake build.
CLEAN_ENV := env -u MAKEFLAGS -u MFLAGS -u MAKELEVEL -u MAKEOVERRIDES

.PHONY: help
help:
	@echo 'make kernel                    Build the installer kernel with Yocto'

# BitBake finds out by itself what to build again.
.PHONY: kernel
kernel:
	$(CLEAN_ENV) bash -c '. ./setup.sh && bitbake virtual/kernel'
