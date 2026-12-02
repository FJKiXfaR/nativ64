#!/usr/bin/env python3
"""Merge discipline: what did upstream change, what did we change, and did a merge eat our work?

`work` merges `origin/main` (an independent implementation of the same emulator) again and
again. A merge that resolves a conflict by taking one side's file wholesale silently deletes
the other side's work, so three things are checked here:

    tools/merge_audit.py review [--base BASE]
        What each side did since the merge base (`BASE` defaults to
        `git merge-base work origin/main`): our commits, upstream's commits, and the files both
        sides touched -- the only files a merge can conflict on. Run this before merging.

    tools/merge_audit.py lost [--out FILE]
        Which names our own commits added and no merge on the first-parent chain kept. Each is a
        feature that has to come back as a *new* commit (history is never rewritten).

    tools/merge_audit.py check --since COMMIT
        The names a merge in `COMMIT..work` dropped. Exit status 1 when any went missing, so a
        post-merge hook stops before pushing.

The names audited are the distinctive ones our commits added: `fn name`, `enum Name` and long
string literals (error messages and format strings).
"""

import argparse
import re
import subprocess
import sys

AUTHOR = "FJKiXfaR"


def git(*args: str) -> str:
    r = subprocess.run(["git", *args], capture_output=True)
    if r.returncode not in (0, 1):
        sys.exit(f"git {' '.join(args)} failed: {r.stderr.decode()[:400]}")
    return r.stdout.decode("utf-8", "replace")


def our_symbols(author: str) -> dict[str, dict]:
    """The distinctive names our non-merge commits added, first commit wins."""
    out: dict[str, dict] = {}
    log = git("log", "--no-merges", "--author", author, "--format=%H%x09%s", "work")
    for line in log.splitlines():
        if "\t" not in line:
            continue
        commit, subject = line.split("\t", 1)
        diff = git("show", "--format=", "--unified=0", commit)
        file = ""
        for ln in diff.splitlines():
            if ln.startswith("+++ b/"):
                file = ln[6:]
                continue
            if not ln.startswith("+"):
                continue
            text = ln[1:]
            names: list[str] = []
            m = re.search(r"\bfn\s+([a-zA-Z_]\w*)\s*[(<]", text)
            if m:
                names.append(f"fn {m.group(1)}")
            m = re.search(r"\b(?:pub\s+)?enum\s+([A-Za-z_]\w*)", text)
            if m:
                names.append(f"enum {m.group(1)}")
            names.extend(re.findall(r'"([^"\\]{24,})"', text))
            for name in names:
                out.setdefault(name, {"commit": commit[:8], "subject": subject[:70], "file": file})
    return out


def matches(rev: str, patterns: list[str], paths: list[str] | None = None) -> set[str]:
    """The patterns some file of `rev` (optionally only `paths`) contains."""
    if not patterns:
        return set()
    with open("/tmp/merge-audit-patterns", "w") as f:
        f.write("\n".join(patterns) + "\n")
    args = ["grep", "-F", "-o", "-f", "/tmp/merge-audit-patterns", rev]
    if paths:
        args += ["--", *paths]
    out = git(*args)
    found = set()
    for line in out.splitlines():
        # <rev>:<path>:<matched text>, and no path holds a colon on these trees
        parts = line.split(":", 2)
        if len(parts) == 3:
            found.add(parts[2])
    return found


def merges(since: str | None) -> list[str]:
    revs = git("rev-list", "--first-parent", "--merges", "--reverse", "work").split()
    if since:
        keep = set(git("rev-list", since + "..work").split())
        revs = [r for r in revs if r in keep]
    return revs


def review(base: str | None) -> int:
    base = base or git("merge-base", "work", "origin/main").strip()
    ours = git("rev-list", "--count", base + "..work").strip()
    theirs = git("rev-list", "--count", base + "..origin/main").strip()
    print(f"merge base {base[:12]}")
    if theirs == "0":
        print("upstream has nothing new: no merge is needed")
        return 0
    print(f"\nwe have {ours} commits since it, upstream has {theirs}:")
    print("\nours:")
    print("\n".join("  " + ln for ln in git("log", "--oneline", base + "..work").splitlines()[:20]))
    print("\nupstream:")
    print("\n".join("  " + ln for ln in git("log", "--oneline", base + "..origin/main").splitlines()[:20]))
    a = set(git("diff", "--name-only", base, "work").splitlines())
    b = set(git("diff", "--name-only", base, "origin/main").splitlines())
    both = sorted(a & b)
    print(f"\nthe files both sides changed ({len(both)}): a merge can only conflict on these")
    for f in both[:40]:
        print(f"  {f}")
    if len(both) > 40:
        print(f"  ... {len(both) - 40} more")
    print(
        "\nresolve each of them by hand, hunk by hunk: read "
        f"`git diff {base[:12]} work -- <file>` and "
        f"`git diff {base[:12]} origin/main -- <file>`, keep both behaviours where they differ, "
        "and never take a whole file from one side"
    )
    return 0


def lost(since: str | None, out: str | None) -> int:
    symbols = our_symbols(AUTHOR)
    present = matches("HEAD", list(symbols))
    absent = [p for p in symbols if p not in present]
    print(f"audit: {len(symbols)} names from our commits, {len(absent)} absent from work")
    found: dict[str, str] = {}
    for merge in merges(since):
        if not absent:
            break
        changed = git("diff", "--name-only", merge + "^1", merge).splitlines()
        if not changed:
            continue
        # only the files this merge changed can have lost a name
        here = [p for p in absent if symbols[p]["file"] in changed]
        if not here:
            continue
        before = matches(merge + "^1", here, changed)
        after = matches(merge, here, changed)
        for name in before - after:
            found.setdefault(name, merge)
            absent.remove(name)
    print(f"audit: {len(found)} names dropped by the merge chain")
    lines = ["# What the upstream merges dropped from our side\n"]
    for name, merge in sorted(found.items()):
        s = symbols[name]
        subject = git("log", "-1", "--format=%s", merge).strip()[:60]
        print(f"  {s['commit']} {name[:90]}   ({s['file'].split('/')[-1]}, dropped by {merge[:8]} {subject})")
        lines.append(f"- `{name}` ({s['file']}), from {s['commit']} {s['subject']}, dropped by {merge[:8]} {subject}\n")
    if out:
        with open(out, "w") as f:
            f.writelines(lines)
        print(f"audit: report written to {out}")
    return 1 if found else 0


def current_names(path: str) -> list[str]:
    """The `fn` names a file defines in the work tree (empty when it is gone)."""
    out = git("grep", "-h", "-E", r"fn [a-zA-Z_][a-zA-Z0-9_]*", "HEAD", "--", path)
    return re.findall(r"fn ([a-zA-Z_][a-zA-Z0-9_]*)", out)


def triage(since: str | None, out: str) -> int:
    """A worksheet per lost name: what the current tree has instead, and what upstream had."""
    import difflib

    symbols = our_symbols(AUTHOR)
    by_merge = lost_by_merge(symbols, since)
    rows = []
    for merge, names in by_merge.items():
        subject = git("log", "-1", "--format=%s", merge).strip()
        for name in names:
            s = symbols[name]
            file = s["file"]
            stem = re.sub(r"^(fn|enum) ", "", name)
            hints = []
            exists = subprocess.run(["git", "cat-file", "-e", f"HEAD:{file}"], capture_output=True)
            if exists.returncode != 0:
                hints.append("file gone from work")
            elif name.startswith("fn "):
                names_now = current_names(file)
                close = difflib.get_close_matches(stem, names_now, n=2, cutoff=0.6)
                if close:
                    hints.append("current file has " + ", ".join("fn " + c for c in close))
            if name.startswith("fn ") and file.endswith("tests.rs"):
                hints.append("test: restore adapted to the current API")
            upstream = subprocess.run(
                ["git", "log", "--oneline", "--all", "-S", name, "origin/main", "--", file],
                capture_output=True,
            )
            if upstream.returncode == 0 and upstream.stdout.strip():
                hints.append("upstream history had it too: compare intents")
            rows.append((merge[:8], subject[:60], name, file, s["commit"], "; ".join(hints)))
    rows.sort(key=lambda r: (r[0], r[3], r[2]))
    with open(out, "w") as f:
        f.write("merge\tsubject\tname\tfile\tours\thints\tclass\taction\n")
        for r in rows:
            f.write("\t".join(r + ("", "")) + "\n")
    print(f"triage: {len(rows)} rows written to {out}")
    print("triage: class is one of complement / equivalent / unused-but-keep / obsolete; fill it in")
    return 0


def lost_by_merge(symbols: dict[str, dict], since: str | None) -> dict[str, list[str]]:
    """The names each merge dropped (as `lost`, but kept per merge)."""
    import collections

    present = matches("HEAD", list(symbols))
    absent = [p for p in symbols if p not in present]
    by_merge: dict[str, list[str]] = collections.defaultdict(list)
    for merge in merges(since):
        if not absent:
            break
        changed = git("diff", "--name-only", merge + "^1", merge).splitlines()
        if not changed:
            continue
        here = [p for p in absent if symbols[p]["file"] in changed]
        if not here:
            continue
        before = matches(merge + "^1", here, changed)
        after = matches(merge, here, changed)
        for name in before - after:
            by_merge[merge].append(name)
            absent.remove(name)
    return by_merge


def check(since: str) -> int:
    return lost(since, None)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("review", help="what each side changed since the merge base")
    r.add_argument("--base")
    lo = sub.add_parser("lost", help="names the merge chain dropped")
    lo.add_argument("--since")
    lo.add_argument("--out")
    ch = sub.add_parser("check", help="names the merges in COMMIT..work dropped (exit 1 if any)")
    ch.add_argument("--since", required=True)
    tr = sub.add_parser("triage", help="a worksheet per lost name (class it by hand)")
    tr.add_argument("--since")
    tr.add_argument("--out", default="docs/merge-triage.tsv")
    args = ap.parse_args()
    if args.cmd == "review":
        return review(args.base)
    if args.cmd == "lost":
        return lost(args.since, args.out)
    if args.cmd == "triage":
        return triage(args.since, args.out)
    return check(args.since)


if __name__ == "__main__":
    sys.exit(main())
