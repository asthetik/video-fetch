#!/usr/bin/env python3
"""Fold the generated What's Changed list of a draft release into details.

GitHub's generated notes carry a flat bullet list between "## What's Changed"
and "**Full Changelog**". This reads the JSON that
`gh release view --json databaseId,isDraft,tagName,body` prints and writes
the PATCH payload for the same release: the bullet list wrapped in a
collapsed `<details>` block whose summary states how many entries it holds.
Sections generated after the list, such as "## New Contributors", stay
visible, and `<` in the bullets is escaped outside backtick code spans so
titles cannot open or close HTML blocks. The list is the generated format:
single-line bullets only, so inline code spans stay on one line; any other
line between the heading and the compare link raises rather than guessing.
The heading, the compare link and everything outside the list are kept
byte-for-byte; a body whose list is already wrapped comes back unchanged so
the step can be re-run, and an empty body is returned as is.
With `--verify`, the PATCH response is checked against the pre-PATCH release
JSON: the release must still be a draft with the same database id, tag and
folded body.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HEADING = "## What's Changed"
COMPARE_PREFIX = "**Full Changelog**"
DETAILS_OPEN = "<details>"
DETAILS_CLOSE = "</details>"
SUMMARY = "展开查看 {count} 条 PR 列表"


class CollapseError(ValueError):
    """The release JSON or its generated notes cannot be folded as expected."""


def collapse_whats_changed(body: str) -> str:
    """Wrap the What's Changed bullet list in a collapsed <details> block."""
    if not body.strip():
        return body
    lines = body.split("\n")
    heading = next(
        (i for i, line in enumerate(lines) if line.strip() == HEADING), None
    )
    if heading is None:
        raise CollapseError(f"no {HEADING!r} heading in the release notes")
    compare = next(
        (
            i
            for i in range(heading + 1, len(lines))
            if lines[i].lstrip().startswith(COMPARE_PREFIX)
        ),
        None,
    )
    if compare is None:
        raise CollapseError(f"no {COMPARE_PREFIX!r} line after the heading")
    section = lines[heading + 1 : compare]
    after_list = next(
        (
            i
            for i, line in enumerate(section)
            if re.match(r" {0,3}#{1,6}\s", line)
        ),
        len(section),
    )
    entries = [line for line in section[:after_list] if line.strip()]
    rest = section[after_list:]
    if _is_folded_block(entries, rest):
        return body
    if not entries:
        raise CollapseError("the What's Changed section has no bullet entries")
    if any(not line.startswith(("* ", "- ")) for line in entries):
        raise CollapseError("the What's Changed section has non-bullet lines")
    bullets = len(entries)
    collapsed = [
        *lines[: heading + 1],
        "",
        DETAILS_OPEN,
        f"<summary>{SUMMARY.format(count=bullets)}</summary>",
        "",
        *(escape_html_outside_code(line) for line in entries),
        "",
        DETAILS_CLOSE,
        "",
        *rest,
        *lines[compare:],
    ]
    return "\n".join(collapsed)


def _is_folded_block(entries: list[str], rest: list[str]) -> bool:
    """Tell our folded block (summary and bullets inside <details>) from prose."""
    block = [*entries, *rest]
    if not block or block[0].strip() != DETAILS_OPEN:
        return False
    close = next(
        (i for i in range(1, len(block)) if block[i].strip() == DETAILS_CLOSE),
        None,
    )
    if close is None:
        return False
    summary = next(
        (
            i
            for i in range(1, close)
            if block[i].strip().startswith("<summary>")
            and block[i].strip().endswith("</summary>")
        ),
        None,
    )
    if summary is None:
        return False
    return any(
        block[i].startswith(("* ", "- ")) for i in range(summary + 1, close)
    )


def escape_html_outside_code(line: str) -> str:
    """Escape `<` outside backtick code spans so text cannot open HTML blocks."""
    out: list[str] = []
    i = 0
    end = len(line)
    while i < end:
        char = line[i]
        if char == "\\" and i + 1 < end:
            out.append(line[i : i + 2])
            i += 2
        elif char == "`":
            run_end = i
            while run_end < end and line[run_end] == "`":
                run_end += 1
            close = _closing_ticks(line, run_end, run_end - i)
            if close is None:
                out.append(line[i:run_end])
                i = run_end
            else:
                out.append(line[i:close])
                i = close
        elif char == "<":
            out.append("&lt;")
            i += 1
        else:
            out.append(char)
            i += 1
    return "".join(out)


def _closing_ticks(line: str, start: int, run: int) -> int | None:
    """Return the index past the next backtick run of `run` ticks, if any."""
    i = start
    while i < len(line):
        if line[i] != "`":
            i += 1
            continue
        j = i
        while j < len(line) and line[j] == "`":
            j += 1
        if j - i == run:
            return j
        i = j
    return None


def build_patch(release: dict) -> dict:
    """Map `gh release view --json databaseId,isDraft,tagName,body` output to a PATCH payload."""
    if not isinstance(release, dict):
        raise CollapseError("release JSON is not an object")
    database_id = release.get("databaseId")
    if (
        isinstance(database_id, bool)
        or not isinstance(database_id, int)
        or database_id <= 0
    ):
        raise CollapseError("release JSON has no databaseId")
    if release.get("isDraft") is not True:
        raise CollapseError(
            f"release is not a draft: isDraft={release.get('isDraft')!r}"
        )
    tag = release.get("tagName")
    body = release.get("body")
    if not isinstance(tag, str) or not tag:
        raise CollapseError("release JSON has no tagName")
    if not isinstance(body, str):
        raise CollapseError("release JSON has no body")
    return {"tag_name": tag, "body": collapse_whats_changed(body)}


def verify_patched(release: dict, patched: dict) -> dict:
    """Check the PATCH response kept the draft, its tag and the folded body.

    Returns the PATCH payload the response was expected to carry.
    """
    expected = build_patch(release)
    if not isinstance(patched, dict):
        raise CollapseError("patched release JSON is not an object")
    if patched.get("id") != release["databaseId"]:
        raise CollapseError(
            f"PATCH response is for release {patched.get('id')!r}, "
            f"not {release['databaseId']!r}"
        )
    if patched.get("draft") is not True:
        raise CollapseError(
            f"release is not a draft after PATCH: draft={patched.get('draft')!r}"
        )
    if patched.get("tag_name") != expected["tag_name"]:
        raise CollapseError(
            "release tag changed after PATCH: "
            f"{patched.get('tag_name')!r} != {expected['tag_name']!r}"
        )
    if patched.get("body") != expected["body"]:
        raise CollapseError("release body after PATCH differs from the folded notes")
    return expected


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "release_json",
        type=Path,
        help="output of `gh release view --json databaseId,isDraft,tagName,body`",
    )
    parser.add_argument(
        "--verify",
        type=Path,
        metavar="PATCHED_JSON",
        help="check the PATCH response against release_json instead of printing a payload",
    )
    args = parser.parse_args(argv)
    try:
        release = json.loads(args.release_json.read_text(encoding="utf-8"))
        if args.verify is not None:
            patched = json.loads(args.verify.read_text(encoding="utf-8"))
            expected = verify_patched(release, patched)
            print(
                f"verified draft release {expected['tag_name']}: "
                f"{len(expected['body'])} chars"
            )
            return 0
        payload = build_patch(release)
    except (OSError, json.JSONDecodeError, CollapseError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    json.dump(payload, sys.stdout, ensure_ascii=False)
    print()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
