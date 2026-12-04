#!/bin/bash
# Runs gammity's ffmpeg-dependent tests against the distribution ffmpeg of other releases, without
# installing those releases: one minimal chroot per release (debootstrap from the official Ubuntu and
# Debian mirrors, then `apt install ffmpeg` inside), and a pair of wrapper scripts `ffmpeg` and `ffprobe`
# that run the chroot's binaries. The tests stay on the host and put the wrapper directory first in PATH, so
# both gammity and the tests' own ffmpeg calls use the release under test. The chroots see /tmp and the
# source tree at the same path as the host, so sockets and files are shared.
#
#   sudo scripts/ffmpeg-compat.sh setup      # debootstrap + ffmpeg in every chroot (needs debootstrap)
#   sudo scripts/ffmpeg-compat.sh up         # bind mounts and wrappers
#   scripts/ffmpeg-compat.sh run ubuntu2204 -E 'binary_id(gammity::transcode_stream)'
#   sudo scripts/ffmpeg-compat.sh down       # unmount (always do this before deleting a chroot)
#   sudo scripts/ffmpeg-compat.sh remove     # down, then delete the chroots and wrappers
#
# Linux only, root for setup/up/down/remove. NVENC and the other hardware paths cannot be tested this way
# (no GPU in a chroot). Results of the runs are recorded in docs/compatibility.md.
set -u
ROOT=${COMPAT_ROOT:-/opt/compat-chroots}
WRAP=${COMPAT_WRAP:-/opt/compat-wrap}
SRC=$(cd "$(dirname "$0")/.." && pwd)
UBUNTU=http://archive.ubuntu.com/ubuntu
DEBIAN=http://deb.debian.org/debian
# name suite mirror
RELEASES=(
  "ubuntu2004 focal $UBUNTU"
  "ubuntu2204 jammy $UBUNTU"
  "ubuntu2404 noble $UBUNTU"
  "debian11 bullseye $DEBIAN"
  "debian12 bookworm $DEBIAN"
  "debian13 trixie $DEBIAN"
)

setup() {
  mkdir -p "$ROOT"
  for r in "${RELEASES[@]}"; do
    read -r name suite mirror <<<"$r"
    [ -x "$ROOT/$name/usr/bin/ffmpeg" ] && { echo "$name: present"; continue; }
    rm -rf "${ROOT:?}/$name"
    echo "== $name ($suite)"
    debootstrap --components=main,universe --variant=minbase "$suite" "$ROOT/$name" "$mirror" \
      >"$ROOT/$name.debootstrap.log" 2>&1 || { echo "$name: debootstrap failed"; continue; }
    chroot "$ROOT/$name" apt-get update >"$ROOT/$name.apt.log" 2>&1
    chroot "$ROOT/$name" env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ffmpeg \
      >>"$ROOT/$name.apt.log" 2>&1 || { echo "$name: installing ffmpeg failed"; continue; }
    echo "$name: $(chroot "$ROOT/$name" ffmpeg -version | head -1)"
  done
}

up() {
  for d in "$ROOT"/*/; do
    name=$(basename "$d")
    [ -x "$d/usr/bin/ffmpeg" ] || continue
    mkdir -p "$d/proc" "$d/dev" "$d/tmp" "$d$SRC" "$WRAP/$name"
    mountpoint -q "$d/proc" || mount -t proc proc "$d/proc"
    mountpoint -q "$d/dev" || mount --bind /dev "$d/dev"
    mountpoint -q "$d/tmp" || mount --bind /tmp "$d/tmp"
    mountpoint -q "$d$SRC" || mount --bind "$SRC" "$d$SRC"
    for tool in ffmpeg ffprobe; do
      # exec keeps the process id, so the tests can signal and wait for it as for a real ffmpeg
      printf '#!/bin/sh\nexec chroot %s /bin/sh -c '\''cd "$1" 2>/dev/null; shift; exec /usr/bin/%s "$@"'\'' sh "$PWD" "$@"\n' \
        "$d" "$tool" >"$WRAP/$name/$tool"
      chmod +x "$WRAP/$name/$tool"
    done
    echo "$name: $("$WRAP/$name/ffmpeg" -version | head -1)"
  done
}

down() {
  for d in "$ROOT"/*/; do
    for m in "$d$SRC" "$d/tmp" "$d/dev" "$d/proc"; do
      mountpoint -q "$m" && umount "$m"
    done
  done
  if mount | grep -q "$ROOT"; then echo "still mounted:"; mount | grep "$ROOT"; return 1; fi
  echo "no mounts left"
}

run() {
  variant=$1; shift
  [ -d "$WRAP/$variant" ] || { echo "no wrapper for $variant (run 'up' first)"; exit 1; }
  cd "$SRC" || exit 1
  PATH="$WRAP/$variant:$PATH" E2E_REQUIRE=ffmpeg,ffprobe TMPDIR=/tmp \
    cargo nextest run --workspace --profile full --no-fail-fast --retries 0 "$@"
}

case "${1:-}" in
  setup) setup ;;
  up) up ;;
  down) down ;;
  run) shift; run "$@" ;;
  remove)
    down || exit 1
    rm -rf "${ROOT:?}" "${WRAP:?}" ;;
  *) sed -n 2,19p "$0"; exit 1 ;;
esac
