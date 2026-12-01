#!/usr/bin/env python3
"""Check the markdown under docs/ (and README.md): relative links, anchors and the website authoring markers.

Usage: scripts/check-docs-links.py [path ...]     (default: README.md and every docs/**/*.md)

Checks:
  * every relative link points to an existing file or directory;
  * every `#anchor` matches a heading of the target file (GitHub slug rules, duplicates get -1, -2, ...);
  * duplicate heading slugs inside one file are reported as warnings (their anchors get -1, -2, ...);
  * `> [!KIND]` callouts use one of NOTE, TIP, IMPORTANT, WARNING, CAUTION;
  * `<!-- steps -->` is directly followed by an ordered list;
  * a fenced block with the info string `endpoint` holds only `METHOD /path` lines.

Exit code 0 when everything is fine, 1 when something is reported.
"""
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CALLOUTS = {"NOTE", "TIP", "IMPORTANT", "WARNING", "CAUTION"}
METHODS = {"GET", "POST", "PUT", "PATCH", "DELETE"}

FENCE = re.compile(r"^(\s*)(`{3,}|~{3,})(.*)$")
HEADING = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
LINK = re.compile(r"(?<!\!)\[(?:[^\]\\]|\\.)*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")
IMAGE = re.compile(r"!\[(?:[^\]\\]|\\.)*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")


def slug(text):
    """GitHub-style heading slug."""
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", text)  # links keep their text
    text = text.replace("`", "")
    text = re.sub(r"<[^>]+>", "", text)
    text = text.strip().lower()
    text = re.sub(r"[^\w\- ]", "", text, flags=re.UNICODE)
    return text.replace(" ", "-")


def scan(path):
    """Returns (headings, links, problems) of one file, ignoring fenced code."""
    headings = []
    links = []
    problems = []
    lines = open(path, encoding="utf-8").read().split("\n")
    in_fence = None
    fence_info = ""
    fence_start = 0
    endpoint_lines = []
    for n, line in enumerate(lines, 1):
        m = FENCE.match(line)
        if m:
            marker, info = m.group(2), m.group(3).strip()
            if in_fence is None:
                in_fence = marker[0] * len(marker)
                fence_info = info
                fence_start = n
                endpoint_lines = []
            elif marker.startswith(in_fence) and not info:
                if fence_info.split(" ")[0] == "endpoint":
                    if not endpoint_lines:
                        problems.append((n, "empty endpoint block"))
                    for el in endpoint_lines:
                        parts = el.split()
                        if len(parts) != 2 or parts[0] not in METHODS or not parts[1].startswith("/"):
                            problems.append((fence_start, "bad endpoint line: " + el))
                in_fence = None
            continue
        if in_fence is not None:
            if fence_info.split(" ")[0] == "endpoint" and line.strip():
                endpoint_lines.append(line.strip())
            continue
        h = HEADING.match(line)
        if h:
            headings.append((n, slug(h.group(2))))
        stripped = re.sub(r"`[^`]*`", "", line)  # links inside inline code are not links
        for lm in LINK.finditer(stripped):
            links.append((n, lm.group(1)))
        for lm in IMAGE.finditer(stripped):
            links.append((n, lm.group(1)))
        cm = re.match(r"^\s*>\s*\[!([A-Za-z]+)\]\s*$", line)
        if cm and cm.group(1) not in CALLOUTS:
            problems.append((n, "unknown callout kind: " + cm.group(1)))
        if line.strip() == "<!-- steps -->":
            nxt = lines[n] if n < len(lines) else ""
            if not re.match(r"^\s*\d+[.)]\s", nxt):
                problems.append((n, "<!-- steps --> is not followed by an ordered list"))
    return headings, links, problems


def anchors_of(headings):
    seen = {}
    out = set()
    dups = []
    for n, s in headings:
        if s in seen:
            seen[s] += 1
            dups.append((n, s))
            out.add("%s-%d" % (s, seen[s]))
        else:
            seen[s] = 0
            out.add(s)
    return out, dups


def collect(paths):
    files = []
    for p in paths:
        p = os.path.join(ROOT, p) if not os.path.isabs(p) else p
        if os.path.isdir(p):
            for dirpath, _, names in os.walk(p):
                if "node_modules" in dirpath or os.sep + "research" + os.sep in dirpath + os.sep and False:
                    continue
                for name in sorted(names):
                    if name.endswith(".md"):
                        files.append(os.path.join(dirpath, name))
        else:
            files.append(p)
    return sorted(set(files))


def main():
    args = sys.argv[1:] or ["README.md", "docs"]
    files = collect(args)
    cache = {}

    def info(path):
        if path not in cache:
            cache[path] = scan(path)
        return cache[path]

    bad = 0
    for path in files:
        headings, links, problems = info(path)
        rel = os.path.relpath(path, ROOT)
        _, dups = anchors_of(headings)
        for n, s in dups:
            print("%s:%d: warning: duplicate heading anchor: #%s" % (rel, n, s))
        for n, msg in problems:
            print("%s:%d: %s" % (rel, n, msg))
            bad += 1
        for n, target in links:
            if re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*:", target) or target.startswith("//"):
                continue  # http(s), mailto, ...
            file_part, _, anchor = target.partition("#")
            dest = path if not file_part else os.path.normpath(os.path.join(os.path.dirname(path), file_part))
            if file_part and not os.path.exists(dest):
                print("%s:%d: broken link: %s" % (rel, n, target))
                bad += 1
                continue
            if anchor:
                if os.path.isdir(dest) or not dest.endswith(".md"):
                    continue
                dest_anchors, _ = anchors_of(info(dest)[0])
                if anchor.lower() not in dest_anchors:
                    print("%s:%d: broken anchor: %s" % (rel, n, target))
                    bad += 1
    print("%d files checked, %d problem(s)" % (len(files), bad))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
