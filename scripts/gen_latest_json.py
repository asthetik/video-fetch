#!/usr/bin/env python3
"""Generate the Tauri updater manifest (latest.json) from release assets.

Every platform entry's `signature` is the contents of the `.sig` file the
bundler wrote next to that installer. A missing installer or signature, a
malformed or truncated signature, one made with a different minisign key
than the configured pubkey, or one bound to a different application version
fails the run: the bundler only warns on a key mismatch, and
`requireSignedVersion` makes clients reject a manifest whose signature
version disagrees with the announced version.
"""

from __future__ import annotations

import argparse
import base64
import binascii
import json
import re
from bisect import bisect_left
from datetime import datetime, timezone
from pathlib import Path
from typing import NamedTuple

from release_asset_name import asset_filename, normalize_version

# Platform keys follow the updater's target resolution: {os}-{arch}-{installer}
# is looked up before the bare {os}-{arch} key, and each installer bundle type
# patches its own key into the binary. macOS resolves to the bare key because
# the .app bundle type has no separate entry in the manifest.
_PLATFORM_SPECS: tuple[tuple[str, str, str, str], ...] = (
    # (platform key, release OS, release arch, asset extension)
    ("darwin-aarch64", "macOS", "arm64", "app.tar.gz"),
    ("windows-x86_64-nsis", "Windows", "x64", "exe"),
    ("windows-x86_64-msi", "Windows", "x64", "msi"),
    ("windows-aarch64-nsis", "Windows", "arm64", "exe"),
    ("windows-aarch64-msi", "Windows", "arm64", "msi"),
    ("linux-x86_64-appimage", "Linux", "x86_64", "AppImage"),
    ("linux-aarch64-appimage", "Linux", "arm64", "AppImage"),
)


class MissingAsset(Exception):
    """A required platform installer is missing from the release assets."""


class MissingSignature(Exception):
    """The asset exists (or is required) but its `.sig` file is missing."""


class SignatureKeyMismatch(Exception):
    """A signature is malformed or was made with a different minisign key."""


class SignedVersionMismatch(Exception):
    """A signature's trusted comment is bound to a different app version."""


def platform_assets(version: str) -> list[tuple[str, str]]:
    """Return `(platform key, asset filename)` pairs in manifest order."""
    return [
        (key, asset_filename(os_name, arch, version, ext))
        for key, os_name, arch, ext in _PLATFORM_SPECS
    ]


# A minisign key line is base64 of algo(2) + key id(8) + payload: the 32-byte
# public key or the 64-byte signature. The trusted comment's global signature
# line is a bare 64-byte signature without an algorithm header.
_PUBKEY_BOX_BYTES = 42
_SIGNATURE_BOX_BYTES = 74
_GLOBAL_SIGNATURE_BYTES = 64
_MINISIGN_ALGORITHMS = (b"Ed", b"ED")


def minisign_key_id(document: str) -> bytes:
    """Extract the 8-byte minisign key id from a base64 minisign document.

    Tauri's updater pubkey and `.sig` files are base64 of the minisign text
    document; its second line is base64 of `algo(2) || key_id(8) || key` for
    a public key (42 bytes) or `algo(2) || key_id(8) || signature` for a
    signature (74 bytes). Truncated boxes and unknown algorithms are rejected,
    as is a signature missing its trusted comment or global signature.
    """
    lines = _minisign_lines(document)
    raw = _minisign_line_bytes(lines, 1, "minisign key line")
    if len(raw) == _PUBKEY_BOX_BYTES:
        _check_minisign_box(raw, _PUBKEY_BOX_BYTES, "minisign public key box")
    elif len(raw) == _SIGNATURE_BOX_BYTES:
        _check_minisign_box(raw, _SIGNATURE_BOX_BYTES, "minisign signature box")
        if len(lines) < 4:
            raise ValueError(
                "minisign signature is missing its trusted comment or global signature"
            )
        if not lines[2].startswith("trusted comment:"):
            raise ValueError("minisign signature is missing its trusted comment")
        _check_minisign_length(
            _minisign_line_bytes(lines, 3, "minisign global signature"),
            _GLOBAL_SIGNATURE_BYTES,
            "minisign global signature",
        )
    else:
        raise ValueError(
            f"minisign key line is {len(raw)} bytes, expected "
            f"{_PUBKEY_BOX_BYTES} (public key) or {_SIGNATURE_BOX_BYTES} (signature)"
        )
    return raw[2:10]


def _minisign_lines(document: str) -> list[str]:
    try:
        text = base64.b64decode(document.strip(), validate=True).decode("utf-8")
    except (binascii.Error, UnicodeDecodeError, ValueError) as exc:
        raise ValueError(f"malformed minisign document: {exc}") from exc
    return text.splitlines()


def _minisign_line_bytes(lines: list[str], index: int, what: str) -> bytes:
    if len(lines) <= index:
        raise ValueError(f"missing {what}")
    try:
        return base64.b64decode(lines[index], validate=True)
    except (binascii.Error, ValueError) as exc:
        raise ValueError(f"malformed {what}: {exc}") from exc


def _check_minisign_length(raw: bytes, expected_len: int, what: str) -> None:
    if len(raw) != expected_len:
        raise ValueError(f"{what} is {len(raw)} bytes, expected {expected_len}")


def _check_minisign_box(raw: bytes, expected_len: int, what: str) -> None:
    _check_minisign_length(raw, expected_len, what)
    if raw[:2] not in _MINISIGN_ALGORITHMS:
        raise ValueError(f"{what} has unknown algorithm {raw[:2]!r}")


def minisign_signed_version(document: str) -> str | None:
    """Return the `version:` field of a minisign signature's trusted comment.

    Returns None when the comment carries no version (which
    `requireSignedVersion` clients reject).
    """
    for line in _minisign_lines(document):
        if line.startswith("trusted comment:"):
            match = re.search(r"(?:^|\t)version:([^\t\n]+)", line)
            return match.group(1) if match else None
    return None


def load_pubkey(tauri_conf: Path) -> str:
    """Read `plugins.updater.pubkey` from tauri.conf.json."""
    conf = json.loads(tauri_conf.read_text(encoding="utf-8"))
    pubkey = conf.get("plugins", {}).get("updater", {}).get("pubkey")
    if not isinstance(pubkey, str) or not pubkey:
        raise ValueError(f"{tauri_conf} has no plugins.updater.pubkey")
    return pubkey


_ASCII_PUNCTUATION = frozenset(r"""!"#$%&'()*+,-./:;<=>?@[\]^_`{|}~""")
_LINE_ENDING = re.compile(r"\r\n|\r|\n")


class _ListMarker(NamedTuple):
    indent: int
    ordered: bool
    starts_at_one: bool
    empty: bool
    content_indent: int
    code_indented: bool
    content_start: int


_ATX_HEADING = re.compile(r"#{1,6}(?:[ \t]|$)")
_GROUP_HEADING = re.compile(r"^###(?:[ \t]|$)")
_THEMATIC_BREAK = re.compile(
    r"^(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$"
)


def _leading_indent(raw: str) -> tuple[int, int]:
    columns = 0
    index = 0
    while index < len(raw):
        ch = raw[index]
        if ch == " ":
            columns += 1
        elif ch == "\t":
            columns += 4 - columns % 4
        else:
            break
        index += 1
    return columns, index


def _parse_list_marker(raw: str, column_offset: int = 0) -> _ListMarker | None:
    """Parse a CommonMark list marker: ASCII bullets or 1–9 ASCII digits with
    `.`/`)`, followed by a space/tab or line end, under the leading indent.

    `column_offset` is the display column where `raw` starts, so tab stops
    and marker spacing inside nested markers use document columns.
    """
    indent, marker_at = _leading_indent(raw)
    rest = raw[marker_at:]
    if not rest:
        return None
    if rest[0] in "-*+":
        ordered = False
        starts_at_one = False
        marker_len = 1
    elif "0" <= rest[0] <= "9":
        digits = 0
        while digits < len(rest) and "0" <= rest[digits] <= "9":
            digits += 1
        if digits > 9 or rest[digits : digits + 1] not in (".", ")"):
            return None
        ordered = True
        starts_at_one = int(rest[:digits]) == 1
        marker_len = digits + 1
    else:
        return None
    after = rest[marker_len:]
    if after and after[0] not in " \t":
        return None
    empty = not after.strip(" \t")
    marker_end = column_offset + indent + marker_len
    whitespace = 0
    if empty:
        content_indent = marker_end + 1
        code_indented = False
    else:
        column = marker_end
        for ch in after:
            if ch == " ":
                column += 1
                whitespace += 1
            elif ch == "\t":
                column += 4 - column % 4
                whitespace += 1
            else:
                break
        spacing = column - marker_end
        code_indented = spacing > 4
        content_indent = marker_end + (1 if code_indented else spacing)
    content_start = marker_at + marker_len + whitespace
    return _ListMarker(
        indent,
        ordered,
        starts_at_one,
        empty,
        content_indent,
        code_indented,
        content_start,
    )


def _fence_opening(line: str) -> tuple[str, int] | None:
    if not line or line[0] not in "`~":
        return None
    char = line[0]
    run = len(line) - len(line.lstrip(char))
    if run < 3 or (char == "`" and "`" in line[run:]):
        return None
    return char, run


def _is_fence_close(line: str, char: str, min_run: int) -> bool:
    run = len(line) - len(line.lstrip(char))
    return run >= min_run and line[run:].strip(" \t") == ""


def strip_inline_code(text: str) -> str:
    """Replace Markdown code spans with their text, CommonMark style.

    A span opens with a backtick run and closes with the next raw run of the
    same length (escapes do not apply inside a span). Unmatched runs stay
    literal; outside spans backslash escapes of ASCII punctuation yield the
    escaped character. Per CommonMark, line endings inside a span become
    spaces, and a span whose content starts and ends with a space (and is not
    all spaces) loses one surrounding space. Runs are indexed by length so
    each opener finds its closer with one binary search (O(n log n)).
    """
    starts_by_length: dict[int, list[int]] = {}
    i = 0
    length = len(text)
    while i < length:
        if text[i] == "`":
            end = i + 1
            while end < length and text[end] == "`":
                end += 1
            starts_by_length.setdefault(end - i, []).append(i)
            i = end
        else:
            i += 1
    out: list[str] = []
    i = 0
    while i < length:
        ch = text[i]
        if ch == "\\" and i + 1 < length and text[i + 1] in _ASCII_PUNCTUATION:
            out.append(text[i + 1])
            i += 2
            continue
        if ch != "`":
            out.append(ch)
            i += 1
            continue
        end = i + 1
        while end < length and text[end] == "`":
            end += 1
        run_length = end - i
        starts = starts_by_length.get(run_length)
        close: int | None = None
        if starts is not None:
            at = bisect_left(starts, end)
            if at < len(starts):
                close = starts[at]
        if close is None:
            out.append(text[i:end])
            i = end
            continue
        content = _LINE_ENDING.sub(" ", text[end:close])
        if (
            len(content) >= 2
            and content.startswith(" ")
            and content.endswith(" ")
            and content.strip(" ") != ""
        ):
            content = content[1:-1]
        out.append(content)
        i = close + run_length
    return "".join(out)


def _note_blocks(rest: str) -> list[tuple[bool, list[str]]]:
    blocks: list[tuple[bool, list[str]]] = []
    current: list[str] = []
    containers: list[int] = []
    leaf: str | None = None
    code_base = 0
    fence: tuple[str, int, int] | None = None

    def flush() -> None:
        nonlocal current, leaf, code_base, fence
        if current:
            blocks.append((leaf in ("code", "fence"), current))
            current = []
        leaf = None
        code_base = 0
        fence = None

    def open_list_item(marker: _ListMarker, text: str, raw: str) -> None:
        nonlocal leaf, code_base, fence
        content_offset = marker.content_start
        content_col = marker.content_indent
        current_marker = marker
        while True:
            containers.append(content_col)
            if current_marker.empty:
                current.append(text)
                leaf = "empty"
                return
            if current_marker.code_indented:
                current.append(text)
                leaf = "code"
                code_base = content_col
                return
            content_raw = raw[content_offset:]
            content = content_raw.rstrip(" \t")
            if _THEMATIC_BREAK.match(content):
                leaf = "container"
                return
            nested = _parse_list_marker(content_raw, content_col)
            if nested is not None and nested.indent == 0:
                content_col = nested.content_indent
                content_offset += nested.content_start
                current_marker = nested
                continue
            if _ATX_HEADING.match(content):
                blocks.append((False, [text]))
                leaf = "container"
                return
            fence_open = _fence_opening(content)
            if fence_open is not None:
                current.append(text)
                fence = (fence_open[0], fence_open[1], content_col)
                leaf = "fence"
                return
            current.append(text)
            leaf = "paragraph"
            return

    lines = _LINE_ENDING.split(rest)
    if lines and lines[-1] == "":
        lines.pop()
    for raw in lines:
        indent, marker_at = _leading_indent(raw)
        content = raw[marker_at:].rstrip(" \t")
        line = content

        if leaf == "fence" and fence is not None:
            if not content:
                continue
            fence_char, fence_run, fence_base = fence
            fence_matched = 0
            for content_indent in containers:
                if indent >= content_indent:
                    fence_matched += 1
                else:
                    break
            if fence_matched < len(containers):
                flush()
                del containers[fence_matched:]
            else:
                current.append(line)
                if indent - fence_base <= 3 and _is_fence_close(
                    content, fence_char, fence_run
                ):
                    flush()
                continue

        if not content:
            # Indented code keeps its block across blank lines. A blank line
            # after an empty list marker closes that item; otherwise list
            # containers stay open for subsequent indented content.
            if leaf == "code":
                continue
            if leaf == "empty" and containers:
                containers.pop()
            flush()
            continue

        matched = 0
        for content_indent in containers:
            if indent >= content_indent:
                matched += 1
            else:
                break
        popped = len(containers) - matched
        base = containers[matched - 1] if matched else 0
        rel = indent - base
        marker = _parse_list_marker(raw)
        heading = rel <= 3 and bool(_ATX_HEADING.match(content))
        fence_open = rel <= 3 and _fence_opening(content)
        setext_underline = (
            popped == 0
            and rel <= 3
            and bool(content)
            and (content == "-" * len(content) or content == "=" * len(content))
        )
        thematic_break = rel <= 3 and bool(_THEMATIC_BREAK.match(content))

        if leaf == "code":
            if indent >= code_base + 4:
                current.append(line)
                continue
            flush()

        if leaf == "paragraph":
            if heading or fence_open or setext_underline or thematic_break:
                flush()
                del containers[matched:]
                if heading:
                    if matched > 0 or not _GROUP_HEADING.match(content):
                        blocks.append((False, [line]))
                elif fence_open:
                    current.append(line)
                    fence = (fence_open[0], fence_open[1], base)
                    leaf = "fence"
                # Setext underlines and thematic breaks are not note text.
                continue
            if (
                marker is not None
                and rel <= 3
                and (
                    popped > 0
                    or (
                        not marker.empty
                        and (not marker.ordered or marker.starts_at_one)
                    )
                )
            ):
                flush()
                del containers[matched:]
                open_list_item(marker, line, raw)
                continue
            # Paragraph continuation, including lazy lines that no longer
            # match an open item container.
            current.append(line)
            continue

        # No open paragraph: close unmatched containers, then start the
        # appropriate block at this container level.
        if popped:
            del containers[matched:]
        if heading:
            flush()
            if matched > 0 or not _GROUP_HEADING.match(content):
                blocks.append((False, [line]))
            continue
        if thematic_break:
            flush()
            continue
        if fence_open:
            flush()
            current.append(line)
            fence = (fence_open[0], fence_open[1], base)
            leaf = "fence"
            continue
        if marker is not None and rel <= 3:
            flush()
            open_list_item(marker, line, raw)
            continue
        if rel >= 4:
            flush()
            current.append(line)
            leaf = "code"
            code_base = base
            continue
        if leaf == "empty":
            current.append(line)
            leaf = "paragraph"
        else:
            current.append(line)
            leaf = "paragraph"
    flush()
    return blocks


def extract_notes(version: str, changelog: str) -> str:
    """Pull the plain-text release notes for `version` out of CHANGELOG.md.

    Section markers and `###` grouping lines are dropped. Lines are grouped
    into CommonMark leaf blocks (paragraphs, list items and indented/fenced
    code) using the container indentation stack, ASCII list-marker syntax,
    paragraph-interruption and lazy-continuation rules, so inline code spans
    only continue inside one block. Blank lines collapse and the manifest
    carries just the text lines; notes render as plain text in the About page.
    """
    ver = normalize_version(version)
    heading = re.search(rf"^## \[{re.escape(ver)}\][^\n]*\n", changelog, re.M)
    if not heading:
        return ""
    rest = changelog[heading.end():]
    next_heading = re.search(r"^## \[", rest, re.M)
    if next_heading:
        rest = rest[:next_heading.start()]
    blocks = _note_blocks(rest)
    rendered = []
    for is_code, lines in blocks:
        joined = "\n".join(lines)
        rendered.append(joined if is_code else strip_inline_code(joined))
    return "\n".join(rendered)


def build_manifest(
    version: str,
    notes: str,
    pub_date: str,
    base_url: str,
    assets_dir: Path,
    pubkey: str,
) -> dict:
    """Build the latest.json document from the signatures in `assets_dir`."""
    ver = normalize_version(version)
    base = base_url.rstrip("/")
    try:
        expected_key_id = minisign_key_id(pubkey)
    except ValueError as exc:
        raise SignatureKeyMismatch(f"invalid updater pubkey: {exc}") from exc
    platforms: dict[str, dict[str, str]] = {}
    for key, filename in platform_assets(ver):
        if not (assets_dir / filename).is_file():
            raise MissingAsset(f"missing release asset for {key}: {filename}")
        sig_path = assets_dir / f"{filename}.sig"
        if not sig_path.is_file():
            raise MissingSignature(f"missing updater signature for {key}: {sig_path.name}")
        signature = sig_path.read_text(encoding="utf-8").strip()
        try:
            key_id = minisign_key_id(signature)
        except ValueError as exc:
            raise SignatureKeyMismatch(
                f"malformed updater signature for {key}: {sig_path.name} ({exc})"
            ) from exc
        if key_id != expected_key_id:
            raise SignatureKeyMismatch(
                f"updater signature for {key} was not made with the configured pubkey "
                f"(key id {key_id.hex().upper()} != {expected_key_id.hex().upper()})"
            )
        try:
            signed_version = minisign_signed_version(signature)
        except ValueError as exc:
            raise SignatureKeyMismatch(
                f"malformed updater signature for {key}: {sig_path.name} ({exc})"
            ) from exc
        if signed_version != ver:
            raise SignedVersionMismatch(
                f"updater signature for {key} is bound to version "
                f"{signed_version!r}, expected {ver!r} ({sig_path.name})"
            )
        platforms[key] = {
            "signature": signature,
            "url": f"{base}/{filename}",
        }
    manifest: dict = {"version": ver}
    if notes:
        manifest["notes"] = notes
    manifest["pub_date"] = pub_date
    manifest["platforms"] = platforms
    return manifest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--assets-dir", required=True, type=Path)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--changelog", required=True, type=Path)
    parser.add_argument("--tauri-conf", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument(
        "--pub-date",
        default=None,
        help="RFC 3339 UTC timestamp; defaults to the current time",
    )
    args = parser.parse_args(argv)

    pub_date = args.pub_date or datetime.now(timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ"
    )
    try:
        notes = extract_notes(
            args.version, args.changelog.read_text(encoding="utf-8")
        )
        if not notes:
            raise ValueError(
                "CHANGELOG.md has no entries for version "
                f"{normalize_version(args.version)}"
            )
        manifest = build_manifest(
            args.version,
            notes,
            pub_date,
            args.base_url,
            args.assets_dir,
            load_pubkey(args.tauri_conf),
        )
    except (
        MissingAsset,
        MissingSignature,
        SignatureKeyMismatch,
        SignedVersionMismatch,
        ValueError,
        OSError,
    ) as exc:
        print(f"error: {exc}")
        return 1
    args.out.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
