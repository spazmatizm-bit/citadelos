# Minimal flag-o-matic for CIT ebuild builds.
append-flags() {
    export CFLAGS="${CFLAGS:-} $*"
    export CXXFLAGS="${CXXFLAGS:-} $*"
}
append-cflags() { export CFLAGS="${CFLAGS:-} $*"; }
append-cxxflags() { export CXXFLAGS="${CXXFLAGS:-} $*"; }
append-cppflags() { export CPPFLAGS="${CPPFLAGS:-} $*"; }
append-ldflags() { export LDFLAGS="${LDFLAGS:-} $*"; }

filter-flags() {
    local f
    for f in "$@"; do
        CFLAGS=$(echo " ${CFLAGS:-} " | sed "s| $f | |g")
        CXXFLAGS=$(echo " ${CXXFLAGS:-} " | sed "s| $f | |g")
    done
    export CFLAGS CXXFLAGS
}
filter-ldflags() {
    local f
    for f in "$@"; do
        LDFLAGS=$(echo " ${LDFLAGS:-} " | sed "s| $f | |g")
    done
    export LDFLAGS
}
replace-flags() {
    local old=$1 new=$2
    CFLAGS=$(echo " ${CFLAGS:-} " | sed "s| $old | $new |g")
    CXXFLAGS=$(echo " ${CXXFLAGS:-} " | sed "s| $old | $new |g")
    export CFLAGS CXXFLAGS
}
strip-flags() {
    export CFLAGS="-O2"
    export CXXFLAGS="-O2"
}
is-flag() { case " ${CFLAGS:-} " in *" $1 "*) return 0 ;; esac; return 1; }
is-ldflag() { case " ${LDFLAGS:-} " in *" $1 "*) return 0 ;; esac; return 1; }
