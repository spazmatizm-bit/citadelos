# CIT PKGBUILD environment.
#
# PKGBUILDs are bash scripts.  makepkg exposes these small helpers; CIT
# provides the same names so unmodified PKGBUILDs run.

msg()     { echo "==> $*"; }
msg2()    { echo "  -> $*"; }
warning() { echo "==> WARNING: $*" >&2; }
error()   { echo "==> ERROR: $*" >&2; }
cd_safe() {
    cd "$1" || { error "cd failed: $1"; exit 1; }
}
