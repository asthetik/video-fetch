"""Unit tests for check_cargo_lock_downgrades.

Run from scripts/: python -m unittest discover -p "test_*.py"
"""

import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path

import check_cargo_lock_downgrades as guard


def lock_text(*packages: tuple[str, str, list[str]]) -> str:
    """A minimal Cargo.lock carrying (name, version, dependencies) triples."""
    lines = ["version = 4", ""]
    for name, version, deps in packages:
        lines += ["[[package]]", f'name = "{name}"', f'version = "{version}"']
        if deps:
            joined = ", ".join(f'"{dep}"' for dep in deps)
            lines.append(f"dependencies = [{joined}]")
        lines.append("")
    return "\n".join(lines)


class FindRegressionsTests(unittest.TestCase):
    def test_clean_when_unchanged(self):
        text = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", []),
        )
        self.assertEqual(guard.find_regressions(text, text), [])

    def test_edge_relink_downgrade_is_flagged(self):
        # The 2026-12-13 incident shape: both windows-sys entries remain in
        # the lock; only the unchanged dependent's link moved down.
        old = lock_text(
            ("app", "0.4.9", ["gio-sys 0.22.11"]),
            ("gio-sys", "0.22.11", ["windows-sys 0.61.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["gio-sys 0.22.11"]),
            ("gio-sys", "0.22.11", ["windows-sys 0.60.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        regressions = guard.find_regressions(old, new)
        self.assertEqual(len(regressions), 1)
        self.assertIn("gio-sys 0.22.11", regressions[0])
        self.assertIn("windows-sys re-linked 0.61.2 -> 0.60.2", regressions[0])

    def test_changed_dependent_is_skipped(self):
        # Documented trade-off: a new release of the dependent may legitimately
        # pick an older transitive, so its edges are not compared. A downgrade
        # riding along with the dependent's own bump in one regeneration is
        # not flagged by design.
        old = lock_text(
            ("app", "0.4.9", ["crate-a 1.0.0"]),
            ("crate-a", "1.0.0", ["windows-sys 0.61.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["crate-a 1.1.0"]),
            ("crate-a", "1.1.0", ["windows-sys 0.60.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        self.assertEqual(guard.find_regressions(old, new), [])

    def test_dropped_package_is_not_a_regression(self):
        old = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", ["gone 1.0.0"]),
            ("gone", "1.0.0", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", []),
        )
        self.assertEqual(guard.find_regressions(old, new), [])

    def test_package_version_downgrade_is_flagged(self):
        old = lock_text(("app", "0.4.9", ["crate-a 2.0.0"]), ("crate-a", "2.0.0", []))
        new = lock_text(("app", "0.4.9", ["crate-a 1.9.0"]), ("crate-a", "1.9.0", []))
        regressions = guard.find_regressions(old, new)
        # The same drop also re-links the dependent, so the edge rule fires
        # alongside the package rule; both statements are true.
        self.assertTrue(
            any("package crate-a" in regression for regression in regressions),
            regressions,
        )

    def test_package_upgrade_is_clean(self):
        old = lock_text(("app", "0.4.9", ["crate-a 1.9.0"]), ("crate-a", "1.9.0", []))
        new = lock_text(("app", "0.4.9", ["crate-a 2.0.0"]), ("crate-a", "2.0.0", []))
        self.assertEqual(guard.find_regressions(old, new), [])

    def test_vanished_version_whose_referencers_dropped_it_is_clean(self):
        # schemars 0.9.0/1.2.3 disappeared once serde_with's feature-driven
        # schemars edge vanished (the feature set shifted with upstream
        # upgrades) while the tauri family still links the 0.8.22 line.
        # serde_with itself is still in the graph, unchanged, without the
        # dependency — that is upstream's resolution shape, not a downgrade.
        old = lock_text(
            ("app", "0.4.9", ["serde-with 3.25.0"]),
            ("serde-with", "3.25.0", ["schemars 0.9.0", "schemars 1.2.3"]),
            ("schemars", "0.9.0", []),
            ("schemars", "1.2.3", []),
            ("schemars", "0.8.22", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["serde-with 3.25.0", "tauri-plugin 2.8.1"]),
            ("serde-with", "3.25.0", []),
            ("tauri-plugin", "2.8.1", ["schemars 0.8.22"]),
            ("schemars", "0.8.22", []),
        )
        self.assertEqual(guard.find_regressions(old, new), [])

    def test_unreferenced_package_downgrade_is_flagged(self):
        # The root crate has no inbound referencer; the package rule must not
        # mistake that for an upward explanation.
        old = lock_text(("video-fetch", "0.4.9", []))
        new = lock_text(("video-fetch", "0.4.8", []))
        regressions = guard.find_regressions(old, new)
        self.assertEqual(len(regressions), 1)
        self.assertIn("package video-fetch", regressions[0])

    def test_allowlist_exempts_exact_edge_only(self):
        old = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", ["windows-sys 0.61.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", ["windows-sys 0.60.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        exact = (("crate-a", "0.1.0", "windows-sys", "0.61.2", "0.60.2", "upstream yank"),)
        self.assertEqual(guard.find_regressions(old, new, allowlist=exact), [])
        for label, entry in [
            ("wrong dependent", ("crate-b", "0.1.0", "windows-sys", "0.61.2", "0.60.2", "x")),
            (
                "wrong dependent version",
                ("crate-a", "0.0.9", "windows-sys", "0.61.2", "0.60.2", "stale"),
            ),
            ("wrong old", ("crate-a", "0.1.0", "windows-sys", "0.60.2", "0.60.2", "x")),
            ("wrong new", ("crate-a", "0.1.0", "windows-sys", "0.61.2", "0.30.2", "x")),
        ]:
            with self.subTest(label):
                near_miss = (entry,)
                self.assertEqual(
                    len(guard.find_regressions(old, new, allowlist=near_miss)), 1, label
                )

    def test_allowlist_exempts_package_line(self):
        # An upstream yank: the old line disappears and an unchanged
        # dependent re-links down. One reviewed entry must clear BOTH the
        # package-line finding and the edge finding.
        old = lock_text(
            ("app", "0.4.9", ["win 1.0.0"]),
            ("win", "1.0.0", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["win 0.9.0"]),
            ("win", "0.9.0", []),
        )
        self.assertEqual(len(guard.find_regressions(old, new)), 2)
        entry = (("app", "0.4.9", "win", "1.0.0", "0.9.0", "upstream yank"),)
        self.assertEqual(guard.find_regressions(old, new, allowlist=entry), [])

    def test_versionless_dependency_resolves_single_version(self):
        old = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", ["winapi-util"]),
            ("winapi-util", "0.1.11", ["windows-sys 0.61.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", ["winapi-util"]),
            ("winapi-util", "0.1.11", ["windows-sys 0.60.2"]),
            ("windows-sys", "0.60.2", []),
            ("windows-sys", "0.61.2", []),
        )
        regressions = guard.find_regressions(old, new)
        self.assertEqual(len(regressions), 1)
        self.assertIn("winapi-util 0.1.11", regressions[0])

    def test_source_qualified_dependency_edges_are_compared(self):
        # Cargo.lock v4 writes "name version (source)" when a name comes from
        # several sources. Both locks carry two win lines, so a versionless
        # fallback is ambiguous — only the explicit version token (the third
        # element being the source) keeps the edge resolvable.
        source = "(registry+https://github.com/rust-lang/crates.io-index)"
        old = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", [f"win 1.0.0 {source}"]),
            ("win", "1.0.0", []),
            ("win", "2.0.0", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["crate-a 0.1.0"]),
            ("crate-a", "0.1.0", [f"win 0.9.0 {source}"]),
            ("win", "0.9.0", []),
            ("win", "2.0.0", []),
        )
        regressions = guard.find_regressions(old, new)
        self.assertTrue(
            any("re-linked 1.0.0 -> 0.9.0" in regression for regression in regressions),
            regressions,
        )

    def test_ambiguous_versionless_dependency_is_skipped_but_others_fire(self):
        old = lock_text(
            ("app", "0.4.9", ["dep-a 1.0.0", "dep-b 1.0.0"]),
            ("dep-a", "1.0.0", ["win"]),  # ambiguous, two win versions
            ("dep-b", "1.0.0", ["win 1.0.0"]),
            ("win", "0.9.0", []),
            ("win", "1.0.0", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["dep-a 1.0.0", "dep-b 1.0.0"]),
            ("dep-a", "1.0.0", ["win"]),
            ("dep-b", "1.0.0", ["win 0.9.0"]),
            ("win", "0.9.0", []),
            ("win", "1.0.0", []),
        )
        regressions = guard.find_regressions(old, new)
        self.assertEqual(len(regressions), 1, regressions)
        self.assertIn("dep-b 1.0.0", regressions[0])

    def test_prerelease_ordering(self):
        self.assertTrue(guard.version_lt("1.0.0-beta.2", "1.0.0"))
        self.assertTrue(guard.version_lt("1.0.0-beta.2", "1.0.0-beta.10"))
        self.assertFalse(guard.version_lt("1.0.0", "1.0.0-beta.2"))
        # Numeric identifiers sort below alphanumeric ones.
        self.assertTrue(guard.version_lt("1.0.0-2", "1.0.0-beta"))
        self.assertFalse(guard.version_lt("1.0.0-beta", "1.0.0-2"))
        # A shorter identifier list sorts below its own prefix extension.
        self.assertTrue(guard.version_lt("1.0.0-beta", "1.0.0-beta.2"))
        self.assertFalse(guard.version_lt("1.0.0-beta.2", "1.0.0-beta"))
        # Build metadata is ignored for ordering.
        self.assertFalse(guard.version_lt("1.0.0+build7", "1.0.0"))
        self.assertFalse(guard.version_lt("1.0.0", "1.0.0+build7"))
        old = lock_text(
            ("crate-a", "0.1.0", ["win 1.0.0"]),
            ("win", "1.0.0", []),
        )
        new = lock_text(
            ("crate-a", "0.1.0", ["win 1.0.0-beta.2"]),
            ("win", "1.0.0-beta.2", []),
        )
        regressions = guard.find_regressions(old, new)
        self.assertTrue(
            any("re-linked 1.0.0 -> 1.0.0-beta.2" in regression for regression in regressions),
            regressions,
        )

    def test_uncomparable_versions_are_skipped(self):
        # A referencer keeps the line inside the package rule so the
        # uncomparable guard itself is exercised, not the referencer
        # exemption.
        old = lock_text(
            ("app", "0.4.9", ["crate-a weird-version"]),
            ("crate-a", "weird-version", []),
        )
        new = lock_text(
            ("app", "0.4.9", ["crate-a another-version"]),
            ("crate-a", "another-version", []),
        )
        self.assertEqual(guard.find_regressions(old, new), [])

    def test_invalid_toml_is_a_usage_error(self):
        with self.assertRaises(SystemExit) as caught:
            guard.find_regressions("not a lock", "also not")
        self.assertEqual(caught.exception.code, 2)


def _git(repo: Path, *args: str) -> None:
    subprocess.run(
        ["git", *args],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    )


def _commit_lock(repo: Path, text: str, message: str) -> None:
    lock = repo / "src-tauri" / "Cargo.lock"
    lock.parent.mkdir(parents=True, exist_ok=True)
    lock.write_text(text, encoding="utf-8")
    _git(repo, "add", ".")
    _git(
        repo,
        "-c",
        "user.email=guard@test",
        "-c",
        "user.name=guard",
        "commit",
        "-q",
        "-m",
        message,
    )


class CliTests(unittest.TestCase):
    def _write(self, directory: Path, name: str, text: str) -> Path:
        path = directory / name
        path.write_text(text, encoding="utf-8")
        return path

    def test_cli_exit_codes(self):
        clean = lock_text(("crate-a", "1.0.0", []))
        old = lock_text(("crate-a", "1.0.0", ["win 0.61.2"]), ("win", "0.61.2", []))
        new = lock_text(("crate-a", "1.0.0", ["win 0.60.2"]), ("win", "0.60.2", []))
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            clean_old = self._write(tmp_path, "clean-old.lock", clean)
            clean_new = self._write(tmp_path, "clean-new.lock", clean)
            old_path = self._write(tmp_path, "old.lock", old)
            new_path = self._write(tmp_path, "new.lock", new)

            stdout = io.StringIO()
            with contextlib.redirect_stdout(stdout):
                code = guard.main(["--old", str(clean_old), "--new", str(clean_new)])
            self.assertEqual(code, 0)
            self.assertIn("clean", stdout.getvalue())

            stderr = io.StringIO()
            with contextlib.redirect_stderr(stderr), contextlib.redirect_stdout(io.StringIO()):
                code = guard.main(["--old", str(old_path), "--new", str(new_path)])
            self.assertEqual(code, 1)
            self.assertIn("ALLOWLIST", stderr.getvalue())

            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as caught:
                guard.main([])
            self.assertEqual(caught.exception.code, 2)

    def test_unreadable_lock_files_exit_2(self):
        existing = lock_text(("crate-a", "1.0.0", []))
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            existing_path = self._write(tmp_path, "lock.lock", existing)
            missing = str(tmp_path / "does-not-exist.lock")
            for argv in (
                ["--old", missing, "--new", str(existing_path)],
                ["--old", str(existing_path), "--new", missing],
            ):
                with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(
                    SystemExit
                ) as caught:
                    guard.main(argv)
                self.assertEqual(caught.exception.code, 2, argv)

    def test_base_uses_merge_base_not_branch_tip(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _git(repo, "init", "-q", "-b", "main")
            base = lock_text(("crate-a", "1.0.0", []))
            _commit_lock(repo, base, "base")
            _git(repo, "checkout", "-q", "-b", "feature")
            feature = lock_text(("crate-a", "1.1.0", []))
            _commit_lock(repo, feature, "feature upgrade")
            _git(repo, "checkout", "-q", "main")
            moved_main = lock_text(("crate-a", "2.0.0", []))
            _commit_lock(repo, moved_main, "main moved on")
            _git(repo, "checkout", "-q", "feature")
            with contextlib.chdir(repo):
                stdout = io.StringIO()
                with contextlib.redirect_stdout(stdout):
                    code = guard.main(["--base", "main"])
            # The merge-base is the 1.0.0 lock; feature's 1.1.0 is an
            # upgrade. Comparing against main's TIP (2.0.0) would report a
            # downgrade instead.
            self.assertEqual(code, 0, stdout.getvalue())
            self.assertIn("clean", stdout.getvalue())

    def test_base_resolution_failure_exits_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _git(repo, "init", "-q", "-b", "main")
            _commit_lock(repo, lock_text(("crate-a", "1.0.0", [])), "base")
            with contextlib.chdir(repo):
                with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(
                    SystemExit
                ) as caught:
                    guard.main(["--base", "no-such-ref"])
            self.assertEqual(caught.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
