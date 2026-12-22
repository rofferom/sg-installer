# Build host for the installer kernel (Yocto 6.0, Wrynose).
#
# Debian 13 is in SANITY_TESTED_DISTROS (sources/meta-yocto). The package list
# is the Yocto 6.0 host requirement for Debian ("essential" packages), plus
# what a minimal container lacks (locales, certificates), and the tools that
# the scripts in scripts/ use to assemble a stick image without root.
#
# Do not run this directly: use container/run.sh, which passes the host
# UID/GID and mounts this repository at the same absolute path.

FROM debian:trixie

ARG DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential chrpath cpio debianutils diffstat file gawk gcc \
        git iputils-ping libacl1 lz4 locales python3 python3-git \
        python3-jinja2 python3-pexpect python3-pip python3-subunit socat \
        texinfo unzip wget xz-utils zstd \
        ca-certificates \
        dosfstools mtools fdisk e2fsprogs \
    && rm -rf /var/lib/apt/lists/*

RUN sed -i 's/^# *\(en_US.UTF-8 UTF-8\)/\1/' /etc/locale.gen && locale-gen
ENV LANG=en_US.UTF-8 \
    LC_ALL=en_US.UTF-8

# Build as a user whose UID/GID match the host user, so files written to the
# bind-mounted repository belong to that user.
ARG UID=1000
ARG GID=1000
RUN groupadd -o -g "${GID}" builder \
    && useradd -o -m -u "${UID}" -g "${GID}" -s /bin/bash builder

# Rootless Docker: container/run.sh starts as root and enters the builder
# identity through this helper (see its docstring).
COPY as-builder /usr/local/bin/as-builder

USER builder
