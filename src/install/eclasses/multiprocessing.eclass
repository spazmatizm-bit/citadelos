# Minimal multiprocessing for CIT ebuild builds.
makeopts_jobs() { nproc 2>/dev/null || echo 2; }
makeopts_loadavg() { echo 0; }
