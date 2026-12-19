"""Unit and end-to-end tests for Strfence's offline capability showcase."""

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import run_showcase as showcase


def _find_cargo():
    override = os.environ.get("CARGO")
    if override:
        return shutil.which(override)
    found = shutil.which("cargo")
    if found:
        return found
    cargo_home = os.environ.get("CARGO_HOME")
    return shutil.which("cargo", path=os.path.join(cargo_home, "bin")) if cargo_home else None


class ShowcaseUnitTests(unittest.TestCase):
    def test_python_version_guard_rejects_below_311_and_missing_tomllib(self):
        self.assertIsNone(showcase.check_python_version((3, 11, 0), "/usr/bin/python3.11", has_tomllib=True))
        msg_39 = showcase.check_python_version((3, 9, 6), "/usr/bin/python3", has_tomllib=False)
        self.assertIn("Python 3.11+", msg_39)
        self.assertIn("3.9.6", msg_39)
        self.assertIn("tomllib", msg_39)
        msg_missing = showcase.check_python_version((3, 12, 1), "/opt/python3", has_tomllib=False)
        self.assertIn("lacks stdlib 'tomllib'", msg_missing)

    def test_rust_tool_resolution_honors_override_path_and_cargo_home(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cargo_home = root / "cargo-home"
            bin_dir = cargo_home / "bin"
            bin_dir.mkdir(parents=True)
            exe_name = "cargo.cmd" if os.name == "nt" else "cargo"
            home_cargo = bin_dir / exe_name
            home_cargo.write_text("#!/bin/sh\nexit 0\n")
            home_cargo.chmod(0o700)

            override_dir = root / "custom"
            override_dir.mkdir()
            override_cargo = override_dir / exe_name
            override_cargo.write_text("#!/bin/sh\nexit 0\n")
            override_cargo.chmod(0o700)

            found_home = showcase.resolve_rust_tool(
                "cargo", {"PATH": str(root), "CARGO_HOME": str(cargo_home)}
            )
            self.assertEqual(Path(found_home).resolve(), home_cargo.resolve())

            found_override = showcase.resolve_rust_tool(
                "cargo", {"PATH": str(root), "CARGO": str(override_cargo), "CARGO_HOME": str(cargo_home)}
            )
            self.assertEqual(Path(found_override).resolve(), override_cargo.resolve())

            env = showcase.build_rust_env(
                {"PATH": str(root), "RUSTUP_HOME": str(root / "rustup")},
                cargo_bin=found_home,
            )
            self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
            self.assertEqual(env["RUSTUP_HOME"], str(root / "rustup"))
            self.assertEqual(Path(env["PATH"].split(os.pathsep)[0]).resolve(), bin_dir.resolve())

            with self.assertRaisesRegex(RuntimeError, r"Could not find 'cargo'.*CARGO_HOME/bin.*RUSTUP_HOME"):
                showcase.resolve_rust_tool("cargo", {"PATH": str(root)})

    def test_batch_frame_codec_round_trip_and_truncation_errors(self):
        frame = showcase.encode_batch_frame(b"hello", 16)
        self.assertEqual(len(frame), 13)
        encoded_responses = (5).to_bytes(4, "big") + b"abcde" + (2).to_bytes(4, "big") + b"xy"
        self.assertEqual(showcase.decode_batch_frames(encoded_responses), [b"abcde", b"xy"])
        with self.assertRaisesRegex(RuntimeError, "Truncated batch response header"):
            showcase.decode_batch_frames(b"\x00\x01")
        with self.assertRaisesRegex(RuntimeError, "Truncated batch response body"):
            showcase.decode_batch_frames((10).to_bytes(4, "big") + b"short")

    def test_deterministic_tar_gz_produces_identical_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            members = [("ledger.json", b'{"a":"' + b"0" * 64 + b'"}\n'), ("a", b"payload\n")]
            first = root / "first.tar.gz"
            second = root / "second.tar.gz"
            showcase.write_deterministic_tar_gz(first, members)
            showcase.write_deterministic_tar_gz(second, members)
            self.assertEqual(first.read_bytes(), second.read_bytes())

    def test_stage3_clippy_and_stage4_archive_tamper_rejection(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            artifacts = root / "artifacts"
            scratch = root / "scratch"
            scratch.mkdir()
            # Seed minimal stage1/stage2 receipts so stage4 seals all three stage directories.
            showcase.write_bytes(artifacts / "stage1_clamp_utf8" / "sample.stdout", b"preview=\"ok\"\n")
            showcase.write_bytes(artifacts / "stage2_cargo_preview" / "sample.diagnostic", b"error: sample\n")

            stage3 = showcase.run_stage3_clippy_pipeline(artifacts, scratch)
            self.assertTrue(stage3["passed"])
            self.assertTrue(stage3["duplicate_json_key_rejected"])
            self.assertTrue(stage3["nested_duplicate_json_key_rejected"])
            self.assertEqual(stage3["capture_cases"]["clean"]["exit_code"], 0)
            self.assertEqual(stage3["capture_cases"]["warning"]["exit_code"], 4)
            self.assertEqual(stage3["capture_cases"]["error"]["exit_code"], 3)
            self.assertEqual(stage3["capture_cases"]["ambiguous"]["exit_code"], 3)
            self.assertTrue((artifacts / "stage3_clippy_pipeline" / "clippy_json_validation.json").is_file())

            stage4 = showcase.run_stage4_archive_verification(artifacts, scratch)
            self.assertTrue(stage4["passed"])
            self.assertEqual(stage4["verification_checks"]["valid"]["exit_code"], 0)
            for tamper_case in ("tampered_content", "tampered_extra_member", "tampered_trailing_bytes", "wrong_pin"):
                self.assertEqual(stage4["verification_checks"][tamper_case]["exit_code"], 1)

    def test_cli_rejects_existing_output_directory_and_old_python(self):
        with tempfile.TemporaryDirectory() as directory:
            existing = Path(directory) / "already-there"
            existing.mkdir()
            err = io.StringIO()
            with patch.object(sys, "stderr", err):
                code = showcase.main(["--output", str(existing)])
            self.assertEqual(code, 1)
            self.assertIn("already exists", err.getvalue())

            fresh = Path(directory) / "fresh"
            err_py = io.StringIO()
            with patch.object(showcase.sys, "version_info", (3, 9, 6, "final", 0)), \
                    patch.object(sys, "stderr", err_py):
                with self.assertRaises(SystemExit) as exited:
                    showcase.main(["--output", str(fresh)])
            self.assertEqual(exited.exception.code, 1)
            self.assertIn("Python 3.11+", err_py.getvalue())
            self.assertFalse(fresh.exists())

            missing_renderer = Path(directory) / "no-such-renderer"
            err_renderer = io.StringIO()
            with patch.object(sys, "stderr", err_renderer):
                code = showcase.main(["--output", str(fresh), "--renderer", str(missing_renderer)])
            self.assertEqual(code, 1)
            self.assertIn("does not exist", err_renderer.getvalue())
            self.assertFalse(fresh.exists())

            if os.name == "posix":
                dangling = Path(directory) / "dangling-out"
                dangling.symlink_to(Path(directory) / "nonexistent-target")
                err_link = io.StringIO()
                with patch.object(sys, "stderr", err_link):
                    code = showcase.main(["--output", str(dangling)])
                self.assertEqual(code, 1)
                self.assertIn("already exists", err_link.getvalue())
                self.assertTrue(dangling.is_symlink())
                self.assertFalse((Path(directory) / "nonexistent-target").exists())

    def test_mid_run_failure_cleans_up_partial_output_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_renderer = root / "fake-renderer"
            fake_renderer.write_bytes(b"stub")
            out = root / "partial-out"
            with patch.object(showcase, "resolve_rust_tool", side_effect=lambda name, env=None: name), \
                    patch.object(showcase.subprocess, "run") as mock_run, \
                    patch.object(showcase, "run_stage1_clamp_utf8", side_effect=RuntimeError("boom mid-run")):
                mock_run.return_value.stdout = "tool 1.85.0\n"
                with self.assertRaisesRegex(RuntimeError, "boom mid-run"):
                    showcase.run_showcase(out, renderer=fake_renderer)
            self.assertFalse(out.exists())

    @unittest.skipUnless(_find_cargo(), "requires Cargo")
    def test_end_to_end_showcase_cli_prebuilt_renderer_and_repeatability(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cargo_bin = showcase.resolve_rust_tool("cargo")
            rustc_bin = showcase.resolve_rust_tool("rustc")
            rust_env = showcase.build_rust_env(cargo_bin=cargo_bin, rustc_bin=rustc_bin)
            prebuilt_scratch = root / "prebuilt"
            prebuilt_scratch.mkdir()
            renderer = showcase.build_isolated_renderer(showcase.REPO_ROOT, prebuilt_scratch, cargo_bin, rust_env)

            out1 = root / "showcase-run1"
            out2 = root / "showcase-run2"
            for out in (out1, out2):
                run = subprocess.run(
                    [
                        sys.executable, "-EB", str(Path(__file__).with_name("run_showcase.py")),
                        "--output", str(out),
                        "--renderer", str(renderer),
                    ],
                    capture_output=True,
                    text=True,
                    timeout=180,
                )
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertIn("PASSED", run.stdout)

            manifest = json.loads((out1 / "manifest.json").read_text(encoding="utf-8"))
            self.assertTrue(manifest["all_passed"])
            self.assertEqual(
                set(manifest["stages"]),
                {"stage1_clamp_utf8", "stage2_cargo_preview", "stage3_clippy_pipeline", "stage4_archive"},
            )
            self.assertTrue(manifest["stages"]["stage1_clamp_utf8"]["chunking_verified"])
            receipt = "stage1_clamp_utf8/chunking.txt"
            chunk_output = (out1 / "artifacts" / receipt).read_bytes()
            self.assertEqual(chunk_output.decode("utf-8").splitlines(), [
                "prefix = caf",
                "complete = caf | é! | 🦀",
                "live = caf | é! | 🦀",
                "reassembled = café!🦀",
                "delivered = abcd | efgh",
                "invalid byte offset = 10",
                "recovered once = ij",
            ])
            ledger = json.loads((out1 / "artifacts/stage4_archive/ledger.json").read_bytes())
            self.assertEqual(ledger[receipt], hashlib.sha256(chunk_output).hexdigest())
            checksum_lines = (out1 / "checksums.sha256").read_text(encoding="ascii").splitlines()
            self.assertEqual(len(checksum_lines), manifest["artifact_count"])
            for line in checksum_lines:
                expected_hex, rel = line.split("  ", 1)
                actual_hex = hashlib.sha256((out1 / rel).read_bytes()).hexdigest()
                self.assertEqual(actual_hex, expected_hex, rel)
                self.assertEqual(manifest["artifacts_sha256"][rel], expected_hex)

            # Byte-for-byte repeatability across both independent runs
            files1 = sorted(p.relative_to(out1).as_posix() for p in out1.rglob("*") if p.is_file())
            files2 = sorted(p.relative_to(out2).as_posix() for p in out2.rglob("*") if p.is_file())
            self.assertEqual(files1, files2)
            for rel in files1:
                self.assertEqual((out1 / rel).read_bytes(), (out2 / rel).read_bytes(), f"diverged: {rel}")


if __name__ == "__main__":
    unittest.main()
