# Minimal xdg for CIT ebuild builds.
xdg_icon() {
    local size=$1; shift
    insinto "/usr/share/icons/hicolor/${size}x${size}/apps"
    doins "$@"
}
