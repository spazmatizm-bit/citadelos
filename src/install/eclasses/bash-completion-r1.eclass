# Minimal bash-completion-r1 for CIT ebuild builds.
dobashcompletion() {
    insinto /usr/share/bash-completion/completions
    doins "$@"
}
