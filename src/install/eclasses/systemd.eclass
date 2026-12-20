# Minimal systemd for CIT ebuild builds.
systemd_dounit() { insinto /usr/lib/systemd/system; doins "$@"; }
systemd_newunit() { insinto /usr/lib/systemd/system; newins "$@"; }
systemd_douserunit() { insinto /usr/lib/systemd/user; doins "$@"; }
systemd_enable_service() { :; }
systemd_install_serviced() { :; }
systemd_redirect() { :; }
