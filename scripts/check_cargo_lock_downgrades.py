#!/usr/bin/env python3
"""Fail when a Cargo.lock change silently downgrades the resolved graph.

Why this exists: `cargo upgrade` (cargo-edit) by default runs a recursive
re-resolution whose deduplication can move range-permitting dependents onto
an OLDER version line of a dependency without changing any manifest
requirement and without breaking the build. On 2026-12-13 it re-linked 23
crates from windows-sys 0.61.2/0.101.0 down to 0.60.2; every check stayed
green, and only a human reading the lock diff noticed.

The guard compares the lock at the MERGE-BASE of --base and HEAD with the
lock on disk:

  * packages: every (name, version) line that disappears must be either
    replaced by a version of the same name that is >= it (semver ordering),
    or explained by its referencers — every dependent that referenced that
    exact line changed version, left the graph, or dropped the dependency,
    so the new releases account for the new shape (e.g. the schemars
    0.9/1.2 lines vanished once serde_with's feature-driven schemars edge
    went away). A line nobody referenced is still compared: a bare version
    decrease is a regression even for an unreferenced package (the root
    crate included). A package whose name disappears entirely was
    deliberately dropped and is not a regression.
  * dependency edges: for a dependent whose own version is unchanged, every
    dependency it links must not resolve to a lower version than before. This
    is the edge rule that catches the windows-sys class: the dependent and
    the dependency both still exist, only the link moved down. Dependents
    whose own version changed are skipped — a new release of a crate may
    legitimately pick an older transitive; a downgrade that rides along in
    the same regeneration as the dependent's own bump is therefore not
    flagged (documented trade-off, keep an eye on lock diffs for releases
    that bump and re-link in one go).

Versions that cannot be parsed as semver are treated as uncomparable and
skipped (never silently compared as strings). Dependency entries resolve
from their explicit version token — plain ("dep 1.2.3") and
source-qualified ("dep 1.2.3 (registry+...)") alike — or, versionless,
only when the lock holds exactly one version of that name; ambiguous
entries are skipped.

Usage:
  check_cargo_lock_downgrades.py --base origin/main [--lock src-tauri/Cargo.lock]
  check_cargo_lock_downgrades.py --old base.lock --new head.lock   # debugging

Exit codes: 0 clean, 1 regressions found, 2 usage or parse error.

When a downgrade is intentional (an upstream yank, a deliberate pin), add
one exact ALLOWLIST entry with the reason: (dependent, dependent_version,
dependency, old_version, new_version, reason). Edge findings match all five
version-bearing fields; a package-line finding matches dependency,
old_version and new_version (its finding has no dependent dimension).
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tomllib
from pathlib import Path

# One tuple per reviewed exception:
# (dependent, dependent_version, dependency, old_version, new_version, reason).
# Empty by default: allowlisting a downgrade is a reviewed decision, not a
# setting. Keying on the dependent's version keeps a reviewed entry from
# silently covering a later release of the same crate.
ALLOWLIST: tuple[tuple[str, str, str, str, str, str], ...] = ()

_VERSION_RE = re.compile(
    r"^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$"
)


def die(msg: str, code: int = 2) -> "NoReturn":  # noqa: F821 - docstring only
    print(msg, file=sys.stderr)
    raise SystemExit(code)


def read_lock_file(path: str, label: str) -> str:
    try:
        return Path(path).read_text(encoding="utf-8")
    except OSError as err:
        die(f"cannot read {label} lock {path}: {err}")
        return ""  # unreachable; die() exits


def parse_version(version: str):
    """(major, minor, patch, prerelease|None), or None when not semver."""
    match = _VERSION_RE.match(version)
    if not match:
        return None
    return (
        int(match.group(1)),
        int(match.group(2)),
        int(match.group(3)),
        match.group(4),
    )


def _prerelease_lt(a: str, b: str) -> bool:
    """SemVer prerelease ordering: numeric identifiers compare numerically."""
    left, right = a.split("."), b.split(".")
    for lhs, rhs in zip(left, right):
        if lhs == rhs:
            continue
        lhs_num = lhs.isdigit()
        rhs_num = rhs.isdigit()
        if lhs_num and rhs_num:
            return int(lhs) < int(rhs)
        if lhs_num != rhs_num:
            return lhs_num  # numeric identifiers sort below alphanumeric
        return lhs < rhs
    return len(left) < len(right)


def version_lt(a: str, b: str) -> bool | None:
    """True when a < b under semver; None when either side is uncomparable."""
    parsed_a = parse_version(a)
    parsed_b = parse_version(b)
    if parsed_a is None or parsed_b is None:
        return None
    core_a, core_b = parsed_a[:3], parsed_b[:3]
    if core_a != core_b:
        return core_a < core_b
    pre_a, pre_b = parsed_a[3], parsed_b[3]
    if pre_a is None and pre_b is None:
        return False
    if pre_a is None:
        return False  # a release outranks any prerelease of the same core
    if pre_b is None:
        return True
    return _prerelease_lt(pre_a, pre_b)


def parse_lock(text: str):
    """(versions by name, resolved edges by (name, version))."""
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as err:
        die(f"invalid Cargo.lock: {err}")
    versions: dict[str, set[str]] = {}
    raw_deps: dict[tuple[str, str], list[str]] = {}
    for package in data.get("package", []):
        name, version = package["name"], package["version"]
        versions.setdefault(name, set()).add(version)
        raw_deps[(name, version)] = package.get("dependencies", [])
    edges: dict[tuple[str, str], dict[str, set[str]]] = {}
    for key, entries in raw_deps.items():
        resolved: dict[str, set[str]] = {}
        for entry in entries:
            parts = entry.split(" ")
            if len(parts) >= 2 and parse_version(parts[1]) is not None:
                # Explicit version token: plain "dep 1.2.3" and
                # source-qualified "dep 1.2.3 (registry+...)" both. A
                # dependent may legitimately list the same name at several
                # versions (serde_with links schemars 0.9 and 1.2); keep
                # them all — collapsing would corrupt the referencer index.
                resolved.setdefault(parts[0], set()).add(parts[1])
                continue
            candidates = versions.get(parts[0])
            if candidates and len(candidates) == 1:
                resolved.setdefault(parts[0], set()).add(next(iter(candidates)))
            # Ambiguous or missing versionless entries are skipped.
        edges[key] = resolved
    return versions, edges


def find_regressions(
    old_text: str,
    new_text: str,
    allowlist: tuple[tuple[str, str, str, str, str, str], ...] = ALLOWLIST,
) -> list[str]:
    old_versions, old_edges = parse_lock(old_text)
    new_versions, new_edges = parse_lock(new_text)
    edge_allowed = {
        (dependent, dependent_version, dependency, old, new)
        for dependent, dependent_version, dependency, old, new, _ in allowlist
    }
    package_allowed = {(dependency, old, new) for _, _, dependency, old, new, _ in allowlist}

    def resolved_edges(edges: dict[tuple[str, str], dict[str, set[str]]]):
        for dependent_key, deps in edges.items():
            for dependency, linked_versions in deps.items():
                for linked in linked_versions:
                    yield dependent_key, dependency, linked

    # Reverse index of the OLD lock: which dependents referenced a given
    # (dependency, version) line.
    old_referencers: dict[tuple[str, str], set[tuple[str, str]]] = {}
    for dependent_key, dependency, linked in resolved_edges(old_edges):
        old_referencers.setdefault((dependency, linked), set()).add(dependent_key)

    regressions: list[str] = []

    # Package rule: a version line may not disappear while a dependent that
    # still exists UNCHANGED keeps referencing that name. A line whose
    # referencers were all upgraded, dropped, or no longer reference the
    # dependency is their call — the new releases may legitimately reshape
    # the graph. A line with NO referencers at all is still compared: a bare
    # version decrease is a regression even for the root crate.
    for name, old_set in old_versions.items():
        if name not in new_versions:
            continue  # the dependency was dropped; removal is not a downgrade
        new_set = new_versions[name]
        for old_version in sorted(old_set):
            if old_version in new_set:
                continue
            referencers = old_referencers.get((name, old_version), set())
            if referencers and not any(
                referencer in new_edges and name in new_edges[referencer]
                for referencer in referencers
            ):
                # Every referencer changed, left the graph, or dropped this
                # dependency (feature unification shifting is upstream's
                # call too): the surviving dependents explain the new shape.
                continue
            survivors = [
                new_version
                for new_version in new_set
                if version_lt(new_version, old_version) is False
                and version_lt(new_version, old_version) is not None
            ]
            comparable = any(
                version_lt(new_version, old_version) is not None
                for new_version in new_set
            )
            if comparable and not survivors:
                if any(
                    (name, old_version, new_version) in package_allowed
                    for new_version in new_set
                ):
                    continue
                regressions.append(
                    f"package {name}: {old_version} was replaced by "
                    f"{', '.join(sorted(new_set))} — a version decrease"
                )

    # Edge rule: an unchanged dependent may not re-link a dependency to a
    # lower version. This is the rule that catches silent dedup moves.
    for key, old_deps in old_edges.items():
        new_deps = new_edges.get(key)
        if new_deps is None:
            continue  # the dependent itself changed version or was removed
        dependent, dependent_version = key
        for dependency, old_linked_versions in old_deps.items():
            new_linked_versions = new_deps.get(dependency)
            if not new_linked_versions:
                continue  # the dependency was dropped from this dependent
            for old_linked in sorted(old_linked_versions):
                if old_linked in new_linked_versions:
                    continue
                survivors = [
                    new_linked
                    for new_linked in new_linked_versions
                    if version_lt(new_linked, old_linked) is False
                    and version_lt(new_linked, old_linked) is not None
                ]
                comparable = any(
                    version_lt(new_linked, old_linked) is not None
                    for new_linked in new_linked_versions
                )
                if not comparable or survivors:
                    continue  # went up, or uncomparable on both sides
                if any(
                    (dependent, dependent_version, dependency, old_linked, new_linked)
                    in edge_allowed
                    for new_linked in new_linked_versions
                ):
                    continue
                regressions.append(
                    f"{dependent} {dependent_version}: dependency {dependency} "
                    f"re-linked {old_linked} -> "
                    f"{', '.join(sorted(new_linked_versions))} (downgrade)"
                )

    return regressions


def read_lock_from_git(base_ref: str, lock_path: str) -> str:
    """The lock at the merge-base of `base_ref` and HEAD.

    The merge-base, not the branch tip: a base that moved forward after the
    branch was cut must not present its own upgrades as this branch's
    downgrades.
    """
    merge = subprocess.run(
        ["git", "merge-base", base_ref, "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    if merge.returncode != 0:
        die(f"cannot resolve the merge-base of {base_ref} and HEAD:\n{merge.stderr}")
    base_sha = merge.stdout.strip()
    result = subprocess.run(
        ["git", "show", f"{base_sha}:{lock_path}"],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        die(f"cannot read {lock_path} at merge-base {base_sha}:\n{result.stderr}")
    return result.stdout


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Fail when a Cargo.lock change downgrades the resolved graph."
    )
    parser.add_argument(
        "--base",
        help="git ref; the lock at its merge-base with HEAD is the baseline",
    )
    parser.add_argument(
        "--lock",
        default="src-tauri/Cargo.lock",
        help="lock path relative to the repo root (default: src-tauri/Cargo.lock)",
    )
    parser.add_argument("--old", help="baseline lock file (debugging alias for --base)")
    parser.add_argument("--new", help="candidate lock file (debugging; default: --lock on disk)")
    args = parser.parse_args(argv)

    if args.old:
        old_text = read_lock_file(args.old, "baseline")
    elif args.base:
        old_text = read_lock_from_git(args.base, args.lock)
    else:
        die("need --base or --old")
        return 2  # unreachable; die() exits
    new_text = (
        read_lock_file(args.new, "candidate")
        if args.new
        else read_lock_file(args.lock, "candidate")
    )

    regressions = find_regressions(old_text, new_text)
    if not regressions:
        print("lock guard: clean — no version or link downgrades")
        return 0
    for regression in regressions:
        print(f"LOCK DOWNGRADE: {regression}")
    print(
        f"\n{len(regressions)} downgrade(s). If a downgrade is intentional, add an "
        "exact ALLOWLIST entry (dependent, dependent_version, dependency, old, new, "
        "reason) in scripts/check_cargo_lock_downgrades.py; otherwise restore the "
        "previous resolution (git checkout <base> -- Cargo.lock && cargo update) "
        "instead of accepting the re-resolution.",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
