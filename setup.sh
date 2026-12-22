# Set up the build environment of the installer kernel.
#
# Usage, from the top of this repository:
#     . ./setup.sh [build-dir]
#
# build-dir defaults to build. Its configuration comes from the templates in
# meta-sg-installer/conf/templates/default, used only when it has none yet.

TEMPLATECONF="$PWD/meta-sg-installer/conf/templates/default"
. sources/openembedded-core/oe-init-build-env "${1:-build}" || return 1
unset TEMPLATECONF
