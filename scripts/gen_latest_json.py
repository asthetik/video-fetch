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
    start: int | None
    empty: bool
    content_indent: int


class _BlockRole(NamedTuple):
    paragraph: bool
    marker_indent: int
    content_indent: int


_PARAGRAPH_ROLE = _BlockRole(True, 0, 0)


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


def _parse_list_marker(raw: str) -> _ListMarker | None:
    """Parse a CommonMark list marker: ASCII bullets or 1–9 ASCII digits with
    `.`/`)`, followed by a space/tab or line end, under the leading indent."""
    indent, marker_at = _leading_indent(raw)
    rest = raw[marker_at:]
    if not rest:
        return None
    if rest[0] in "-*+":
        ordered = False
        start = None
        marker_len = 1
    elif "0" <= rest[0] <= "9":
        digits = 0
        while digits < len(rest) and "0" <= rest[digits] <= "9":
            digits += 1
        if digits > 9 or rest[digits : digits + 1] not in (".", ")"):
            return None
        ordered = True
        start = int(rest[:digits])
        marker_len = digits + 1
    else:
        return None
    after = rest[marker_len:]
    if after and after[0] not in " \t":
        return None
    empty = not after.strip(" \t")
    marker_end = indent + marker_len
    if empty:
        content_indent = marker_end + 1
    else:
        column = marker_end
        for ch in after:
            if ch == " ":
                column += 1
            elif ch == "\t":
                column += 4 - column % 4
            else:
                break
        spacing = column - marker_end
        content_indent = marker_end + (spacing if spacing <= 4 else 1)
    return _ListMarker(indent, ordered, start, empty, content_indent)


def _starts_new_block(role: _BlockRole | None, marker: _ListMarker) -> bool:
    # Paragraph interruption: a list can interrupt a paragraph only with a
    # non-empty item, and ordered lists must start at 1. List items may be
    # indented at most 3 spaces relative to their container; deeper-indented
    # markers are code/continuation. An already-open list accepts empty
    # sibling items.
    interrupt = not marker.empty and (not marker.ordered or marker.start == 1)
    if role is None:
        return marker.indent <= 3
    if role.paragraph:
        return marker.indent <= 3 and interrupt
    if marker.indent < role.content_indent:
        return True
    if marker.indent < role.content_indent + 4:
        return interrupt
    return False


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


def extract_notes(version: str, changelog: str) -> str:
    """Pull the plain-text release notes for `version` out of CHANGELOG.md.

    Section markers and `###` grouping lines are dropped. Each list item or
    paragraph is flattened independently so inline code spans only continue
    within the same block: list markers follow CommonMark's ASCII marker,
    indentation and paragraph-interruption rules (a paragraph only yields to
    a non-empty item, ordered lists only when starting at 1; items keep their
    own continuation lines). Blank lines collapse and the manifest carries
    just the text lines; notes render as plain text in the About page.
    """
    ver = normalize_version(version)
    heading = re.search(rf"^## \[{re.escape(ver)}\][^\n]*\n", changelog, re.M)
    if not heading:
        return ""
    rest = changelog[heading.end():]
    next_heading = re.search(r"^## \[", rest, re.M)
    if next_heading:
        rest = rest[:next_heading.start()]
    blocks: list[list[str]] = []
    current: list[str] = []
    role: _BlockRole | None = None
    for raw in rest.splitlines():
        line = raw.strip()
        if not line or line.startswith("### "):
            if current:
                blocks.append(current)
                current = []
            role = None
            continue
        marker = _parse_list_marker(raw)
        if marker is not None and _starts_new_block(role, marker):
            if current:
                blocks.append(current)
                current = []
            role = _BlockRole(False, marker.indent, marker.content_indent)
        elif not current:
            role = _PARAGRAPH_ROLE
        current.append(line)
    if current:
        blocks.append(current)
    return "\n".join(strip_inline_code("\n".join(block)) for block in blocks)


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
