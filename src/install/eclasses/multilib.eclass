# Minimal multilib for CIT ebuild builds.
get_libdir() { echo "${ABI_LIBDIR:-lib}"; }
get_abi_LIBDIR() { echo "${ABI_LIBDIR:-lib}"; }
multilib_is_native_abi() { return 0; }
multilib_native_use_enable() { use_enable "$@"; }
multilib_native_use_with() { use_with "$@"; }
multilib_native_usex() { usex "$@"; }
multilib_toolchain_setup() { :; }
