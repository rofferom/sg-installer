#!/bin/bash
# Run a command (default: an interactive shell) in the Yocto build container.
#
# Usage: container/run.sh [command [args...]]
#
# - Builds the image from container/Dockerfile if needed (Docker's layer
#   cache makes re-runs cheap), with the calling user's UID/GID.
# - Bind-mounts this repository at the same absolute path: the build directory
#   contains absolute paths.
# - Starts in the current directory if it is inside the repository, else at its
#   top.
#
# Environment:
#   SG_IMAGE         image tag (default: sg-installer-build:trixie)
#   SG_EXTRA_MOUNTS  space-separated host directories mounted at the same path,
#                    e.g. a DL_DIR or an sstate mirror named in
#                    build/conf/site.conf. Append :ro for read-only.
set -euo pipefail

container_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(dirname "$container_dir")
image=${SG_IMAGE:-sg-installer-build:trixie}

mount_args=()
for mount in ${SG_EXTRA_MOUNTS:-}; do
    dir=${mount%:ro}
    if [ ! -d "$dir" ]; then
        echo "run.sh: SG_EXTRA_MOUNTS: $dir is not a directory" >&2
        exit 1
    fi
    mount_args+=(--volume "$dir:$mount")
done

case "$(pwd -P)/" in
    "$repo"/*) workdir=$(pwd -P) ;;
    *) workdir=$repo ;;
esac

docker build --quiet \
    --build-arg "UID=$(id -u)" --build-arg "GID=$(id -g)" \
    -t "$image" "$container_dir" >&2

tty_args=()
if [ -t 0 ] && [ -t 1 ]; then
    tty_args=(-it)
fi

# Rootless Docker maps the host user to root in the container, so the image's builder
# user cannot write to the repository, and BitBake refuses to run as root. Start as root
# and enter the builder identity through a nested user namespace (container/as-builder);
# creating it needs seccomp unconfined. With rootful Docker, run as builder directly.
user_args=()
cmd=("${@:-/bin/bash}")
if [[ "$(docker info --format '{{.SecurityOptions}}')" == *rootless* ]]; then
    echo "run.sh: rootless Docker: builder identity via a user namespace" >&2
    user_args=(--user 0 --security-opt seccomp=unconfined)
    cmd=(as-builder "$(id -u)" "$(id -g)" "${cmd[@]}")
fi

exec docker run --rm "${tty_args[@]}" \
    "${user_args[@]}" \
    --volume "$repo:$repo" \
    "${mount_args[@]}" \
    --workdir "$workdir" \
    --hostname sg-installer-build \
    "$image" "${cmd[@]}"
