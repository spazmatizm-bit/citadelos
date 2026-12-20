# CIT ebuild environment.
#
# This file is sourced by the generated build driver and by generated
# pkg_* hooks.  It provides the Portage helper vocabulary that ebuilds
# expect, without requiring Portage itself.

# ── output ──────────────────────────────────────────────────────────────────
einfo()  { echo " * $*"; }
elog()   { echo " * $*"; }
ewarn()  { echo " * $*" >&2; }
eerror() { echo " * $*" >&2; }
ebegin() { printf ' * %s ... ' "$*"; }
eend()   { local r=${1:-0}; if [ "$r" -eq 0 ]; then echo "ok"; else echo "failed"; fi; return "$r"; }
die()    { eerror "$*"; exit 1; }
nonfatal() { "$@" || true; }
assert() { "$@" || die "assert failed: $*"; }
debug-print() { :; }
debug-print-function() { :; }

# ── USE flags ───────────────────────────────────────────────────────────────
use() {
    case " ${USE:-} " in
        *" $1 "*) return 0 ;;
    esac
    return 1
}
usev() { use "$1" && echo "$1"; }
useq() { use "$1"; }
usex() { if use "$1"; then echo "${2-yes}"; else echo "${3-no}"; fi; }
use_enable() {
    local flag=$1; shift
    local opt=${1:-$flag}
    if use "$flag"; then echo "--enable-${opt}"; else echo "--disable-${opt}"; fi
}
use_with() {
    local flag=$1; shift
    local opt=${1:-$flag}
    if use "$flag"; then echo "--with-${opt}"; else echo "--without-${opt}"; fi
}

has() {
    local needle=$1; shift
    local x
    for x in "$@"; do [ "$x" = "$needle" ] && return 0; done
    return 1
}
hasv() { has "$1" "${@:2}" && echo "$1"; }
hasq() { has "$@"; }
in_iuse() { has "$1" ${IUSE:-}; }

# ── directory helpers ───────────────────────────────────────────────────────
dodir() {
    local d
    for d in "$@"; do
        mkdir -p "${D%/}/${d#/}" || die "dodir failed: $d"
    done
}
keepdir() { dodir "$@"; }
insinto() { INSDESTTREE=${1#/}; }
exeinto() { EXEDESTTREE=${1#/}; }
docinto() { DOCDESTTREE=${1#/}; }
diropts() { :; }
exeopts() { :; }
insopts() { :; }
libopts() { :; }

# ── file installation ───────────────────────────────────────────────────────
_install_one() {
    local mode=$1 src=$2 dest=$3
    install -D -m"$mode" "$src" "${D%/}/${dest#/}" || die "install failed: $src -> $dest"
}
doins() {
    local f
    for f in "$@"; do
        _install_one "${INSMODE:-0644}" "$f" "${INSDESTTREE:-}/${f##*/}"
    done
}
newins() { _install_one "${INSMODE:-0644}" "$1" "${INSDESTTREE:-}/$2"; }
doexe() {
    local f
    for f in "$@"; do
        _install_one "${EXEMODE:-0755}" "$f" "${EXEDESTTREE:-}/${f##*/}"
    done
}
newexe() { _install_one "${EXEMODE:-0755}" "$1" "${EXEDESTTREE:-}/$2"; }
dobin()  { exeinto usr/bin;  doexe "$@"; }
dosbin() { exeinto usr/sbin; doexe "$@"; }
newbin()  { exeinto usr/bin;  newexe "$@"; }
newsbin() { exeinto usr/sbin; newexe "$@"; }
dolib()   { exeinto "usr/$(get_libdir)"; doexe "$@"; }
dolib.a() { insinto "usr/$(get_libdir)"; doins "$@"; }
dolib.so() { exeinto "usr/$(get_libdir)"; doexe "$@"; }
newlib()   { exeinto "usr/$(get_libdir)"; newexe "$@"; }
newlib.a() { insinto "usr/$(get_libdir)"; newins "$@"; }
newlib.so() { exeinto "usr/$(get_libdir)"; newexe "$@"; }

dodoc() {
    local docdir="usr/share/doc/${PF:-${PN:-pkg}}${DOCDESTTREE:+/$DOCDESTTREE}"
    local f
    for f in "$@"; do
        _install_one 0644 "$f" "$docdir/${f##*/}"
    done
}
newdoc() {
    local docdir="usr/share/doc/${PF:-${PN:-pkg}}${DOCDESTTREE:+/$DOCDESTTREE}"
    _install_one 0644 "$1" "$docdir/$2"
}
dohtml() {
    local docdir="usr/share/doc/${PF:-${PN:-pkg}}/html"
    local f
    for f in "$@"; do _install_one 0644 "$f" "$docdir/${f##*/}"; done
}
doman() {
    local f sec
    for f in "$@"; do
        sec=${f##*.}
        case "$sec" in
            [0-9]|n|l) ;;
            *) sec=1 ;;
        esac
        _install_one 0644 "$f" "usr/share/man/man${sec}/${f##*/}"
    done
}
newman() {
    local sec=${2##*.}
    _install_one 0644 "$1" "usr/share/man/man${sec}/$2"
}
doinfo() {
    local f
    for f in "$@"; do _install_one 0644 "$f" "usr/share/info/${f##*/}"; done
}
dosym() {
    local target=$1 link=${2#/}
    mkdir -p "${D%/}/$(dirname "$link")" || die "dosym failed: $link"
    ln -sfn "$target" "${D%/}/$link" || die "dosym failed: $link -> $target"
}
docompress() { :; }
domo() {
    local f
    for f in "$@"; do
        local lang=${f##*/}
        lang=${lang%%.*}
        _install_one 0644 "$f" "usr/share/locale/${lang}/LC_MESSAGES/${PN:-pkg}.mo"
    done
}
doheader() {
    local f
    for f in "$@"; do _install_one 0644 "$f" "usr/include/${f##*/}"; done
}

fperms() {
    local mode=$1; shift
    local f
    for f in "$@"; do chmod "$mode" "${D%/}/${f#/}" 2>/dev/null || true; done
}
fowners() {
    local owner=$1; shift
    local f
    for f in "$@"; do chown "$owner" "${D%/}/${f#/}" 2>/dev/null || true; done
}

# ── build helpers ───────────────────────────────────────────────────────────
get_libdir() { echo "${ABI_LIBDIR:-lib}"; }

econf() {
    CIT_BUILD_SYSTEM=autotools
    local args=(
        --prefix="${EPREFIX:-}/usr"
        --build="${CBUILD:-$(uname -m)-pc-linux-gnu}"
        --host="${CHOST:-$(uname -m)-pc-linux-gnu}"
        --mandir="${EPREFIX:-}/usr/share/man"
        --infodir="${EPREFIX:-}/usr/share/info"
        --datadir="${EPREFIX:-}/usr/share"
        --sysconfdir="${EPREFIX:-}/etc"
        --localstatedir="${EPREFIX:-}/var"
        --libdir="${EPREFIX:-}/usr/$(get_libdir)"
        --disable-dependency-tracking
    )
    ./configure "${args[@]}" "$@" || die "econf failed"
}

emake() {
    local jobs=${MAKEOPTS:-}
    if [ -z "$jobs" ]; then
        jobs="-j$(nproc 2>/dev/null || echo 2)"
    fi
    # shellcheck disable=SC2086
    make ${jobs} "$@" || die "emake failed"
}

einstall() { emake DESTDIR="${D}" "$@" install; }

# ── source fetching / unpacking ─────────────────────────────────────────────
unpack() {
    local f src
    for f in "$@"; do
        src="${DISTDIR}/${f##*/}"
        [ -e "$src" ] || src="$f"
        case "$src" in
            *.tar.gz|*.tgz)      tar -xzf "$src" -C "$WORKDIR" || die "unpack failed: $src" ;;
            *.tar.bz2|*.tbz2)    tar -xjf "$src" -C "$WORKDIR" || die "unpack failed: $src" ;;
            *.tar.xz|*.txz)      tar -xJf "$src" -C "$WORKDIR" || die "unpack failed: $src" ;;
            *.tar.zst|*.tzst)    tar --zstd -xf "$src" -C "$WORKDIR" || die "unpack failed: $src" ;;
            *.zip)               unzip -q "$src" -d "$WORKDIR" || die "unpack failed: $src" ;;
            *.tar)               tar -xf "$src" -C "$WORKDIR" || die "unpack failed: $src" ;;
            *.gz)                gzip -dc "$src" > "$WORKDIR/${f##*/}" || die "unpack failed: $src" ;;
            *)                   cp -a "$src" "$WORKDIR/" || die "unpack failed: $src" ;;
        esac
    done
}

src_uri_names() {
    local -a tokens
    read -r -a tokens <<< "${SRC_URI:-}"
    local i=0 n=${#tokens[@]} name
    while [ $i -lt $n ]; do
        local t=${tokens[$i]}
        case "$t" in
            "("|")"|"||"|"->"|*\?) i=$((i+1)); continue ;;
        esac
        name=${t##*/}
        if [ $((i+1)) -lt $n ] && [ "${tokens[$((i+1))]}" = "->" ]; then
            name=${tokens[$((i+2))]}; i=$((i+3))
        else
            i=$((i+1))
        fi
        echo "$name"
    done
}

src_uri_fetch() {
    mkdir -p "$DISTDIR" "$WORKDIR" || die "cannot create build directories"
    local -a tokens
    read -r -a tokens <<< "${SRC_URI:-}"
    local i=0 n=${#tokens[@]}
    while [ $i -lt $n ]; do
        local t=${tokens[$i]}
        case "$t" in
            "("|")"|"||"|"->"|*\?) i=$((i+1)); continue ;;
        esac
        local url=$t name=${t##*/}
        if [ $((i+1)) -lt $n ] && [ "${tokens[$((i+1))]}" = "->" ]; then
            name=${tokens[$((i+2))]}; i=$((i+3))
        else
            i=$((i+1))
        fi
        [ -n "$url" ] || continue
        case "$url" in
            git+*)
                local repo=${url#git+}
                if [ ! -d "$WORKDIR/$name" ]; then
                    git clone --depth 1 "$repo" "$WORKDIR/$name" || die "git clone failed: $repo"
                fi
                ;;
            file://*)
                local src=${url#file://}
                cp -a "$src" "$DISTDIR/$name" || die "copy failed: $src"
                unpack "$name"
                ;;
            http://*|https://*|ftp://*)
                if [ ! -f "$DISTDIR/$name" ]; then
                    curl -fL --retry 3 -o "$DISTDIR/$name" "$url" || die "download failed: $url"
                fi
                unpack "$name"
                ;;
            mirror://*)
                local path=${url#mirror://*/}
                local mirror="https://distfiles.gentoo.org"
                if [ ! -f "$DISTDIR/$name" ]; then
                    curl -fL --retry 3 -o "$DISTDIR/$name" "$mirror/$path" || die "download failed: $url"
                fi
                unpack "$name"
                ;;
            *)
                [ -e "$url" ] && unpack "$url"
                ;;
        esac
    done
}

eapply_user() { :; }
eapply() {
    local p
    for p in "$@"; do
        patch -p1 < "$p" || die "eapply failed: $p"
    done
}

# ── default phases ──────────────────────────────────────────────────────────
default_pkg_setup() { :; }

default_src_unpack() {
    src_uri_fetch
    if [ ! -d "${S}" ]; then
        local d
        for d in "${WORKDIR}"/*; do
            if [ -d "$d" ]; then S=$d; break; fi
        done
    fi
}

default_src_prepare() { eapply_user; }

default_src_configure() {
    if [ -f "${S}/CMakeLists.txt" ]; then
        CIT_BUILD_SYSTEM=cmake
        cmake_src_configure
    elif [ -f "${S}/meson.build" ]; then
        CIT_BUILD_SYSTEM=meson
        meson_src_configure
    elif [ -x "${S}/configure" ] || [ -f "${S}/configure" ]; then
        CIT_BUILD_SYSTEM=autotools
        econf
    else
        CIT_BUILD_SYSTEM=make
    fi
}

default_src_compile() {
    case "${CIT_BUILD_SYSTEM:-make}" in
        cmake) cmake_src_compile ;;
        meson) meson_src_compile ;;
        *)
            if [ -f Makefile ] || [ -f GNUmakefile ] || [ -f makefile ]; then
                emake
            fi
            ;;
    esac
}

default_src_install() {
    mkdir -p "${D}"
    case "${CIT_BUILD_SYSTEM:-make}" in
        cmake) cmake_src_install ;;
        meson) meson_src_install ;;
        *)
            if [ -f Makefile ] || [ -f GNUmakefile ] || [ -f makefile ]; then
                emake install DESTDIR="${D}"
            fi
            ;;
    esac
}

default() { "default_$1"; }

# ── eclasses ────────────────────────────────────────────────────────────────
inherit() {
    local e f
    for e in "$@"; do
        f="${ECLASSDIR:-}/${e}.eclass"
        if [ ! -f "$f" ]; then
            if [ -n "${CIT_ECLASSDIR:-}" ] && [ -f "${CIT_ECLASSDIR}/${e}.eclass" ]; then
                f="${CIT_ECLASSDIR}/${e}.eclass"
            else
                die "eclass not found: $e (pass --eclass-dir or set ECLASSDIR)"
            fi
        fi
        [ -n "${CIT_META:-}" ] && echo "$e" >> "${CIT_META}/eclasses"
        # shellcheck disable=SC1090
        source "$f" || die "failed to source eclass: $e"
    done
}

EXPORT_FUNCTIONS() {
    local phase
    for phase in "$@"; do
        eval "${phase}() { ${PN}_${phase} \"\$@\"; }"
    done
}

# ── package queries ─────────────────────────────────────────────────────────
_clean_atom() {
    local a=$1
    a=${a#*/}
    a=${a%%[:[]*}
    a=${a#\=}
    a=${a#\>}
    a=${a#\<}
    echo "$a"
}
has_version() {
    local a
    a=$(_clean_atom "$1")
    "${CIT_BIN:-cit}" __compat dpkg-query -W -f='${Status}' "$a" 2>/dev/null \
        | grep -q "install ok installed"
}
best_version() {
    local a
    a=$(_clean_atom "$1")
    "${CIT_BIN:-cit}" __compat dpkg-query -W -f='${Version}' "$a" 2>/dev/null
}

# ── phase driver ────────────────────────────────────────────────────────────
run_phase() {
    local phase=$1
    if declare -F "$phase" >/dev/null; then
        ( set -e; "$phase" )
    else
        "default_$phase"
    fi
}
