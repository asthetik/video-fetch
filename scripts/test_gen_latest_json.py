#!/usr/bin/env python3
"""Unit tests for the updater manifest generator (latest.json)."""

from __future__ import annotations

import base64
import json
import tempfile
import time
import unittest
from pathlib import Path

from gen_latest_json import (
    MissingAsset,
    MissingSignature,
    SignatureKeyMismatch,
    SignedVersionMismatch,
    _note_blocks,
    build_manifest,
    extract_notes,
    main,
    minisign_key_id,
    minisign_signed_version,
    platform_assets,
    strip_inline_code,
)

VERSION = "1.2.3"
BASE_URL = "https://github.com/asthetik/video-fetch/releases/download/v1.2.3"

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
    "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRa0hx"
    "RmI0alFIT1Z1R21TbllyY1hXWU9KZktYcjZ6TVMrRXR4Q2hYU2daNjhZQzJLMHllSkpyS1BxSCtw"
    "VVY2NXQ4dWFsSjYyQmpFT1gwcGFoTHUwOXp2ZG1YUFJXRGdjPQp0cnVzdGVkIGNvbW1lbnQ6IHRp"
    "bWVzdGFtcDoxNzk3OTQ4NTE1CWZpbGU6dXBkYXRlLWR1bW15LmJpbgl2ZXJzaW9uOjEuMi4zCmd3"
    "WWRORjN5a25IMEZwUXU0c0QwdC9RMFY1UVdRV3dJeEtTWlBKSTlqejVLaVVSZHQ1Rnp2dWZnbWRD"
    "TWpyV0lBTnFLWC93NUw0UG0veDZwSlFSVUJRPT0K"
)

CHANGELOG = """# Changelog

## [1.2.3] - 未发布

### Added

- 新增「自动更新」开关：检测到新版本后自动在后台下载。
- 更新说明会显示在 `关于页`。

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


def fake_signature(
    key_id: bytes = KEY_ID,
    filename: str = "asset",
    version: str | None = VERSION,
) -> str:
    box = base64.b64encode(b"Ed" + key_id + b"\x02" * 64).decode()
    global_sig = base64.b64encode(b"\x03" * 64).decode()
    bound = f"\tversion:{version}" if version is not None else ""
    text = (
        "untrusted comment: signature from tauri secret key\n"
        f"{box}\n"
        f"trusted comment: timestamp:1\tfile:{filename}{bound}\n"
        f"{global_sig}\n"
    )
    return base64.b64encode(text.encode()).decode()


PUBKEY = fake_pubkey()


def seed_assets(directory: Path, version: str = VERSION, key_id: bytes = KEY_ID) -> None:
    """Write one dummy installer and signature per required platform asset."""
    for _, filename in platform_assets(version):
        (directory / filename).write_bytes(b"installer")
        (directory / f"{filename}.sig").write_text(
            fake_signature(key_id, filename), encoding="utf-8"
        )


def raw_signature(box: bytes, global_sig: bytes = b"\x03" * 64) -> str:
    """Encode a minisign signature document with an explicit box and global sig."""
    text = (
        "untrusted comment: signature from tauri secret key\n"
        f"{base64.b64encode(box).decode()}\n"
        "trusted comment: timestamp:1\tfile:asset\tversion:1.2.3\n"
        f"{base64.b64encode(global_sig).decode()}\n"
    )
    return base64.b64encode(text.encode()).decode()


class TestMinisignDocuments(unittest.TestCase):
    def test_real_tauri_documents_share_the_signing_key_id(self) -> None:
        self.assertEqual(minisign_key_id(REAL_PUBKEY), KEY_ID)
        self.assertEqual(minisign_key_id(REAL_SIGNATURE), KEY_ID)
        self.assertEqual(minisign_key_id(PUBKEY), KEY_ID)
        # The CLI's app-version binding lands in the trusted comment.
        self.assertEqual(minisign_signed_version(REAL_SIGNATURE), "1.2.3")
        self.assertIsNone(minisign_signed_version(fake_signature(version=None)))

    def test_malformed_documents_raise_value_error(self) -> None:
        for document in ["", "not-base64!!", base64.b64encode(b"only one line").decode()]:
            with self.assertRaises(ValueError):
                minisign_key_id(document)

    def test_truncated_or_mislabeled_boxes_raise_value_error(self) -> None:
        self.assertEqual(
            minisign_key_id(raw_signature(b"Ed" + KEY_ID + b"\x02" * 64)), KEY_ID
        )
        self.assertEqual(
            minisign_key_id(raw_signature(b"ED" + KEY_ID + b"\x02" * 64)), KEY_ID
        )
        with self.assertRaises(ValueError):
            minisign_key_id(raw_signature(b"Ed" + KEY_ID + b"\x02" * 8))
        with self.assertRaises(ValueError):
            minisign_key_id(raw_signature(b"XX" + KEY_ID + b"\x02" * 64))
        with self.assertRaises(ValueError):
            minisign_key_id(raw_signature(b"Ed" + KEY_ID + b"\x02" * 64, b"\x03" * 32))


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
            "Video-Fetch-v1.2.3-macOS.app.tar.gz",
        )
        self.assertEqual(
            names["windows-x86_64-nsis"],
            "Video-Fetch-v1.2.3-Windows-x64.exe",
        )
        self.assertEqual(
            names["windows-x86_64-msi"],
            "Video-Fetch-v1.2.3-Windows-x64.msi",
        )
        self.assertEqual(
            names["windows-aarch64-nsis"],
            "Video-Fetch-v1.2.3-Windows-arm64.exe",
        )
        self.assertEqual(
            names["windows-aarch64-msi"],
            "Video-Fetch-v1.2.3-Windows-arm64.msi",
        )
        self.assertEqual(
            names["linux-x86_64-appimage"],
            "Video-Fetch-v1.2.3-Linux-x86_64.AppImage",
        )
        self.assertEqual(
            names["linux-aarch64-appimage"],
            "Video-Fetch-v1.2.3-Linux-arm64.AppImage",
        )

    def test_macos_updater_archive_extension_passes_through_release_asset_name(self) -> None:
        from release_asset_name import asset_filename

        self.assertEqual(
            asset_filename("macOS", "arm64", "v1.2.3", "app.tar.gz"),
            "Video-Fetch-v1.2.3-macOS.app.tar.gz",
        )


class TestStripInlineCode(unittest.TestCase):
    def test_equal_length_runs_pair_and_unmatched_runs_stay_literal(self) -> None:
        self.assertEqual(strip_inline_code("使用 `settings.json` 配置"), "使用 settings.json 配置")
        # Double-backtick spans may contain single backticks.
        self.assertEqual(strip_inline_code("修复 ``echo `date` `` 问题"), "修复 echo `date`  问题")
        self.assertEqual(strip_inline_code("``a`b``"), "a`b")
        # One surrounding space is trimmed when content starts and ends with one.
        self.assertEqual(strip_inline_code("`` `code` ``"), "`code`")
        # A lone run with no equal-length partner stays as written.
        self.assertEqual(strip_inline_code("孤立 ` 未配对"), "孤立 ` 未配对")
        self.assertEqual(
            strip_inline_code("引号 ` 未配对，另一个 `x` 配对"),
            "引号 未配对，另一个x` 配对",
        )
        self.assertEqual(strip_inline_code("未配对 `` 双引"), "未配对 `` 双引")
        # All-space code spans are valid CommonMark and keep their spaces.
        self.assertEqual(strip_inline_code("` `"), " ")
        self.assertEqual(strip_inline_code("`  `"), "  ")
        self.assertEqual(strip_inline_code("``  ``"), "  ")
        # Backslash-escaped punctuation outside spans yields the character
        # and does not open a span; inside a span escapes do not apply.
        self.assertEqual(strip_inline_code(r"\`foo\`"), "`foo`")
        self.assertEqual(strip_inline_code(r"字面 \` 与 `x` 配对"), "字面 ` 与 x 配对")
        self.assertEqual(strip_inline_code(r"\\`x`"), r"\x")
        self.assertEqual(strip_inline_code("`\\`"), "\\")
        # CommonMark: backslash escapes do not work inside a code span, so a
        # backslash before a closing backtick is literal content.
        self.assertEqual(strip_inline_code("`a\\`"), "a\\")
        self.assertEqual(strip_inline_code("`foo\\`bar`"), "foo\\bar`")
        # An escaped first backtick splits the raw run; the remainder still
        # opens a span matched by the next equal-length raw run.
        self.assertEqual(strip_inline_code("a\\``b`"), "a`b")
        self.assertEqual(strip_inline_code("\\``\\`"), "`\\")
        # Line endings inside a span become spaces.
        self.assertEqual(strip_inline_code("`a\nb`"), "a b")

    def test_unmatched_varying_runs_stay_linear(self) -> None:
        source = "x".join("`" * n for n in range(1, 2001))
        started = time.perf_counter()
        self.assertEqual(strip_inline_code(source), source)
        elapsed = time.perf_counter() - started
        self.assertLess(
            elapsed,
            2.0,
            f"strip_inline_code took {elapsed:.2f}s on unmatched runs (quadratic scan?)",
        )


class TestExtractNotes(unittest.TestCase):
    def test_reads_the_requested_version_section_only(self) -> None:
        notes = extract_notes("1.2.3", CHANGELOG)
        self.assertEqual(
            notes,
            "- 新增「自动更新」开关：检测到新版本后自动在后台下载。\n"
            "- 更新说明会显示在 关于页。\n"
            "- 修复一处竞态。",
        )
        self.assertNotIn("旧条目", notes)
        self.assertNotIn("###", notes)

    def test_accepts_a_v_prefixed_version(self) -> None:
        self.assertEqual(extract_notes("v0.4.10", CHANGELOG), "- 旧条目。")

    def test_missing_version_section_yields_empty_notes(self) -> None:
        self.assertEqual(extract_notes("9.9.9", CHANGELOG), "")

    def test_code_spans_may_join_continuation_lines(self) -> None:
        changelog = (
            "# Changelog\n\n## [1.2.3]\n\n"
            "- 支持 `bundle.\n  createUpdaterArtifacts` 配置。\n"
        )
        self.assertEqual(
            extract_notes("1.2.3", changelog),
            "- 支持 bundle. createUpdaterArtifacts 配置。",
        )

    def test_spans_never_pair_across_list_items(self) -> None:
        changelog = (
            "# Changelog\n\n## [1.2.3]\n\n"
            "- 修复 `settings.json 缺失时报错。\n"
            "- 新增 `bar` 命令。\n"
        )
        self.assertEqual(
            extract_notes("1.2.3", changelog),
            "- 修复 `settings.json 缺失时报错。\n- 新增 bar 命令。",
        )

    def test_spans_never_pair_across_other_list_markers(self) -> None:
        cases = [
            ("* ", "* "),
            ("+ ", "+ "),
            ("1. ", "2. "),
            ("1. ", "2) "),
            ("1. ", "12. "),
            ("12. ", "13) "),
            ("* ", "+ "),
            ("* ", "1) "),
            ("* ", "+\t"),
            ("- ", "*\t"),
            ("1. ", "2)\t"),
        ]
        for first_marker, second_marker in cases:
            with self.subTest(first=first_marker, second=second_marker):
                changelog = (
                    "# Changelog\n\n## [1.2.3]\n\n"
                    f"{first_marker}修复 `settings.json 缺失时报错。\n"
                    f"{second_marker}新增 `bar` 命令。\n"
                )
                self.assertEqual(
                    extract_notes("1.2.3", changelog),
                    f"{first_marker}修复 `settings.json 缺失时报错。\n"
                    f"{second_marker}新增 bar 命令。",
                )

    def _notes(self, body: str) -> str:
        return extract_notes("1.2.3", f"# Changelog\n\n## [1.2.3]\n\n{body}")

    def test_empty_list_items_still_split_open_items(self) -> None:
        self.assertEqual(
            self._notes("1. 修复 `foo\n2. \n与 `bar` 配对。\n"),
            "1. 修复 `foo\n2.\n与 bar 配对。",
        )
        self.assertEqual(
            self._notes("* 项 `a\n*\n  b` c\n"),
            "* 项 `a\n*\nb` c",
        )

    def test_empty_markers_cannot_interrupt_paragraphs(self) -> None:
        for marker in ["*", "+", "1.", "2)"]:
            with self.subTest(marker=marker):
                self.assertEqual(
                    self._notes(f"说明 `a\n{marker}\n  b` c\n"),
                    f"说明 a {marker} b c",
                )

    def test_ordered_continuations_vs_siblings_and_dedent(self) -> None:
        self.assertEqual(
            self._notes("说明 `foo\n2. bar` 继续。\n"),
            "说明 foo 2. bar 继续。",
        )
        self.assertEqual(
            self._notes("- 说明 `foo\n  2. bar` 继续。\n"),
            "- 说明 foo 2. bar 继续。",
        )
        # A top-level marker after the bullet list closes it and starts a
        # separate block, so its backticks no longer pair across lines.
        self.assertEqual(
            self._notes("- 说明 `foo\n2. bar` 继续。\n"),
            "- 说明 `foo\n2. bar` 继续。",
        )
        # Ordered siblings must still split.
        self.assertEqual(
            self._notes("1. 修复 `foo\n2. 新增 `bar` 命令。\n"),
            "1. 修复 `foo\n2. 新增 bar 命令。",
        )

    def test_four_space_indented_continuations_are_not_list_items(self) -> None:
        self.assertEqual(self._notes("说明 `a\n    * b` c\n"), "说明 a * b c")
        for prefix in ["* ", "+ ", "1. ", "2. "]:
            with self.subTest(prefix=prefix):
                self.assertEqual(
                    self._notes(f"说明 `a\n    {prefix}b` c\n"),
                    f"说明 a {prefix}b c",
                )

    def test_ordered_sibling_number_boundaries(self) -> None:
        self.assertEqual(
            self._notes("1. 修复 `foo\n999999999. 新增 `bar` 命令。\n"),
            "1. 修复 `foo\n999999999. 新增 bar 命令。",
        )
        # Ten digits are not a CommonMark ordered-list marker: the line stays
        # a continuation of the first item, pairing its spans across lines.
        self.assertEqual(
            self._notes("1. 修复 `foo\n1234567890. 新增 `bar` 命令。\n"),
            "1. 修复 foo 1234567890. 新增 bar` 命令。",
        )

    def test_unicode_and_invalid_markers_continue_the_paragraph(self) -> None:
        prefixes = [
            "*emphasis*",
            "-foo",
            "1.foo",
            "2)foo",
            "1234567890. ",
            "１. ",
            "１２. ",
            "*\u3000",
            "*\u00a0",
        ]
        for prefix in prefixes:
            with self.subTest(prefix=prefix):
                second = prefix + "b` c"
                stripped = second.strip()
                close = stripped.rfind("`")
                expected = "说明 a " + stripped[:close] + stripped[close + 1 :]
                self.assertEqual(
                    self._notes(f"说明 `a\n{second}\n"),
                    expected,
                )


    def test_fenced_code_closing_and_following_content(self) -> None:
        self.assertEqual(
            _note_blocks("```\ncode\n```\n说明 `x` 完成\n"),
            [
                (True, ["```", "code", "```"]),
                (False, ["说明 `x` 完成"]),
            ],
        )
        self.assertEqual(
            self._notes("```\ncode\n```\n说明 `x` 完成\n"),
            "```\ncode\n```\n说明 x 完成",
        )
        self.assertEqual(
            _note_blocks("```\ncode\n   ```\nx\n"),
            [(True, ["```", "code", "```"]), (False, ["x"])],
        )
        self.assertEqual(
            _note_blocks("```\na\n\nb\n```\n"),
            [(True, ["```", "a", "b", "```"])],
        )
        self.assertEqual(
            _note_blocks("````\n```\nx\n````\n"),
            [(True, ["````", "```", "x", "````"])],
        )

    def test_fenced_code_opening_rules(self) -> None:
        self.assertEqual(
            _note_blocks("~~~\n`a`\n~~~\n"),
            [(True, ["~~~", "`a`", "~~~"])],
        )
        self.assertEqual(
            self._notes("~~~\n`a`\n~~~\n"),
            "~~~\n`a`\n~~~",
        )
        self.assertEqual(
            _note_blocks("~~~ `a`\ncode\n~~~\n"),
            [(True, ["~~~ `a`", "code", "~~~"])],
        )
        # A backtick fence's info string cannot contain backticks.
        self.assertEqual(
            _note_blocks("```a`b\n`x`\n"),
            [(False, ["```a`b", "`x`"])],
        )
        # Two backticks are not a fence.
        self.assertEqual(
            _note_blocks("``\n`a`\n``\n"),
            [(False, ["``", "`a`", "``"])],
        )
        # Five spaces after a marker make the item code, so ``` is literal.
        self.assertEqual(
            _note_blocks("-" + " " * 5 + "```\n      code\n      ```\n"),
            [(True, ["-     ```", "code", "```"])],
        )
        self.assertEqual(
            _note_blocks("-" + " " * 5 + "```\n  `x`\n  ```\n"),
            [(True, ["-     ```"]), (False, ["`x`"]), (True, ["```"])],
        )

    def test_nested_container_depth_and_paragraph_fence(self) -> None:
        self.assertEqual(
            self._notes("- a\n    - b `x\n      1. c` y\n"),
            "- a\n- b `x\n1. c` y",
        )
        self.assertEqual(
            _note_blocks("- a\n  - b\n    ```\n    y\n    ```\n"),
            [
                (False, ["- a"]),
                (False, ["- b"]),
                (True, ["```", "y", "```"]),
            ],
        )
        # Opening a fence from a nested paragraph pops deeper containers.
        self.assertEqual(
            _note_blocks("- a\n    - b `x\n   ```\n   c\n   ```\n"),
            [
                (False, ["- a"]),
                (False, ["- b `x"]),
                (True, ["```", "c", "```"]),
            ],
        )

    def test_indented_code_thresholds_bases_and_blank_lines(self) -> None:
        self.assertEqual(self._notes("    code `a\n   b` c` d\n"), "code `a\nb c d")
        self.assertEqual(
            self._notes("-" + " " * 5 + "`a\n    b` c` d\n"),
            "-     `a\nb c d",
        )
        self.assertEqual(
            _note_blocks("    a\n\n    b\n"),
            [(True, ["a", "b"])],
        )
        self.assertEqual(
            _note_blocks("- a\n\n      `x\n     b` c` d\n"),
            [
                (False, ["- a"]),
                (True, ["`x"]),
                (False, ["b` c` d"]),
            ],
        )

    def test_empty_item_state_and_zero_start_ordered_markers(self) -> None:
        self.assertEqual(self._notes("-\n      `x`\n"), "-\n`x`")
        self.assertEqual(
            _note_blocks("1.\n   2. x\n"),
            [(False, ["1."]), (False, ["2. x"])],
        )
        self.assertEqual(self._notes("说明 `a\n0. b` c\n"), "说明 a 0. b c")
        self.assertEqual(self._notes("说明 `a\n0) b` c\n"), "说明 a 0) b c")

    def test_dedented_setext_like_lines_stay_lazy_paragraph_text(self) -> None:
        self.assertEqual(
            self._notes("- foo\nbar\n===\n"),
            "- foo\nbar\n===",
        )
        self.assertEqual(
            self._notes("- foo\n  - b\n===\n    code `x`\n"),
            "- foo\n- b\n===\ncode x",
        )
        self.assertEqual(self._notes("- a\n--\n"), "- a\n--")
        self.assertEqual(self._notes("- a\n=\n"), "- a\n=")
        self.assertEqual(self._notes("- a\n==\n"), "- a\n==")
        self.assertEqual(self._notes("- a\n-\n"), "- a\n-")
        self.assertEqual(
            self._notes("- a\n-\n    b `x`\n"),
            "- a\n-\nb x",
        )

    def test_nested_list_markers_on_the_marker_line(self) -> None:
        self.assertEqual(
            self._notes("- - a\n\n      b `x`\n"),
            "- - a\nb x",
        )
        self.assertEqual(
            self._notes("- 1. a\n\n      b `x`\n"),
            "- 1. a\nb x",
        )
        self.assertEqual(
            self._notes("1. - a\n        b `x`\n"),
            "1. - a\nb x",
        )
        self.assertEqual(
            self._notes("- 1. a\n\n        b `x`\n"),
            "- 1. a\nb x",
        )
        # The second line aligns with the outer item column, so "2." starts
        # a new list inside it instead of continuing the inner paragraph.
        self.assertEqual(
            self._notes("- - a `x\n  2. b` y\n"),
            "- - a `x\n2. b` y",
        )
        self.assertEqual(self._notes("- * \t`a`\n"), "- * \t`a`")
        self.assertEqual(
            self._notes("- * \t# h `a\n         b` c\n"),
            "- * \t# h `a\nb` c",
        )
        self.assertEqual(
            self._notes("- - ```\n    code\n    ```\n    after `x`\n"),
            "- - ```\ncode\n```\nafter x",
        )
        self.assertEqual(
            self._notes("- - ```\n    code\n       ```\n    after `x`\n"),
            "- - ```\ncode\n```\nafter x",
        )

    def test_atx_headings_inside_marker_lines(self) -> None:
        self.assertEqual(
            self._notes("- # 标题 `a\n  b` c\n"),
            "- # 标题 `a\nb` c",
        )
        self.assertEqual(self._notes("- # h\n  ===\n"), "- # h\n===")
        self.assertEqual(
            self._notes("- ### Added\n- x `a`\n"),
            "- ### Added\n- x a",
        )

    def test_unicode_whitespace_is_not_block_syntax(self) -> None:
        self.assertEqual(
            self._notes("\u3000```\ncode\n\u3000```\n"),
            "\u3000 code \u3000",
        )
        self.assertEqual(
            self._notes("说明 `a\n\u3000---\n"),
            "说明 `a\n\u3000---",
        )
        self.assertEqual(
            self._notes("\u3000# 标题 `a\n说明 `b` c\n"),
            "\u3000# 标题 a 说明 b` c",
        )
        self.assertEqual(self._notes("a\n\u3000\nb\n"), "a\n\u3000\nb")
        self.assertEqual(self._notes("`a\n\u3000x\nb`\n"), "a \u3000x b")
        self.assertEqual(
            self._notes("```\n\u3000foo\n```\n"),
            "```\n\u3000foo\n```",
        )

    def test_thematic_breaks_end_blocks_and_are_dropped(self) -> None:
        self.assertEqual(self._notes("a\n\n---\n"), "a")
        self.assertEqual(self._notes("a\n***\n"), "a")
        self.assertEqual(
            self._notes("a\n- - -\n    code `x`\n"),
            "a\ncode `x`",
        )
        self.assertEqual(self._notes("- a\n---\n"), "- a")
        self.assertEqual(self._notes("a\n    ***\n"), "a\n***")
        self.assertEqual(self._notes("- ***\n"), "")
        self.assertEqual(self._notes("+ ___\n"), "")
        self.assertEqual(
            self._notes("- a\n  - b\n  - ***\n"),
            "- a\n- b",
        )
        self.assertEqual(self._notes("- * * *\n      `x`\n"), "`x`")
        self.assertEqual(self._notes("- 1. ***\n      `x`\n"), "x")
        self.assertEqual(self._notes("-     ***\n"), "-     ***")

    def test_unicode_line_separators_are_not_line_breaks(self) -> None:
        for sep in ["\u2028", "\u2029", "\u0085", "\v", "\f"]:
            with self.subTest(sep=sep):
                self.assertEqual(self._notes(f"a{sep}b\n"), f"a{sep}b")
                self.assertEqual(self._notes(f"a{sep}---\n"), f"a{sep}---")
                self.assertEqual(self._notes(f"`a{sep}b`\n"), f"a{sep}b")
                self.assertEqual(self._notes(f"-{sep}a\n"), f"-{sep}a")
        self.assertEqual(self._notes("- a\r\n- b\r\n"), "- a\n- b")

    def test_group_heading_dropping_only_at_top_level(self) -> None:
        self.assertEqual(
            self._notes("- a\n  ### Added\n  b\n"),
            "- a\n### Added\nb",
        )
        self.assertEqual(self._notes("-\n  ### Added\n"), "-\n### Added")
        self.assertEqual(self._notes("- a\n### Added\n  b\n"), "- a\nb")

    def test_heading_markers_and_group_heading_dropping(self) -> None:
        self.assertEqual(self._notes("### Added\n- x `a`\n"), "- x a")
        self.assertEqual(self._notes("###\tAdded\n- x `a`\n"), "- x a")
        self.assertEqual(self._notes("###\n- x `a`\n"), "- x a")
        self.assertEqual(
            self._notes("说明 `a\n    ### Added\n  b` c\n"),
            "说明 a ### Added b c",
        )
        self.assertEqual(self._notes("# 标题\n- x `a`\n"), "# 标题\n- x a")
        self.assertEqual(
            self._notes("说明 `a\n# 标题\n  b` c\n"),
            "说明 `a\n# 标题\nb` c",
        )
        self.assertEqual(
            self._notes("说明 `a\n### Added\n  b` c\n"),
            "说明 `a\nb` c",
        )

    def test_blank_line_closes_an_empty_list_item(self) -> None:
        self.assertEqual(
            self._notes("-\n\n  paragraph\n    1. child\n"),
            "-\nparagraph\n1. child",
        )
        self.assertEqual(self._notes("-\n\n  - bar\n"), "-\n- bar")
        self.assertEqual(
            self._notes("-\n\n    code `x`\n"),
            "-\ncode `x`",
        )
        self.assertEqual(
            self._notes("-\n  -\n\n      code `x`\n"),
            "-\n-\ncode `x`",
        )
        self.assertEqual(
            self._notes("-\n  -\n\n  b\n    ***\n"),
            "-\n-\nb",
        )

    def test_setext_heading_underlines_close_the_paragraph(self) -> None:
        self.assertEqual(
            self._notes("说明 `a\n-\n  b` c\n"),
            "说明 `a\nb` c",
        )
        self.assertEqual(
            self._notes("说明 `a\n===\n说明 `b\n"),
            "说明 `a\n说明 `b",
        )
        self.assertEqual(
            self._notes("- `a\n  -\n  b` c\n"),
            "- `a\nb` c",
        )

    def test_trailing_whitespace_empty_markers_cannot_interrupt_paragraphs(self) -> None:
        for marker in ["1. ", "1.\t", "1.  ", "*\t"]:
            with self.subTest(marker=marker):
                self.assertEqual(
                    self._notes(f"说明 `a\n{marker}\n  b` c\n"),
                    f"说明 a {marker.strip()} b c",
                )

    def test_positive_paragraph_interruptions_split_blocks(self) -> None:
        self.assertEqual(self._notes("说明 `a\n* b` c\n"), "说明 `a\n* b` c")
        self.assertEqual(self._notes("说明 `a\n1. b` c\n"), "说明 `a\n1. b` c")
        self.assertEqual(self._notes("说明 `a\n1) b` c\n"), "说明 `a\n1) b` c")
        self.assertEqual(
            self._notes("- 说明 `foo\n  1. bar` 继续。\n"),
            "- 说明 `foo\n1. bar` 继续。",
        )

    def test_lazy_continuations_stay_in_the_open_paragraph(self) -> None:
        self.assertEqual(
            self._notes("  1. 说明 `foo\n    - bar` 继续。\n"),
            "1. 说明 foo - bar 继续。",
        )
        self.assertEqual(
            self._notes("-    说明 `foo\n    - bar` 继续。\n"),
            "-    说明 foo - bar 继续。",
        )
        self.assertEqual(self._notes("-    `a\n    -\nb` c\n"), "-    a - b c")
        self.assertEqual(
            self._notes("  1. 修复 `foo\n    1. 新增 `bar`\n"),
            "1. 修复 foo 1. 新增 bar`",
        )

    def test_blank_lines_keep_outer_list_container_indent(self) -> None:
        self.assertEqual(
            self._notes("- 外层\n\n    - 子项 `foo\n    - 子项 `bar`\n"),
            "- 外层\n- 子项 `foo\n- 子项 bar",
        )
        self.assertEqual(
            self._notes("- 外层\n  ### Added\n    - 子项 `foo\n    - 子项 `bar`\n"),
            "- 外层\n### Added\n- 子项 `foo\n- 子项 bar",
        )

    def test_indented_code_and_list_items_without_paragraphs_split(self) -> None:
        self.assertEqual(
            self._notes("    code `foo\n2. 列表 `bar`\n"),
            "code `foo\n2. 列表 bar",
        )
        self.assertEqual(
            self._notes("-\n  2. 子项 `foo\n  3. 子项 `bar`\n"),
            "-\n2. 子项 `foo\n3. 子项 bar",
        )
        self.assertEqual(
            self._notes("-" + " " * 5 + "code `foo\n  2. 子项 `bar`\n"),
            "-     code `foo\n2. 子项 bar",
        )

    def test_indented_code_lines_are_not_inline_parsed(self) -> None:
        self.assertEqual(
            self._notes("-" + " " * 5 + "`a\n" + " " * 6 + "+  b` c\n"),
            "-     `a\n+  b` c",
        )

    def test_wide_marker_spacing_and_tabs_make_item_code_or_paragraph(self) -> None:
        self.assertEqual(
            self._notes("-" + " " * 5 + "`a\n  b` c\n"),
            "-     `a\nb` c",
        )
        self.assertEqual(
            self._notes("- \t说明 `foo\n   bar` 继续。\n"),
            "- \t说明 foo bar 继续。",
        )
        self.assertEqual(
            self._notes("1.\n  text `a\n    - child` b\n"),
            "1.\ntext a - child b",
        )

    def test_content_indent_boundaries_and_tab_stops(self) -> None:
        self.assertEqual(
            self._notes("- 说明 `foo\n     * bar`\n"),
            "- 说明 `foo\n* bar`",
        )
        self.assertEqual(
            self._notes("- 说明 `foo\n      * bar`\n"),
            "- 说明 foo * bar",
        )
        self.assertEqual(
            self._notes("-  说明 `foo\n  2. bar`\n"),
            "-  说明 `foo\n2. bar`",
        )
        self.assertEqual(
            self._notes("- \t说明 `foo\n   2. bar`\n"),
            "- \t说明 `foo\n2. bar`",
        )
        self.assertEqual(
            self._notes("1.\n  2. `a\n  3. b` c\n"),
            "1.\n2. `a\n3. b` c",
        )
        self.assertEqual(
            self._notes("- a\n  \t- b `x\n  \t- c` y\n"),
            "- a\n- b `x\n- c` y",
        )

    def test_indented_code_blocks_merge_lines_at_block_level(self) -> None:
        self.assertEqual(
            self._notes("    * 说明 `a\n    * 说明 `b\n"),
            "* 说明 `a\n* 说明 `b",
        )
        self.assertEqual(
            self._notes("\t- 说明 `a\n\t- 说明 `b\n"),
            "- 说明 `a\n- 说明 `b",
        )
        self.assertEqual(
            _note_blocks("    * 说明 `a\n    * 说明 `b\n"),
            [(True, ["* 说明 `a", "* 说明 `b"])],
        )
        self.assertEqual(
            _note_blocks("\t- 说明 `a\n\t- 说明 `b\n"),
            [(True, ["- 说明 `a", "- 说明 `b"])],
        )

    def test_fenced_code_blocks_form_blocks_and_require_closing_indent(self) -> None:
        self.assertEqual(
            _note_blocks("```\n    ```\nx\n```\n"),
            [(True, ["```", "```", "x", "```"])],
        )
        self.assertEqual(
            _note_blocks("- ```\n  code\n  ```\n"),
            [(True, ["- ```", "code", "```"])],
        )
        self.assertEqual(
            _note_blocks("- ```\ncode\n```\n"),
            [(True, ["- ```"]), (False, ["code"]), (True, ["```"])],
        )

    def test_leading_zero_ordered_marker_has_start_number_one(self) -> None:
        # CommonMark: a start number may begin with zeros, so 01. counts as 1
        # and can interrupt a paragraph.
        self.assertEqual(
            self._notes("说明 `a\n01. b` c\n"),
            "说明 `a\n01. b` c",
        )
        self.assertEqual(
            self._notes("- a `foo\n  01. b` c\n"),
            "- a `foo\n01. b` c",
        )


class TestBuildManifest(unittest.TestCase):
    def test_builds_all_platforms_from_signatures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            manifest = build_manifest(
                "v1.2.3",
                "更新说明",
                "2026-12-22T00:00:00Z",
                BASE_URL + "/",
                assets_dir,
                PUBKEY,
            )
            self.assertEqual(manifest["version"], "1.2.3")
            self.assertEqual(manifest["notes"], "更新说明")
            self.assertEqual(manifest["pub_date"], "2026-12-22T00:00:00Z")
            platforms = manifest["platforms"]
            self.assertEqual(len(platforms), 7)
            entry = platforms["darwin-aarch64"]
            self.assertEqual(
                entry["url"],
                f"{BASE_URL}/Video-Fetch-v1.2.3-macOS.app.tar.gz",
            )
            self.assertEqual(
                entry["signature"],
                fake_signature(KEY_ID, "Video-Fetch-v1.2.3-macOS.app.tar.gz"),
            )
            self.assertEqual(
                platforms["windows-x86_64-msi"]["url"],
                f"{BASE_URL}/Video-Fetch-v1.2.3-Windows-x64.msi",
            )

    def test_any_missing_signature_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            (assets_dir / "Video-Fetch-v1.2.3-Windows-x64.msi.sig").unlink()
            with self.assertRaises(MissingSignature) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            self.assertIn("windows-x86_64-msi", str(raised.exception))

    def test_missing_installer_asset_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            (assets_dir / "Video-Fetch-v1.2.3-Windows-arm64.exe").unlink()
            with self.assertRaises(MissingAsset) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            message = str(raised.exception)
            self.assertIn("windows-aarch64-nsis", message)
            self.assertIn("Video-Fetch-v1.2.3-Windows-arm64.exe", message)

    def test_truncated_signature_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            truncated = raw_signature(b"Ed" + KEY_ID + b"\x02" * 8)
            (assets_dir / "Video-Fetch-v1.2.3-macOS.app.tar.gz.sig").write_text(
                truncated, encoding="utf-8"
            )
            with self.assertRaises(SignatureKeyMismatch) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            message = str(raised.exception)
            self.assertIn("darwin-aarch64", message)
            self.assertIn("is 18 bytes", message)

    def test_signature_with_unknown_algorithm_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            mislabeled = raw_signature(b"XX" + KEY_ID + b"\x02" * 64)
            (assets_dir / "Video-Fetch-v1.2.3-Linux-arm64.AppImage.sig").write_text(
                mislabeled, encoding="utf-8"
            )
            with self.assertRaises(SignatureKeyMismatch) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            message = str(raised.exception)
            self.assertIn("linux-aarch64-appimage", message)
            self.assertIn("unknown algorithm", message)

    def test_truncated_global_signature_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            short_global = raw_signature(b"Ed" + KEY_ID + b"\x02" * 64, b"\x03" * 32)
            (assets_dir / "Video-Fetch-v1.2.3-Windows-x64.msi.sig").write_text(
                short_global, encoding="utf-8"
            )
            with self.assertRaises(SignatureKeyMismatch) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            message = str(raised.exception)
            self.assertIn("windows-x86_64-msi", message)
            self.assertIn("expected 64", message)

    def test_truncated_pubkey_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            short_pubkey = base64.b64encode(
                b"Ed" + KEY_ID + b"\x01" * 16
            ).decode()
            pubkey_doc = base64.b64encode(
                (
                    "untrusted comment: minisign public key: 390734E25BA11E24\n"
                    f"{short_pubkey}\n"
                ).encode()
            ).decode()
            with self.assertRaises(SignatureKeyMismatch) as raised:
                build_manifest(
                    VERSION,
                    "",
                    "2026-12-22T00:00:00Z",
                    BASE_URL,
                    assets_dir,
                    pubkey_doc,
                )
            self.assertIn("invalid updater pubkey", str(raised.exception))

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
            (assets_dir / "Video-Fetch-v1.2.3-Linux-x86_64.AppImage.sig").write_text(
                "not-a-minisign-signature", encoding="utf-8"
            )
            with self.assertRaises(SignatureKeyMismatch) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            self.assertIn("linux-x86_64-appimage", str(raised.exception))

    def test_signature_bound_to_another_version_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            (assets_dir / "Video-Fetch-v1.2.3-Windows-x64.msi.sig").write_text(
                fake_signature(KEY_ID, "Video-Fetch-v1.2.3-Windows-x64.msi", "0.4.10"),
                encoding="utf-8",
            )
            with self.assertRaises(SignedVersionMismatch) as raised:
                build_manifest(
                    VERSION, "", "2026-12-22T00:00:00Z", BASE_URL, assets_dir, PUBKEY
                )
            message = str(raised.exception)
            self.assertIn("windows-x86_64-msi", message)
            self.assertIn("0.4.10", message)

    def test_signature_without_version_binding_fails_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            assets_dir = Path(tmp)
            seed_assets(assets_dir)
            (assets_dir / "Video-Fetch-v1.2.3-Linux-x86_64.AppImage.sig").write_text(
                fake_signature(KEY_ID, "Video-Fetch-v1.2.3-Linux-x86_64.AppImage", None),
                encoding="utf-8",
            )
            with self.assertRaises(SignedVersionMismatch) as raised:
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

            (assets_dir / "Video-Fetch-v1.2.3-Linux-arm64.AppImage.sig").unlink()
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

    def test_cli_fails_when_an_installer_asset_is_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "artifacts"
            assets_dir.mkdir()
            seed_assets(assets_dir)
            (assets_dir / "Video-Fetch-v1.2.3-macOS.app.tar.gz").unlink()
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

    def test_cli_fails_when_changelog_lacks_the_release_section(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            assets_dir = root / "artifacts"
            assets_dir.mkdir()
            seed_assets(assets_dir)
            changelog = root / "CHANGELOG.md"
            changelog.write_text(
                "# Changelog\n\n## [0.4.10] - 2026-12-14\n\n- old\n",
                encoding="utf-8",
            )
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
