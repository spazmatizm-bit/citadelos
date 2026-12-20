# Minimal tmpfiles for CIT ebuild builds.
dotmpfiles() { insinto /usr/lib/tmpfiles.d; doins "$@"; }
newtmpfiles() { insinto /usr/lib/tmpfiles.d; newins "$@"; }
