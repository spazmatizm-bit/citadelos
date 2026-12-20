# Minimal cmake for CIT ebuild builds.
cmake_src_configure() {
    CIT_BUILD_SYSTEM=cmake
    CMAKE_BUILD_DIR=${CMAKE_BUILD_DIR:-${WORKDIR}/build}
    cmake -S "${S}" -B "${CMAKE_BUILD_DIR}" \
        -DCMAKE_INSTALL_PREFIX="${EPREFIX:-}/usr" \
        -DCMAKE_INSTALL_LIBDIR="${EPREFIX:-}/usr/$(get_libdir)" \
        -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_INSTALL_DO_STRIP=OFF \
        "$@" || die "cmake configure failed"
}
cmake_src_compile() {
    cmake --build "${CMAKE_BUILD_DIR}" --parallel "$(nproc 2>/dev/null || echo 2)" || die "cmake build failed"
}
cmake_src_install() {
    DESTDIR="${D}" cmake --install "${CMAKE_BUILD_DIR}" || die "cmake install failed"
}
cmake-utils_src_configure() { cmake_src_configure "$@"; }
cmake-utils_src_compile()   { cmake_src_compile "$@"; }
cmake-utils_src_install()   { cmake_src_install "$@"; }
