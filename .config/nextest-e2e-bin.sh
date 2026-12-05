#!/bin/sh
# nextest setup script for the e2e tests: builds the `gammity` binary they start, in a target
# directory of its own, and points the e2e test processes at a snapshot of it (GAMMITY_E2E_BIN via
# NEXTEST_ENV), so they do not run cargo themselves. CARGO_TARGET_DIR is exported too, for the
# release-profile runs that still build per test process.
#
# Why not the normal target directory: `crates/gammity` has dev-dependencies that switch on test-only
# features (`test-faults`, `test-util`), so the `gammity` that its integration tests spawn (the cluster
# tests, for example, need the clock-skew and partition hooks) is not the binary a plain
# `cargo build -p gammity` produces, but both are written to `target/<profile>/gammity`. Sharing the
# directory made the two overwrite each other and the cluster tests then failed or passed depending on
# the order the tests ran in.
#
# Why a snapshot: `cargo build` deletes and re-copies `target/<profile>/gammity` on every run, even when
# nothing changed. On macOS Gatekeeper scans a new executable by path during its first exec (2 s or more
# under load); when the file is gone mid-scan it kills the process with SIGKILL before it writes a line.
# With every e2e test process running `cargo build -p gammity`, one test's build killed the gammity of
# other tests at startup, with an empty log. The snapshot is named after the size and mtime of the build
# and is never replaced once it exists (a hard link fails instead of replacing).
set -eu
dir="$PWD/target/e2e-bin"
CARGO_TARGET_DIR="$dir" "${CARGO:-cargo}" build -p gammity
built="$dir/debug/gammity"
case "$(uname -s)" in
Darwin) key=$(stat -f '%z-%Fm' "$built") ;;
*) key=$(stat -c '%s-%.9Y' "$built") ;;
esac
snap="$dir/debug/gammity-e2e-$key"
if [ ! -e "$snap" ]; then
    tmp="$dir/debug/.gammity-e2e-$key.tmp-$$"
    cp "$built" "$tmp"
    ln "$tmp" "$snap" 2>/dev/null || true
    rm -f "$tmp"
fi
# Keep the snapshot in use fresh; drop those of older builds no run used for two days.
touch "$snap"
find "$dir/debug" -maxdepth 1 -name 'gammity-e2e-*' -mtime +2 -exec rm -f {} + 2>/dev/null || true
{
    echo "CARGO_TARGET_DIR=$dir"
    echo "GAMMITY_E2E_BIN=$snap"
} >> "$NEXTEST_ENV"
