# Minimal toolchain-funcs for CIT ebuild builds.
tc-getCC()      { echo "${CC:-cc}"; }
tc-getCXX()     { echo "${CXX:-c++}"; }
tc-getCPP()     { echo "${CPP:-$(tc-getCC) -E}"; }
tc-getLD()      { echo "${LD:-ld}"; }
tc-getAR()      { echo "${AR:-ar}"; }
tc-getNM()      { echo "${NM:-nm}"; }
tc-getRANLIB()  { echo "${RANLIB:-ranlib}"; }
tc-getSTRIP()   { echo "${STRIP:-strip}"; }
tc-getOBJCOPY() { echo "${OBJCOPY:-objcopy}"; }
tc-getOBJDUMP() { echo "${OBJDUMP:-objdump}"; }
tc-getPKG_CONFIG() { echo "${PKG_CONFIG:-pkg-config}"; }
tc-getBUILD_CC()   { echo "${BUILD_CC:-cc}"; }
tc-getBUILD_CXX()  { echo "${BUILD_CXX:-c++}"; }
tc-getTARGET_CPP() { echo "${TARGET_CPP:-$(tc-getCC) -E}"; }

tc-export() {
    local v
    for v in "$@"; do
        eval "export $v=\$(tc-get$v)"
    done
}

tc-is-cross-compiler() { return 1; }
tc-endian() { echo little; }
tc-has-openmp() { return 1; }
tc-has-tls() { return 0; }
