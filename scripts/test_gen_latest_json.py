#!/usr/bin/env python3
"""Unit tests for the updater manifest generator (latest.json)."""

from __future__ import annotations

import base64
import json
import tempfile
import unittest
from pathlib import Path

from gen_latest_json import (
    MissingSignature,
    SignatureKeyMismatch,
    build_manifest,
    extract_notes,
    main,
    minisign_key_id,
    platform_assets,
)

VERSION = "0.4.11"
BASE_URL = "https://github.com/asthetik/video-fetch/releases/download/v0.4.11"

# Key id bytes as they appear inside the minisign key line (the comment shows
# them reversed, uppercase, matching the tauri signer output).
KEY_ID = bytes.fromhex("241EA15BE2340739")
OTHER_KEY_ID = bytes.fromhex("1122334455667788")

# Real documents produced by `tauri signer sign --app-version` with the
# project's signing key, kept as a format lock against the tauri signer.
REAL_PUBKEY = (
    "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDM5MDczNEUyNUJBMTFFMjQK"
    "UldRa0hxRmI0alFIT1Y0R2xpMXdsMkJkeTEvTEdoeHUrNFdwMUEveVZGTXVHWW13ekhyZmJhazUK"
)
REAL_SIGNATURE = (
    "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkK"
    "UlVRa0hxRmI0alFIT1lUd0lIclRRY2RjUXhlcjQvb1VHdzZXa0x3K25pbzNvV2dvY00zeWM4clFS"
    "ckh2bEhoSU5GMjl0OVNMQ1Q5QlFpcVY5cml3YW5xenZZbTIyMEhkK0FjPQp0cnVzdGVkIGNvbW1l"
    "bnQ6IHRpbWVzdGFtcDoxNzk3OTI1MzQwCWZpbGU6ZHVtbXkuYmluCXZlcnNpb246MC40LjExCk9F"
    "N29Bc1JjcVRzdDFRT1FEdWxxRlJINkRBY0gxSk5sOFA2a24wNlpTQisyeVI5UVh2VTFwc2trQ0pJ"
    "YVhqYUoyNlRKc2t4TkJiMVdWc1VJbTNVbEFRPT0K"
)

CHANGELOG = """# Changelog

## [0.4.11] - 未发布

### Added

- 新增「自动更新」开关：检测到新版本后自动在后台下载。
- 更新说明会显示在关于页。

### Fixed

- 修复一处竞态。

## [0.4.10] - 2026-12-14

### Fixed

- 旧条目。
"""


def fake_pubkey(key_id: bytes = KEY_ID) -> str:
    pub = base64.b64encode(b"Ed" + key_id + b"\x01" * 32).decode()
    text = f"untrusted comment: minisign public key: {key_id[::-1].hex().upper()}\n{pub}\n"
    return base64.b64encode(text.encode()).decode()


def fake_signature(key_id: bytes = KEY_ID, filename: str = "asset") -> str:
    box = base64.b64encode(b"Ed" + key_id + b"\x02" * 64).decode()
    global_sig = base64.b64encode(b"\x03" * 64).decode()
    text = (
        "untrusted comment: signature from tauri secret key\n"
        f"{box}\n"
        f"trusted comment: timestamp:1\tfile:{filename}\tversion:{VERSION}\n"
        f"{global_sig}\n"
    )
    return base64.b64encode(text.encode()).decode()


PUBKEY = fake_pubkey()


def seed_assets(directory: Path, version: str = VERSION, key_id: bytes = KEY_ID) -> None:
    """Write one dummy signature per required platform asset."""
    for _, filename in platform_assets(version):
        (directory / f"{filename}.sig").write_text(
            fake_signature(key_id, filename), encoding="utf-8"
        )


class TestMinisignDocuments(unittest.TestCase):
    def test_real_tauri_documents_share_the_signing_key_id(self) -> None:
        self.assertEqual(minisign_key_id(REAL_PUBKEY), KEY_ID)
        self.assertEqual(minisign_key_id(REAL_SIGNATURE), KEY_ID)
        self.assertEqual(minisign_key_id(PUBKEY), KEY_ID)

    def test_malformed_documents_raise_value_error(self) -> None:
        for document in ["", "not-base64!!", base64.b64encode(b"only one line").decode()]:
            with self.assertRaises(ValueError):
                minisign_key_id(document)


class TestPlatformAssets(unittest.TestCase):
    def test_platform_keys_and_filenames_cover_every_shipped_installer(self) -> None:
        assets = platform_assets(VERSION)
        self.assertEqual(
            [key for key, _ in assets],
            [
                "darwin-aarch64",
                "windows-x86_64-nsis",
                "windows-x86_64-msi",
                "windows-aarch64-nsis",
                "windows-aarch64-msi",
                "linux-x86_64-appimage",
                "linux-aarch64-appimage",
            ],
        )
        names = dict(assets)
        self.assertEqual(
            names["darwin-aarch64"],
            "Video-Fetch-v0.4.11-macOS.app.tar.gz",
        )
        self.assertEqual(
            names["windows-x86_64-nsis"],
            "Video-Fetch-v0.4.11-Windows-x64.exe",
        )
        self.assertEqual(
            names["windows-x86_64-msi"],
            "Video-Fetch-v0.4.11-Windows-x64.msi",
        )
        self.assertEqual(
            names["windows-aarch64-nsis"],
            "Video-Fetch-v0.4.11-Windows-arm64.exe",
        )
        self.assertEqual(
            names["windows-aarch64-msi"],
            "Video-Fetch-v0.4.11-Windows-arm64.msi",
        )
        self.assertEqual(
            names["linux-x86_64-appimage"],
            "Video-Fetch-v0.4.11-Linux-x86_64.AppImage",
        )
        self.assertEqual(
            names["linux-aarch64-appimage"],
            "Video-Fetch-v0.4.11-Linux-arm64.AppImage",
        )

    def test_macos_updater_archive_extension_passes_through_release_asset_name(self) -> None:
        from release_asset_name import asset_filename

        self.assertEqual(
            asset_filename("macOS", "arm64", "v0.4.11", "app.tar.gz"),
            "Video-Fetch-v0.4.11-macOS.app.tar.gz",
        )


class TestExtractNotes(unittest.TestCase):
    def test_reads_the_requested_version_section_only(self) -> None:
        notes = extract_notes("0.4.11", CHANGELOG)
        self.assertEqual(
            notes,
            "- 新增「自动更新」开关：检测到新版本后自动在后台下载。\n"
            "- 更新说明会显示在关于页。\n"
            "- 修复一处竞态。",
        )
        self.assertNotIn("旧条目", notes)
        self.assertNotIn("###", notes)

    def test_accepts_a_v_prefixed_version(self) -> None:
        self.assertEqual(extract_notes("v0.4.10", CHANGELOG), "- 旧条目。")

    def test_missing_version_section_yields_empty_notes(self) -> None:
        self.assertEqual(extract_notes("9.9.9", CHANGELOG), "")


class TestBuildManifest(unittest.TestCase):
    def test_builds_all_platforms_from_signatures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            manifest = build_manifest(
                "v0.4.11",
                "更新说明",
                "2026-12-22T00:00:00Z",
                BASE_URL + "/",
                assets_dir,
                PUBKEY,
            )
            self.assertEqual(manifest["version"], "0.4.11")
            self.assertEqual(manifest["notes"], "更新说明")
            self.assertEqual(manifest["pub_date"], "2026-12-22T00:00:00Z")
            platforms = manifest["platforms"]
            self.assertEqual(len(platforms), 7)
            entry = platforms["darwin-aarch64"]
            self.assertEqual(
                entry["url"],
                f"{BASE_URL}/Video-Fetch-v0.4.11-macOS.app.tar.gz",
            )
            self.assertEqual(
                entry["signature"],
                fake_signature(KEY_ID, "Video-Fetch-v0.4.11-macOS.app.tar.gz"),
            )
            self.assertEqual(
                platforms["windows-x86_64-msi"]["url"],
                f"{BASE_URL}/Video-Fetch-v0.4.11-Windows-x64.msi",
            )

    def test_any_missing_signature_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            (assets_dir / "Video-Fetch-v0.4.11-Windows-x64.msi.sig").unlink()
            with self.assertRaises(MissingSignature) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            self.assertIn("windows-x86_64-msi", str(raised.exception))

    def test_signature_from_another_key_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir, key_id=OTHER_KEY_ID)
            with self.assertRaises(SignatureKeyMismatch) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            message = str(raised.exception)
            self.assertIn("darwin-aarch64", message)
            self.assertIn("1122334455667788", message)

    def test_malformed_signature_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            (assets_dir / "Video-Fetch-v0.4.11-Linux-x86_64.AppImage.sig").write_text(
                "not-a-minisign-signature", encoding="utf-8"
            )
            with self.assertRaises(SignatureKeyMismatch) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            self.assertIn("linux-x86_64-appimage", str(raised.exception))

    def test_notes_are_omitted_when_empty(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            manifest = build_manifest(
                VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
            )
            self.assertNotIn("notes", manifest)


class TestCli(unittest.TestCase):
    def _write_conf(self, root: Path, pubkey: str = PUBKEY) -> Path:
        conf = root / "tauri.conf.json"
        conf.write_text(
            json.dumps({"plugins": {"updater": {"pubkey": pubkey}}}), encoding="utf-8"
        )
        return conf

    def test_cli_writes_manifest_and_fails_without_signatures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "artifacts"
            assets_dir.mkdir()
            seed_assets(assets_dir)
            changelog = root / "CHANGELOG.md"
            changelog.write_text(CHANGELOG, encoding="utf-8")
            conf = self._write_conf(root)
            out = assets_dir / "latest.json"
            code = main(
                [
                    "--version",
                    VERSION,
                    "--assets-dir",
                    str(assets_dir),
                    "--base-url",
                    BASE_URL,
                    "--changelog",
                    str(changelog),
                    "--tauri-conf",
                    str(conf),
                    "--out",
                    str(out),
                    "--pub-date",
                    "2026-12-22T00:00:00Z",
                ]
            )
            self.assertEqual(code, 0)
            manifest = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(manifest["version"], VERSION)
            self.assertIn("自动更新", manifest["notes"])

            (assets_dir / "Video-Fetch-v0.4.11-Linux-arm64.AppImage.sig").unlink()
            code = main(
                [
                    "--version",
                    VERSION,
                    "--assets-dir",
                    str(assets_dir),
                    "--base-url",
                    BASE_URL,
                    "--changelog",
                    str(changelog),
                    "--tauri-conf",
                    str(conf),
                    "--out",
                    str(assets_dir / "latest-fail.json"),
                ]
            )
            self.assertEqual(code, 1)
            self.assertFalse((assets_dir / "latest-fail.json").exists())

    def test_cli_rejects_signatures_from_another_key(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "artifacts"
            assets_dir.mkdir()
            seed_assets(assets_dir, key_id=OTHER_KEY_ID)
            changelog = root / "CHANGELOG.md"
            changelog.write_text(CHANGELOG, encoding="utf-8")
            conf = self._write_conf(root)
            out = assets_dir / "latest.json"
            code = main(
                [
                    "--version",
                    VERSION,
                    "--assets-dir",
                    str(assets_dir),
                    "--base-url",
                    BASE_URL,
                    "--changelog",
                    str(changelog),
                    "--tauri-conf",
                    str(conf),
                    "--out",
                    str(out),
                ]
            )
            self.assertEqual(code, 1)
            self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()
