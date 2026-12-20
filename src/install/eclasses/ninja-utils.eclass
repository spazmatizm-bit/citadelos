# Minimal ninja-utils for CIT ebuild builds.
eninja() {
    ninja -C "${BUILD_DIR:-${WORKDIR}/build}" "$@" || die "ninja failed"
}
