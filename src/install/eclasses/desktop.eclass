# Minimal desktop for CIT ebuild builds.
make_desktop_entry() {
    local exec=$1 name=${2:-$1} icon=${3:-} type=${4:-Application}
    mkdir -p "${D%/}/usr/share/applications"
    cat > "${D%/}/usr/share/applications/${exec}.desktop" <<DESKTOP
[Desktop Entry]
Type=${type}
Name=${name}
Exec=${exec}
Icon=${icon}
DESKTOP
}
