#!/bin/sh
# gammity installer: downloads the latest release for this machine, verifies it and installs it
# as a systemd service.
#
#   curl -fsSL https://gammity.com/install.sh | sh
#
# Options (after `sh -s --`, for example `curl -fsSL https://gammity.com/install.sh | sh -s -- --no-service`):
#   --version X.Y.Z   install this release instead of the latest
#   --service         install the systemd service without asking
#   --no-service      only install the binary
#   --listen ADDR     dashboard/API address for a new config (default 0.0.0.0:8000)
#   --bin PATH        where the binary goes (default /usr/local/bin/gammity)
#
# The same can be set with GAMMITY_VERSION, GAMMITY_SERVICE (yes/no), GAMMITY_LISTEN and GAMMITY_BIN.
# Running it again upgrades the binary and restarts the service; an existing config is kept.
set -eu

REPO="fullstackstudio-org/gammity"
# Release signing key (packaging/minisign.pub, key id 1E578F6EED39E21A).
MINISIGN_KEY="RWQa4jntbo9XHh4Q5HpBBLIaB3T06TXwkgE7TTxAstR0p7GMjqSIZy4U"

VERSION="${GAMMITY_VERSION:-}"
SERVICE="${GAMMITY_SERVICE:-ask}"
LISTEN="${GAMMITY_LISTEN:-0.0.0.0:8000}"
BIN="${GAMMITY_BIN:-/usr/local/bin/gammity}"

say() { printf '%s\n' "$*"; }
fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
usage() {
    cat <<'USAGE'
Usage: curl -fsSL https://gammity.com/install.sh | sh -s -- [options]

  --version X.Y.Z   install this release instead of the latest
  --service         install the systemd service without asking
  --no-service      only install the binary
  --listen ADDR     dashboard/API address for a new config (default 0.0.0.0:8000)
  --bin PATH        where the binary goes (default /usr/local/bin/gammity)
USAGE
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version) [ $# -ge 2 ] || fail "--version needs a value"; VERSION="$2"; shift 2 ;;
        --version=*) VERSION="${1#*=}"; shift ;;
        --service) SERVICE=yes; shift ;;
        --no-service) SERVICE=no; shift ;;
        --listen) [ $# -ge 2 ] || fail "--listen needs a value"; LISTEN="$2"; shift 2 ;;
        --listen=*) LISTEN="${1#*=}"; shift ;;
        --bin) [ $# -ge 2 ] || fail "--bin needs a value"; BIN="$2"; shift 2 ;;
        --bin=*) BIN="${1#*=}"; shift ;;
        -h|--help) usage; exit 0 ;;
        *) fail "unknown option: $1" ;;
    esac
done
VERSION="${VERSION#v}"

[ "$(uname -s)" = "Linux" ] || fail "gammity runs on Linux only (this is $(uname -s))"

case "$(uname -m)" in
    x86_64|amd64) ARCH=x86_64 ;;
    aarch64|arm64) ARCH=aarch64 ;;
    *) fail "no gammity build for $(uname -m); x86_64 and aarch64 are supported" ;;
esac

if [ "$(id -u)" -ne 0 ]; then
    command -v sudo >/dev/null 2>&1 || fail "run this as root (sudo is not installed)"
    say "Root is needed to install into $(dirname "$BIN") and set up the service; asking sudo."
    SUDO="sudo"
else
    SUDO=""
fi

if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL --retry 3 -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -q -O "$2" "$1"; }
else
    fail "curl or wget is needed"
fi

if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
    fail "sha256sum is needed"
fi

if [ -n "$VERSION" ]; then
    BASE="https://github.com/$REPO/releases/download/v$VERSION"
    LABEL="gammity $VERSION"
else
    BASE="https://github.com/$REPO/releases/latest/download"
    LABEL="the latest gammity release"
fi
ASSET="gammity-$ARCH-linux-musl"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM

say "Downloading $LABEL for $ARCH..."
fetch "$BASE/$ASSET" "$TMP/gammity" || fail "download of $BASE/$ASSET failed"
fetch "$BASE/SHA256SUMS" "$TMP/SHA256SUMS" || fail "download of SHA256SUMS failed"

if command -v minisign >/dev/null 2>&1; then
    fetch "$BASE/SHA256SUMS.minisig" "$TMP/SHA256SUMS.minisig" || fail "download of SHA256SUMS.minisig failed"
    minisign -Vqm "$TMP/SHA256SUMS" -P "$MINISIGN_KEY" -x "$TMP/SHA256SUMS.minisig" \
        || fail "the signature of SHA256SUMS does not match the gammity release key"
    say "Signature of SHA256SUMS verified."
fi

expected="$(awk -v f="$ASSET" '$2 == f || $2 == "*" f { print $1 }' "$TMP/SHA256SUMS")"
[ -n "$expected" ] || fail "SHA256SUMS has no entry for $ASSET"
actual="$(sha256 "$TMP/gammity")"
[ "$expected" = "$actual" ] || fail "checksum mismatch for $ASSET (expected $expected, got $actual)"
say "Checksum verified."

chmod 0755 "$TMP/gammity"
installed="$("$TMP/gammity" version 2>/dev/null)" || fail "the downloaded binary does not run on this machine"

$SUDO mkdir -p "$(dirname "$BIN")"
# Copy next to the target and rename, so a running service never sees a half-written file.
$SUDO cp "$TMP/gammity" "$BIN.new"
$SUDO chmod 0755 "$BIN.new"
$SUDO mv -f "$BIN.new" "$BIN"
say "Installed $installed to $BIN."

if [ "$SERVICE" = "ask" ] && [ -f /etc/systemd/system/gammity.service ]; then
    # Already a service: an upgrade. `service install` keeps the config and restarts the unit.
    SERVICE=yes
fi

if [ "$SERVICE" = "ask" ]; then
    if ! command -v systemctl >/dev/null 2>&1 || [ ! -d /run/systemd/system ]; then
        SERVICE=no
        say "systemd is not running here; skipping the service. Start gammity with: $BIN run -c <config>"
    elif [ -r /dev/tty ] && ( : </dev/tty ) 2>/dev/null; then
        printf 'Install gammity as a systemd service (starts now and at boot)? [Y/n] '
        read -r answer </dev/tty || answer=""
        case "$answer" in
            [nN]*) SERVICE=no ;;
            *) SERVICE=yes ;;
        esac
    else
        SERVICE=yes
    fi
fi

case "$SERVICE" in
    yes|y|1|true)
        if ! "$BIN" service --help >/dev/null 2>&1; then
            fail "$installed has no 'service' command (added in 0.1.1); see https://gammity.com/docs/operations#installing-as-a-service"
        fi
        $SUDO "$BIN" service install --yes --bin "$BIN" --listen "$LISTEN"
        ;;
    *)
        say "Run '$SUDO${SUDO:+ }$BIN service install' later to set up the service."
        ;;
esac
