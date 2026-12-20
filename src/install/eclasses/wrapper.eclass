# Minimal wrapper for CIT ebuild builds.
make_wrapper() {
    local wrapper=$1 target=$2
    mkdir -p "${D%/}/usr/bin"
    cat > "${D%/}/usr/bin/${wrapper}" <<WRAPPER
#!/bin/sh
exec ${target} "\$@"
WRAPPER
    chmod 0755 "${D%/}/usr/bin/${wrapper}"
}
