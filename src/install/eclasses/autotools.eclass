# Minimal autotools for CIT ebuild builds.
eaclocal()    { aclocal "$@" || die "eaclocal failed"; }
eautoconf()   { autoconf "$@" || die "eautoconf failed"; }
eautoheader() { autoheader "$@" || die "eautoheader failed"; }
eautomake()   { automake --add-missing --copy "$@" || die "eautomake failed"; }
eautoreconf() { autoreconf -fi "$@" || die "eautoreconf failed"; }
eautopoint()  { autopoint "$@" || die "eautopoint failed"; }
