#!/usr/bin/env bash
# Prints the body of the `## [X.Y.Z] - YYYY-MM-DD` section of CHANGELOG.md (without the heading,
# leading and trailing blank lines trimmed). Exits non-zero when the section is missing or empty.
#
#   scripts/changelog-section.sh 1.2.3      # or v1.2.3
#   CHANGELOG=path/to/CHANGELOG.md scripts/changelog-section.sh 1.2.3
set -euo pipefail

if [ $# -ne 1 ] || [ -z "$1" ]; then
  echo "usage: $0 <version>" >&2
  exit 2
fi
version="${1#v}"
file="${CHANGELOG:-$(dirname "$0")/../CHANGELOG.md}"
if [ ! -f "$file" ]; then
  echo "error: $file does not exist" >&2
  exit 1
fi

body="$(awk -v ver="$version" '
  BEGIN { found = 0; n = 0 }
  /^## \[/ {
    if (found) exit
    head = "## [" ver "]"
    if (substr($0, 1, length(head)) == head) {
      rest = substr($0, length(head) + 1)
      if (rest ~ /^ - [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9][[:space:]]*$/) { found = 1; next }
    }
  }
  # Link reference definitions at the end of the file belong to no section.
  found && /^\[[^]]+\]: / { exit }
  found { lines[++n] = $0 }
  END {
    first = 1; while (first <= n && lines[first] ~ /^[[:space:]]*$/) first++
    last = n; while (last >= first && lines[last] ~ /^[[:space:]]*$/) last--
    for (i = first; i <= last; i++) print lines[i]
  }
' "$file")"

if [ -z "$body" ]; then
  echo "error: CHANGELOG.md has no non-empty section '## [$version] - YYYY-MM-DD'" >&2
  exit 1
fi
printf '%s\n' "$body"
