"""Exercise the Windows qualification on a renderer with a real cap regression."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import qualify_grouped_previews


def _find_cargo():
    override = os.environ.get("CARGO")
    if override:
        return shutil.which(override)
    found = shutil.which("cargo")
    if found:
        return found
    cargo_home = os.environ.get("CARGO_HOME")
    return shutil.which("cargo", path=os.path.join(cargo_home, "bin")) if cargo_home else None


def _stage_checkout(repo, root, *, generate_lockfile=False):
    checkout = root / "checkout"
    for name in ("Cargo.toml", ".gitignore", "examples/diagnostic_preview.rs",
                 "dev/qualify_grouped_previews.py", "dev/preview_captures.py",
                 "dev/build_preview_captures.py", "dev/cargo_diagnostic.py"):
        dest = checkout / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(repo / name, dest)
    for src_path in sorted(p for p in (repo / "src").rglob("*") if p.is_file()):
        dest = checkout / src_path.relative_to(repo)
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src_path, dest)
    if generate_lockfile:
        if (repo / "Cargo.lock").is_file():
            shutil.copyfile(repo / "Cargo.lock", checkout / "Cargo.lock")
        else:
            cargo = _find_cargo()
            env = dict(os.environ, CARGO_NET_OFFLINE="true")
            bin_dir = str(Path(cargo).resolve().parent)
            current = env.get("PATH", "")
            env["PATH"] = bin_dir + (os.pathsep + current if current else "")
            subprocess.run([cargo, "generate-lockfile", "--offline"], cwd=checkout,
                           env=env, capture_output=True, check=True, timeout=30)
    return checkout


class QualificationTests(unittest.TestCase):
    @unittest.skipUnless(_find_cargo(), "requires Cargo")
    def test_one_extra_byte_fails_even_when_both_renderer_modes_agree(self):
        repo = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            checkout = _stage_checkout(repo, root, generate_lockfile=True)
            renderer = checkout / "examples/diagnostic_preview.rs"
            source = renderer.read_text(encoding="utf-8")
            original = "clamp_utf8(bytes, max_bytes)"
            self.assertEqual(source.count(original), 1)
            renderer.write_text(source.replace(original, "clamp_utf8(bytes, max_bytes.saturating_add(1))"),
                                encoding="utf-8")

            receipts = root / "evidence"
            run = subprocess.run([sys.executable, "-IB", checkout / "dev/qualify_grouped_previews.py",
                                  receipts, "--rehearse"], env=dict(os.environ, CARGO_NET_OFFLINE="true"),
                                 capture_output=True, timeout=90)
            self.assertEqual(run.returncode, 1, (run.stdout, run.stderr))
            result = json.loads((receipts / "result.json").read_bytes())
            self.assertFalse(result["qualified"])
            self.assertIn("disagrees with the independent report for cap 0", result["failure"])
            actual = (receipts / "prepared-single-reference-0001.stdout").read_bytes()
            expected = (receipts / "prepared-single-reference-0001.expected").read_bytes()
            self.assertEqual(actual.splitlines()[0], b'preview="e"')
            self.assertEqual(expected.splitlines()[0], b'preview=""')
            self.assertEqual(actual.splitlines()[1:], expected.splitlines()[1:])

    def test_cargo_failures_accepts_windows_backslash_lib_span(self):
        self.assertTrue(qualify_grouped_previews._matches_planted_failure(
            {"message": "boom", "spans": [{"file_name": "src/lib.rs"}]}, "boom"
        ))
        self.assertTrue(qualify_grouped_previews._matches_planted_failure(
            {"message": "boom", "spans": [{"file_name": r"src\lib.rs"}]}, "boom"
        ))
        for bad_message in (
            {"message": "boom", "spans": [{"file_name": r"src\main.rs"}]},
            {"message": "boom", "spans": [{"file_name": r"other\src\lib.rs"}]},
            {"message": "boom", "spans": []},
            {"message": "other", "spans": [{"file_name": r"src\lib.rs"}]},
        ):
            with self.subTest(bad_message=bad_message):
                self.assertFalse(qualify_grouped_previews._matches_planted_failure(bad_message, "boom"))

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            receipts = root / "receipts"
            receipts.mkdir()

            def fake_run(command, cwd, _receipts, name, _env):
                if "--locked" in command:
                    lock_path = str(cwd / "Cargo.lock")
                    stderr = f"error: the lock file {lock_path} needs to be updated but --locked was passed\n".encode()
                    stdout = b'{"reason":"build-finished","success":false}\n'
                    return subprocess.CompletedProcess(command, 101, stdout, stderr)
                marker = "é-" + name * (2 if name == "alpha" else 920)
                rendered = f"error: {marker}\n  --> src\\lib.rs:1:1\n"
                stdout = (
                    json.dumps({
                        "reason": "compiler-message",
                        "message": {
                            "level": "error",
                            "message": marker,
                            "spans": [{"file_name": r"src\lib.rs"}],
                            "rendered": rendered,
                        },
                    }).encode() + b"\n"
                    + b'{"reason":"build-finished","success":false}\n'
                )
                return subprocess.CompletedProcess(command, 101, stdout, b"")

            with patch.object(qualify_grouped_previews, "run", side_effect=fake_run):
                fields, fallbacks = qualify_grouped_previews.cargo_failures(root, receipts, {})
            self.assertEqual(len(fields), 2)
            self.assertEqual(len(fallbacks), 2)
            self.assertLess(len(fields[0]), 4096)
            self.assertGreater(len(fields[1]), 4096)

    @unittest.skipUnless(_find_cargo(), "requires Cargo")
    def test_rehearse_passes_on_clean_checkout(self):
        repo = Path(__file__).resolve().parents[1]
        git = shutil.which("git")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            checkout = _stage_checkout(repo, root, generate_lockfile=False)
            git_env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
            if git:
                subprocess.run([git, "init", "-q"], cwd=checkout, env=git_env, check=True, capture_output=True)
                subprocess.run([git, "add", "."], cwd=checkout, env=git_env, check=True, capture_output=True)
                subprocess.run(
                    [git, "-c", "user.name=Test", "-c", "user.email=test@example.com",
                     "-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"],
                    cwd=checkout, env=git_env, check=True, capture_output=True,
                )
                before = subprocess.run(
                    [git, "status", "--ignored", "-s"], cwd=checkout, env=git_env, check=True, capture_output=True, text=True
                )
                self.assertEqual(before.stdout, "")
            receipts = root / "rehearse-evidence"
            run = subprocess.run(
                [sys.executable, "-IB", str(checkout / "dev/qualify_grouped_previews.py"),
                 str(receipts), "--rehearse"],
                env=dict(os.environ, CARGO_NET_OFFLINE="true"),
                capture_output=True,
                timeout=120,
            )
            self.assertEqual(run.returncode, 0, (run.stdout, run.stderr))
            result = json.loads((receipts / "result.json").read_bytes())
            self.assertTrue(result["qualified"], result)
            self.assertIn("case_sensitive_pair", result)
            self.assertFalse((checkout / "Cargo.lock").exists())
            if git:
                after = subprocess.run(
                    [git, "status", "--ignored", "-s"], cwd=checkout, env=git_env, check=True, capture_output=True, text=True
                )
                self.assertEqual(after.stdout, "")
