#!/usr/bin/env python3
"""Unit tests for folding a draft release's What's Changed list into details."""

from __future__ import annotations

import io
import json
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

from collapse_whats_changed import (
    DETAILS_CLOSE,
    DETAILS_OPEN,
    CollapseError,
    build_patch,
    collapse_whats_changed,
    main,
    verify_patched,
)

HEADING = "## What's Changed"
COMPARE = (
    "**Full Changelog**: "
    "https://github.com/asthetik/video-fetch/compare/v0.4.10...v0.5.0"
)
BULLETS = [
    "* feat: first change by @asthetik in https://github.com/asthetik/video-fetch/pull/1",
    "* fix: second change by @asthetik in https://github.com/asthetik/video-fetch/pull/2",
    "* docs: third change by @asthetik in https://github.com/asthetik/video-fetch/pull/3",
]


def generated(bullets: list[str], leading_blank: bool = False) -> str:
    head = [HEADING]
    if leading_blank:
        head.append("")
    return "\n".join([*head, *bullets, "", "", COMPARE])


def draft_release(body: str) -> dict:
    return {
        "databaseId": 123,
        "isDraft": True,
        "tagName": "v0.5.0",
        "body": body,
    }


def collapsed(
    bullets: list[str],
    entries: list[str] | None = None,
    tail: list[str] | None = None,
) -> list[str]:
    entries = bullets if entries is None else entries
    count = sum(1 for line in entries if line.lstrip().startswith(("* ", "- ")))
    return [
        HEADING,
        "",
        DETAILS_OPEN,
        f"<summary>展开查看 {count} 条 PR 列表</summary>",
        "",
        *entries,
        "",
        DETAILS_CLOSE,
        "",
        *(tail or []),
        COMPARE,
    ]


class CollapseWhatsChanged(unittest.TestCase):
    def test_wraps_the_bullet_list_in_a_collapsed_details_block(self) -> None:
        body = generated(BULLETS)
        self.assertEqual(
            collapse_whats_changed(body).splitlines(), collapsed(BULLETS)
        )

    def test_handles_generated_notes_with_a_blank_after_the_heading(self) -> None:
        body = generated(BULLETS, leading_blank=True)
        self.assertEqual(
            collapse_whats_changed(body).splitlines(), collapsed(BULLETS)
        )

    def test_keeps_notes_before_the_heading_and_lines_after_compare(self) -> None:
        body = "\n".join(
            [
                "# Video Fetch v0.5.0",
                "",
                "Some hand-written notes.",
                "",
                generated(BULLETS),
                "",
                "trailing text",
            ]
        )
        result = collapse_whats_changed(body)
        self.assertTrue(
            result.startswith("# Video Fetch v0.5.0\n\nSome hand-written notes.\n\n")
        )
        self.assertTrue(result.endswith(COMPARE + "\n\ntrailing text"))
        self.assertEqual(result.count("<details>"), 1)

    def test_is_idempotent(self) -> None:
        once = collapse_whats_changed(generated(BULLETS))
        self.assertEqual(collapse_whats_changed(once), once)

    def test_keeps_bullet_text_verbatim_and_in_order(self) -> None:
        body = generated(BULLETS)
        result = collapse_whats_changed(body).splitlines()
        for bullet in BULLETS:
            self.assertIn(bullet, result)
        self.assertEqual(
            [line for line in result if line.startswith("* ")], BULLETS
        )

    def test_keeps_sections_after_the_list_outside_the_block(self) -> None:
        contributor = "* @newcomer made their first contribution in https://github.com/asthetik/video-fetch/pull/4"
        body = generated(BULLETS).replace(
            "\n\n\n" + COMPARE,
            f"\n\n## New Contributors\n{contributor}\n\n\n" + COMPARE,
        )
        result = collapse_whats_changed(body)
        self.assertEqual(
            result.splitlines(),
            collapsed(BULLETS, tail=["## New Contributors", contributor, "", ""]),
        )
        self.assertIn("<summary>展开查看 3 条 PR 列表</summary>", result)
        self.assertEqual(collapse_whats_changed(result), result)

    def test_rejects_non_bullet_lines_in_the_list(self) -> None:
        with self.assertRaises(CollapseError):
            collapse_whats_changed(generated([*BULLETS, "#123 is not a heading"]))
        with self.assertRaises(CollapseError):
            collapse_whats_changed(generated(["```", "code <details>", "```"]))

    def test_accepts_dash_bullets(self) -> None:
        body = generated(["- one", "- two"])
        self.assertIn(
            "<summary>展开查看 2 条 PR 列表</summary>", collapse_whats_changed(body)
        )

    def test_escapes_html_in_bullets_before_wrapping(self) -> None:
        bullets = [
            "* fix: close </details> early by @asthetik in https://github.com/asthetik/video-fetch/pull/7",
            "* fix: nested <details> and <!-- comment by @asthetik in https://github.com/asthetik/video-fetch/pull/8",
            "* fix: <summary>looks like markup</summary> by @asthetik in https://github.com/asthetik/video-fetch/pull/9",
            *BULLETS,
        ]
        result = collapse_whats_changed(generated(bullets))
        escaped = [line.replace("<", "&lt;") for line in bullets]
        self.assertEqual(result.splitlines(), collapsed(escaped))
        self.assertEqual(result.count("<details>"), 1)
        self.assertEqual(result.count("</details>"), 1)
        self.assertEqual(result.count("<!--"), 0)
        self.assertNotIn("<summary>looks", result)
        self.assertEqual(collapse_whats_changed(result), result)

    def test_leaves_backtick_code_spans_untouched(self) -> None:
        bullets = [
            "* fix: keep `Vec<T>` and `</details>` spans by @asthetik in https://github.com/asthetik/video-fetch/pull/10",
            "* fix: `</details>` in code and <details> in text by @asthetik in https://github.com/asthetik/video-fetch/pull/11",
            *BULLETS,
        ]
        result = collapse_whats_changed(generated(bullets))
        expected = [
            bullets[0],
            "* fix: `</details>` in code and &lt;details> in text by @asthetik in https://github.com/asthetik/video-fetch/pull/11",
            *BULLETS,
        ]
        self.assertEqual(result.splitlines(), collapsed(expected))
        self.assertEqual(
            [line.strip() for line in result.splitlines() if line.strip() == DETAILS_CLOSE],
            [DETAILS_CLOSE],
        )
        self.assertEqual(collapse_whats_changed(result), result)

    def test_handles_longer_code_spans_and_escaped_backticks(self) -> None:
        bullets = [
            "* fix: ``code with ` and <details>`` by @asthetik in https://github.com/asthetik/video-fetch/pull/12",
            "* fix: \\`escaped\\` then <details> by @asthetik in https://github.com/asthetik/video-fetch/pull/13",
            "* fix: unbalanced ` tick and </details> by @asthetik in https://github.com/asthetik/video-fetch/pull/14",
            *BULLETS,
        ]
        result = collapse_whats_changed(generated(bullets))
        expected = [
            bullets[0],
            "* fix: \\`escaped\\` then &lt;details> by @asthetik in https://github.com/asthetik/video-fetch/pull/13",
            "* fix: unbalanced ` tick and &lt;/details> by @asthetik in https://github.com/asthetik/video-fetch/pull/14",
            *BULLETS,
        ]
        self.assertEqual(result.splitlines(), collapsed(expected))
        self.assertEqual(collapse_whats_changed(result), result)

    def test_treats_the_list_as_folded_only_when_details_wraps_it(self) -> None:
        before = "\n".join([HEADING, DETAILS_CLOSE, *BULLETS, DETAILS_OPEN, "", COMPARE])
        with self.assertRaises(CollapseError):
            collapse_whats_changed(before)
        after = generated([*BULLETS, DETAILS_OPEN, DETAILS_CLOSE])
        with self.assertRaises(CollapseError):
            collapse_whats_changed(after)
        empty_block = "\n".join([HEADING, DETAILS_OPEN, DETAILS_CLOSE, "* <img>", "", COMPARE])
        with self.assertRaises(CollapseError):
            collapse_whats_changed(empty_block)
        summary_only = "\n".join(
            [
                HEADING,
                DETAILS_OPEN,
                "<summary>展开查看 0 条 PR 列表</summary>",
                DETAILS_CLOSE,
                "* <img>",
                "",
                COMPARE,
            ]
        )
        with self.assertRaises(CollapseError):
            collapse_whats_changed(summary_only)
        no_summary = "\n".join([HEADING, DETAILS_OPEN, "* <img>", DETAILS_CLOSE, "", COMPARE])
        with self.assertRaises(CollapseError):
            collapse_whats_changed(no_summary)
        early_close = "\n".join(
            [
                HEADING,
                DETAILS_OPEN,
                DETAILS_CLOSE,
                "<summary>展开查看 1 条 PR 列表</summary>",
                "* <img>",
                DETAILS_CLOSE,
                "",
                COMPARE,
            ]
        )
        with self.assertRaises(CollapseError):
            collapse_whats_changed(early_close)
        bullet_before_summary = "\n".join(
            [
                HEADING,
                DETAILS_OPEN,
                "* <img>",
                "<summary>展开查看 1 条 PR 列表</summary>",
                DETAILS_CLOSE,
                "",
                COMPARE,
            ]
        )
        with self.assertRaises(CollapseError):
            collapse_whats_changed(bullet_before_summary)

    def test_rejects_indented_code_bullets_and_headings(self) -> None:
        with self.assertRaises(CollapseError):
            collapse_whats_changed(generated(["    * indented code bullet", *BULLETS]))
        indented_heading = "\n".join(
            [HEADING, *BULLETS, "    # indented code", "* <img>", "", COMPARE]
        )
        with self.assertRaises(CollapseError):
            collapse_whats_changed(indented_heading)

    def test_accepts_a_subheading_indented_up_to_three_spaces(self) -> None:
        contributor = "* @newcomer made their first contribution in https://github.com/asthetik/video-fetch/pull/4"
        body = generated(BULLETS).replace(
            "\n\n\n" + COMPARE,
            f"\n\n  ## New Contributors\n{contributor}\n\n\n" + COMPARE,
        )
        self.assertEqual(
            collapse_whats_changed(body).splitlines(),
            collapsed(
                BULLETS,
                tail=["  ## New Contributors", contributor, "", ""],
            ),
        )

    def test_returns_an_old_style_fold_unchanged(self) -> None:
        contributor = "* @newcomer made their first contribution in https://github.com/asthetik/video-fetch/pull/4"
        old = "\n".join(
            [
                HEADING,
                "",
                DETAILS_OPEN,
                "<summary>展开查看 3 条 PR 列表</summary>",
                "",
                *BULLETS,
                "## New Contributors",
                contributor,
                "",
                DETAILS_CLOSE,
                "",
                COMPARE,
            ]
        )
        self.assertEqual(collapse_whats_changed(old), old)

    def test_preserves_line_endings_outside_the_list(self) -> None:
        # GitHub stores LF only; this pins the byte-for-byte contract for any
        # other line ending: kept lines stay as they were, the wrapper uses LF.
        body = "\r\n".join([HEADING, *BULLETS, "", "", COMPARE])
        result = collapse_whats_changed(body)
        self.assertTrue(
            result.startswith(f"{HEADING}\r\n\n{DETAILS_OPEN}\n<summary>展开查看 3 条 PR 列表</summary>")
        )
        for bullet in BULLETS:
            self.assertIn(bullet + "\r\n", result)
        self.assertTrue(
            result.endswith(f"\n\n{DETAILS_CLOSE}\n\n{COMPARE}")
        )
        self.assertTrue(result.startswith(f"{HEADING}\r\n\n{DETAILS_OPEN}\n"))

    def test_does_not_split_bullets_on_unicode_line_separators(self) -> None:
        bullet = "* feat: keep \u2028 separator by @asthetik in https://github.com/asthetik/video-fetch/pull/6"
        result = collapse_whats_changed(generated([bullet]))
        self.assertIn(bullet, result)
        self.assertIn("<summary>展开查看 1 条 PR 列表</summary>", result)

    def test_missing_heading_raises(self) -> None:
        with self.assertRaises(CollapseError):
            collapse_whats_changed("* lonely bullet\n\n" + COMPARE)

    def test_missing_compare_link_raises(self) -> None:
        with self.assertRaises(CollapseError):
            collapse_whats_changed("\n".join([HEADING, *BULLETS]))

    def test_section_without_bullets_raises(self) -> None:
        with self.assertRaises(CollapseError):
            collapse_whats_changed(f"{HEADING}\n\nplain paragraph\n\n{COMPARE}")

    def test_returns_body_with_trailing_newline_unchanged(self) -> None:
        body = generated(BULLETS) + "\n"
        self.assertEqual(
            collapse_whats_changed(body).splitlines(), collapsed(BULLETS)
        )
        self.assertTrue(collapse_whats_changed(body).endswith("v0.5.0\n"))

    def test_returns_an_empty_body_unchanged(self) -> None:
        self.assertEqual(collapse_whats_changed(""), "")
        self.assertEqual(collapse_whats_changed("\n\n"), "\n\n")

    def test_stays_idempotent_after_edits_next_to_the_block(self) -> None:
        once = collapse_whats_changed(generated(BULLETS))
        edited = once.replace(DETAILS_OPEN, DETAILS_OPEN + "\nhand note", 1)
        edited = edited.replace(
            DETAILS_CLOSE, DETAILS_CLOSE + "\n\n* note added by hand", 1
        )
        self.assertEqual(collapse_whats_changed(edited), edited)


class BuildPatch(unittest.TestCase):
    def test_maps_release_view_json_to_a_patch_payload(self) -> None:
        payload = build_patch(draft_release(generated(BULLETS)))
        self.assertEqual(payload["tag_name"], "v0.5.0")
        self.assertEqual(payload["body"].splitlines(), collapsed(BULLETS))

    def test_rejects_non_draft_or_incomplete_release_json(self) -> None:
        release = draft_release(generated(BULLETS))
        cases = [
            {**release, "isDraft": False},
            {key: value for key, value in release.items() if key != "isDraft"},
            {key: value for key, value in release.items() if key != "databaseId"},
            {**release, "databaseId": True},
            {**release, "databaseId": 0},
            {**release, "databaseId": "123"},
            {key: value for key, value in release.items() if key != "tagName"},
            {**release, "tagName": ""},
            {key: value for key, value in release.items() if key != "body"},
            {**release, "body": None},
            ["not", "an", "object"],
        ]
        for case in cases:
            with self.subTest(case=case):
                with self.assertRaises(CollapseError):
                    build_patch(case)


class VerifyPatched(unittest.TestCase):
    def setUp(self) -> None:
        self.release = draft_release(generated(BULLETS))
        self.payload = build_patch(self.release)
        self.patched = {
            "id": self.release["databaseId"],
            "draft": True,
            "tag_name": self.payload["tag_name"],
            "body": self.payload["body"],
        }

    def test_accepts_a_patch_response_that_keeps_the_draft(self) -> None:
        self.assertEqual(verify_patched(self.release, self.patched), self.payload)

    def test_rejects_a_release_that_is_no_longer_a_draft(self) -> None:
        with self.assertRaises(CollapseError):
            verify_patched(self.release, {**self.patched, "draft": False})

    def test_rejects_a_renamed_tag(self) -> None:
        with self.assertRaises(CollapseError):
            verify_patched(self.release, {**self.patched, "tag_name": "untagged-abc"})

    def test_rejects_a_body_that_lost_the_folding(self) -> None:
        with self.assertRaises(CollapseError):
            verify_patched(self.release, {**self.patched, "body": self.release["body"]})

    def test_rejects_a_response_for_another_release(self) -> None:
        with self.assertRaises(CollapseError):
            verify_patched(self.release, {**self.patched, "id": 999})

    def test_rejects_a_non_object_patch_response(self) -> None:
        with self.assertRaises(CollapseError):
            verify_patched(self.release, [])


class Cli(unittest.TestCase):
    def test_writes_the_patch_payload(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "draft-release.json"
            source.write_text(
                json.dumps(draft_release(generated(BULLETS)), ensure_ascii=False),
                encoding="utf-8",
            )
            out = io.StringIO()
            with redirect_stdout(out):
                code = main([str(source)])
            self.assertEqual(code, 0)
            payload = json.loads(out.getvalue())
            self.assertEqual(payload["tag_name"], "v0.5.0")
            self.assertIn("<details>", payload["body"])
            self.assertIn("<summary>展开查看 3 条 PR 列表</summary>", payload["body"])

    def test_fails_loud_on_unexpected_notes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "draft-release.json"
            source.write_text(
                json.dumps(draft_release("no sections here")),
                encoding="utf-8",
            )
            err = io.StringIO()
            out = io.StringIO()
            with redirect_stderr(err), redirect_stdout(out):
                code = main([str(source)])
            self.assertEqual(code, 1)
            self.assertEqual(out.getvalue(), "")
            self.assertIn("## What's Changed", err.getvalue())

    def test_verify_mode_accepts_the_patched_draft(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            release = draft_release(generated(BULLETS))
            payload = build_patch(release)
            patched = {
                "id": release["databaseId"],
                "draft": True,
                "tag_name": payload["tag_name"],
                "body": payload["body"],
            }
            source = Path(tmp) / "draft-release.json"
            response = Path(tmp) / "patched-draft-release.json"
            source.write_text(json.dumps(release, ensure_ascii=False), encoding="utf-8")
            response.write_text(json.dumps(patched, ensure_ascii=False), encoding="utf-8")
            out = io.StringIO()
            with redirect_stdout(out):
                code = main([str(source), "--verify", str(response)])
            self.assertEqual(code, 0)
            self.assertIn("verified draft release v0.5.0", out.getvalue())

    def test_verify_mode_fails_on_a_changed_tag(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            release = draft_release(generated(BULLETS))
            payload = build_patch(release)
            patched = {
                "id": release["databaseId"],
                "draft": True,
                "tag_name": "untagged-abc",
                "body": payload["body"],
            }
            source = Path(tmp) / "draft-release.json"
            response = Path(tmp) / "patched-draft-release.json"
            source.write_text(json.dumps(release, ensure_ascii=False), encoding="utf-8")
            response.write_text(json.dumps(patched, ensure_ascii=False), encoding="utf-8")
            err = io.StringIO()
            with redirect_stderr(err), redirect_stdout(io.StringIO()):
                code = main([str(source), "--verify", str(response)])
            self.assertEqual(code, 1)
            self.assertIn("tag changed", err.getvalue())


if __name__ == "__main__":
    unittest.main()
