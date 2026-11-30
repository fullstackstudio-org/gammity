#!/bin/sh
# nextest setup script for the e2e tests: builds the `gammity` binary they start, in a target
# directory of its own, and points the e2e test processes at it (CARGO_TARGET_DIR via NEXTEST_ENV).
#
# Why not the normal target directory: `crates/gammity` has dev-dependencies that switch on test-only
# features (`test-faults`, `test-util`), so the `gammity` that its integration tests spawn (the cluster
# tests, for example, need the clock-skew and partition hooks) is not the binary a plain
# `cargo build -p gammity` produces, but both are written to `target/<profile>/gammity`. The e2e harness
# runs `cargo build -p gammity` itself; sharing the directory made the two overwrite each other and the
# cluster tests then failed or passed depending on the order the tests ran in.
set -eu
dir="$PWD/target/e2e-bin"
CARGO_TARGET_DIR="$dir" "${CARGO:-cargo}" build -p gammity
echo "CARGO_TARGET_DIR=$dir" >> "$NEXTEST_ENV"
