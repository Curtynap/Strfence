"""Check the boundary between a Cargo build and rendering saved diagnostics."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stderr
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from threading import Event
import unittest
from unittest.mock import MagicMock, patch

import build_preview_captures


CLI = Path(build_preview_captures.__file__).resolve()
SOURCE = str(CLI.parents[1] / "examples" / "diagnostic_preview.rs")
EXECUTABLE = str(Path(sys.executable).resolve())
ARTIFACT = {
    "reason": "compiler-artifact",
    "target": {"kind": ["example"], "name": "diagnostic_preview", "src_path": SOURCE},
    "executable": EXECUTABLE,
}
FINISHED = {"reason": "build-finished", "success": True}


def messages(*events):
    return io.BytesIO(b"".join(json.dumps(event).encode() + b"\n" for event in events))


class BuildPreviewCapturesTests(unittest.TestCase):
    def test_only_matching_executable_is_selected(self):
        unrelated = dict(ARTIFACT, target=dict(ARTIFACT["target"], name="different"))
        receipt = messages(unrelated, {"reason": "compiler-message"}, ARTIFACT, FINISHED)
        self.assertEqual(build_preview_captures.read_executable(receipt, SOURCE), EXECUTABLE)

    def test_incomplete_ambiguous_or_out_of_order_receipts_fail(self):
        for name, events in {
            "silent": [],
            "no terminal": [ARTIFACT],
            "no artifact": [FINISHED],
            "wrong source": [dict(ARTIFACT, target=dict(ARTIFACT["target"], src_path="other.rs")), FINISHED],
            "relative executable": [dict(ARTIFACT, executable="relative"), FINISHED],
            "missing reason": [{}, ARTIFACT, FINISHED],
            "invalid target": [{"reason": "compiler-artifact"}, ARTIFACT, FINISHED],
            "non-object": [[], ARTIFACT, FINISHED],
            "failed terminal": [ARTIFACT, dict(FINISHED, success=False)],
            "integer terminal": [ARTIFACT, dict(FINISHED, success=1)],
            "duplicate artifact": [ARTIFACT, ARTIFACT, FINISHED],
            "duplicate terminal": [ARTIFACT, FINISHED, FINISHED],
            "late artifact": [FINISHED, ARTIFACT],
            "late ordinary message": [ARTIFACT, FINISHED, {"reason": "compiler-message"}],
        }.items():
            with self.subTest(name=name), self.assertRaises(ValueError):
                build_preview_captures.read_executable(messages(*events), SOURCE)

    def test_reported_executable_must_be_usable_after_cargo_exits(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            invalid = [root, root / "missing"]
            if os.name == "posix":
                plain = root / "not-executable"
                plain.write_text("ordinary data")
                plain.chmod(0o600)
                invalid.append(plain)
            disappearing = root / "removed-on-exit"
            disappearing.touch(mode=0o700)
            for path in [*invalid, disappearing]:
                process = MagicMock()
                process.stdout = messages(dict(ARTIFACT, executable=str(path)), FINISHED)
                def finish():
                    if path == disappearing:
                        disappearing.unlink()
                    return 0
                process.wait.side_effect = finish
                with self.subTest(path=path), patch("subprocess.Popen") as launch, patch("preview_captures.main") as preview:
                    launch.return_value.__enter__.return_value = process
                    with patch.object(sys, "argv", [str(CLI)]), redirect_stderr(io.StringIO()):
                        self.assertEqual(build_preview_captures.main(), 1)
                    preview.assert_not_called()

    def test_build_exit_takes_precedence_and_remaining_output_is_drained(self):
        for code, expected in [(23, 23), (-15, 143), (0, 1)]:
            with self.subTest(code=code):
                process = MagicMock()
                process.stdout = io.BytesIO(b"not json\n" + messages(ARTIFACT, FINISHED).getvalue())
                process.wait.return_value = code
                with patch("subprocess.Popen") as launch, patch("preview_captures.main") as preview:
                    launch.return_value.__enter__.return_value = process
                    with patch.object(sys, "argv", [str(CLI)]), redirect_stderr(io.StringIO()):
                        self.assertEqual(build_preview_captures.main(), expected)
                self.assertEqual(process.stdout.read(), b"")
                process.wait.assert_called_once()
                preview.assert_not_called()

    def test_executable_published_as_build_exits_can_be_rendered(self):
        with tempfile.TemporaryDirectory() as temp:
            reported = Path(temp) / Path(EXECUTABLE).name
            process = MagicMock()
            process.stdout = messages(dict(ARTIFACT, executable=str(reported)), FINISHED)

            def publish_and_exit():
                self.assertFalse(reported.exists())
                shutil.copy2(EXECUTABLE, reported)
                return 0

            process.wait.side_effect = publish_and_exit
            with patch("subprocess.Popen") as launch, patch("preview_captures.main", return_value=0) as preview:
                launch.return_value.__enter__.return_value = process
                with patch.object(sys, "argv", [str(CLI)]):
                    self.assertEqual(build_preview_captures.main(), 0)
                preview.assert_called_once_with(built_renderer=reported)

    def test_deeply_nested_message_is_drained_before_interpreting_exit(self):
        depth = sys.getrecursionlimit() + 100
        nested = b"[" * depth + b"0" + b"]" * depth + b"\n"
        for code, expected in ((0, 1), (29, 29)):
            with self.subTest(code=code):
                process = MagicMock()
                process.stdout = io.BytesIO(nested + messages(ARTIFACT, FINISHED).getvalue())
                process.wait.return_value = code
                with patch("subprocess.Popen") as launch, patch("preview_captures.main") as preview:
                    launch.return_value.__enter__.return_value = process
                    with patch.object(sys, "argv", [str(CLI)]), redirect_stderr(io.StringIO()):
                        self.assertEqual(build_preview_captures.main(), expected)
                    preview.assert_not_called()
                self.assertEqual(process.stdout.read(), b"")
                process.wait.assert_called_once()
                process.kill.assert_not_called()

    def test_renderer_waits_for_process_exit_after_complete_receipt(self):
        waiting, release = Event(), Event()

        def wait_for_exit():
            waiting.set()
            if not release.wait(5):
                raise TimeoutError("test did not release the build")
            return 0

        process = MagicMock()
        process.stdout = messages(ARTIFACT, FINISHED)
        process.wait.side_effect = wait_for_exit
        with patch("subprocess.Popen") as launch, patch("preview_captures.main", return_value=7) as preview:
            launch.return_value.__enter__.return_value = process
            with patch.object(sys, "argv", [str(CLI)]), ThreadPoolExecutor(max_workers=1) as pool:
                task = pool.submit(build_preview_captures.main)
                try:
                    self.assertTrue(waiting.wait(5), "timed out waiting for build.wait()")
                    preview.assert_not_called()
                finally:
                    release.set()
                self.assertEqual(task.result(timeout=5), 7)
            preview.assert_called_once_with(built_renderer=Path(EXECUTABLE))

    def test_built_renderer_cannot_be_replaced_by_cli_arguments(self):
        with tempfile.TemporaryDirectory() as temp:
            saved = Path(temp) / "saved"
            for options in (["--renderer", EXECUTABLE], ["--renderer=" + EXECUTABLE], ["--rend=" + EXECUTABLE]):
                with self.subTest(options=options), patch("subprocess.Popen") as launch:
                    process = launch.return_value.__enter__.return_value
                    process.stdout = messages(ARTIFACT, FINISHED)
                    process.wait.return_value = 0
                    args = [str(CLI), "--output-dir", str(saved), *options, "--", "capture"]
                    with patch.object(sys, "argv", args), redirect_stderr(io.StringIO()):
                        with self.assertRaises(SystemExit) as raised:
                            build_preview_captures.main()
                    self.assertEqual(raised.exception.code, 2)
                    self.assertFalse(saved.exists())

    def test_help_and_missing_cargo_through_the_cli(self):
        with tempfile.TemporaryDirectory() as temp:
            env = {k: v for k, v in os.environ.items() if k not in ("CARGO", "CARGO_HOME")}
            env["PATH"] = temp
            for flag in ("-h", "--help"):
                result = subprocess.run([sys.executable, "-B", CLI, flag], cwd=temp, env=env, capture_output=True)
                self.assertEqual((result.returncode, result.stderr), (0, b""))
                self.assertIn(b"--output-dir", result.stdout)
                self.assertNotIn(b"--renderer", result.stdout)
            saved = Path(temp) / "saved"
            args = [sys.executable, "-B", CLI, "--output-dir", saved, "--", "--help"]
            result = subprocess.run(args, cwd=temp, env=env, capture_output=True)
            self.assertEqual((result.returncode, result.stdout), (1, b""))
            self.assertIn(b"cargo", result.stderr.lower())
            self.assertIn(b"CARGO_HOME", result.stderr)
            self.assertIn(b"RUSTUP_HOME", result.stderr)
            self.assertFalse(saved.exists())

    def test_cargo_discovery_honors_override_path_and_cargo_home(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cargo_home = root / "cargo-home"
            bin_dir = cargo_home / "bin"
            bin_dir.mkdir(parents=True)
            exe_name = "cargo.cmd" if os.name == "nt" else "cargo"
            home_cargo = bin_dir / exe_name
            home_cargo.write_text("#!/bin/sh\nexit 0\n")
            home_cargo.chmod(0o700)
            override_dir = root / "override"
            override_dir.mkdir()
            override_cargo = override_dir / exe_name
            override_cargo.write_text("#!/bin/sh\nexit 0\n")
            override_cargo.chmod(0o700)

            exe, child_env = build_preview_captures.resolve_cargo(
                {"PATH": str(root), "CARGO_HOME": str(cargo_home), "RUSTUP_HOME": str(root / "rustup")}
            )
            self.assertEqual(Path(exe).resolve(), home_cargo.resolve())
            self.assertEqual(child_env["RUSTUP_HOME"], str(root / "rustup"))
            self.assertEqual(Path(child_env["PATH"].split(os.pathsep)[0]).resolve(), bin_dir.resolve())

            exe, child_env = build_preview_captures.resolve_cargo(
                {"PATH": str(root), "CARGO": str(override_cargo), "CARGO_HOME": str(cargo_home)}
            )
            self.assertEqual(Path(exe).resolve(), override_cargo.resolve())
            self.assertEqual(Path(child_env["PATH"].split(os.pathsep)[0]).resolve(), override_dir.resolve())

            exe, child_env = build_preview_captures.resolve_cargo({"PATH": str(root)})
            self.assertEqual((exe, child_env), ("cargo", None))

            # Explicit empty env without PATH must not fall back to os.environ['PATH'].
            with patch.dict(os.environ, {"PATH": str(override_dir)}, clear=True):
                self.assertEqual(build_preview_captures.resolve_cargo({}), ("cargo", None))

    def test_nul_byte_executable_receipt_fails_closed(self):
        bad_artifact = dict(ARTIFACT, executable=EXECUTABLE + "\0bad")
        with self.assertRaises(ValueError):
            build_preview_captures.read_executable(messages(bad_artifact, FINISHED), SOURCE)
        process = MagicMock()
        process.stdout = messages(bad_artifact, FINISHED)
        process.wait.return_value = 0
        stderr = io.StringIO()
        with patch("subprocess.Popen") as launch, patch("preview_captures.main") as preview:
            launch.return_value.__enter__.return_value = process
            with patch.object(sys, "argv", [str(CLI)]), redirect_stderr(stderr):
                self.assertEqual(build_preview_captures.main(), 1)
        self.assertIn("Invalid Cargo build receipt", stderr.getvalue())
        preview.assert_not_called()
