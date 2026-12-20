# Minimal meson for CIT ebuild builds.
meson_src_configure() {
    CIT_BUILD_SYSTEM=meson
    MESON_BUILD_DIR=${MESON_BUILD_DIR:-${WORKDIR}/build}
    meson setup "${MESON_BUILD_DIR}" "${S}" \
        --prefix=/usr --libdir="$(get_libdir)" --buildtype=release "$@" \
        || die "meson configure failed"
}
meson_src_compile() {
    ninja -C "${MESON_BUILD_DIR}" || die "meson build failed"
}
meson_src_install() {
    DESTDIR="${D}" ninja -C "${MESON_BUILD_DIR}" install || die "meson install failed"
}
