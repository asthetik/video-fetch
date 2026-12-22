#!/usr/bin/env python3
"""Generate the Tauri updater manifest (latest.json) from release assets.

Every platform entry's `signature` is the contents of the `.sig` file the
bundler wrote next to that installer. A missing signature, a malformed one,
or one made with a different minisign key than the configured pubkey fails
the run: the bundler only warns on a key mismatch, which would otherwise
publish a manifest every client rejects after downloading the full package.
"""

from __future__ import annotations

import argparse
import base64
import binascii
import json
import re
from datetime import datetime, timezone
from pathlib import Path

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


class MissingSignature(Exception):
    """The asset exists (or is required) but its `.sig` file is missing."""


class SignatureKeyMismatch(Exception):
    """A signature is malformed or was made with a different minisign key."""


def platform_assets(version: str) -> list[tuple[str, str]]:
    """Return `(platform key, asset filename)` pairs in manifest order."""
    return [
        (key, asset_filename(os_name, arch, version, ext))
        for key, os_name, arch, ext in _PLATFORM_SPECS
    ]


def minisign_key_id(document: str) -> bytes:
    """Extract the 8-byte minisign key id from a base64 minisign document.

    Tauri's updater pubkey and `.sig` files are base64 of the minisign text
    document; its second line is base64 of `algo(2) || key_id(8) || key`.
    """
    try:
        text = base64.b64decode(document.strip(), validate=True).decode("utf-8")
        lines = text.splitlines()
        if len(lines) < 2:
            raise ValueError("missing key line")
        raw = base64.b64decode(lines[1], validate=True)
    except (binascii.Error, UnicodeDecodeError, ValueError) as exc:
        raise ValueError(f"malformed minisign document: {exc}") from exc
    if len(raw) < 10:
        raise ValueError("minisign key line is too short")
    return raw[2:10]


def load_pubkey(tauri_conf: Path) -> str:
    """Read `plugins.updater.pubkey` from tauri.conf.json."""
    conf = json.loads(tauri_conf.read_text(encoding="utf-8"))
    pubkey = conf.get("plugins", {}).get("updater", {}).get("pubkey")
    if not isinstance(pubkey, str) or not pubkey:
        raise ValueError(f"{tauri_conf} has no plugins.updater.pubkey")
    return pubkey


def extract_notes(version: str, changelog: str) -> str:
    """Pull the plain-text release notes for `version` out of CHANGELOG.md.

    Section markers and `###` grouping lines are dropped; blank lines
    collapse so the manifest carries just the bullet lines.
    """
    ver = normalize_version(version)
    heading = re.search(rf"^## \[{re.escape(ver)}\][^\n]*\n", changelog, re.M)
    if not heading:
        return ""
    rest = changelog[heading.end():]
    next_heading = re.search(r"^## \[", rest, re.M)
    if next_heading:
        rest = rest[:next_heading.start()]
    lines: list[str] = []
    for raw in rest.splitlines():
        line = raw.strip()
        if not line or line.startswith("### "):
            continue
        lines.append(line)
    return "\n".join(lines)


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
        manifest = build_manifest(
            args.version,
            notes,
            pub_date,
            args.base_url,
            args.assets_dir,
            load_pubkey(args.tauri_conf),
        )
    except (MissingSignature, SignatureKeyMismatch, ValueError, OSError) as exc:
        print(f"error: {exc}")
        return 1
    args.out.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
