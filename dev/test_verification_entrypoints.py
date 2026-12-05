import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from textwrap import dedent
import unittest


DEV = Path(__file__).resolve().parent


def _find_rust_tool(name):
    override = os.environ.get(name.upper())
    if override:
        return shutil.which(override)
    found = shutil.which(name)
    if found:
        return found
    cargo_home = os.environ.get("CARGO_HOME")
    return shutil.which(name, path=os.path.join(cargo_home, "bin")) if cargo_home else None


def _env_with_rust_tools(extra=None):
    env = dict(os.environ)
    if extra:
        env.update(extra)
    prepend = []
    for name in ("cargo", "rustc", "rustup"):
        tool = _find_rust_tool(name)
        if tool:
            bin_dir = str(Path(tool).resolve().parent)
            if bin_dir not in prepend:
                prepend.append(bin_dir)
    if prepend:
        current = env.get("PATH", "")
        env["PATH"] = os.pathsep.join([*prepend, *([current] if current else [])])
    return env


class VerificationEntrypointTests(unittest.TestCase):
    @unittest.skipUnless(_find_rust_tool("cargo"), "requires Cargo")
    def test_lockfile_trial_accepts_a_json_quoted_path(self):
        import runpy

        trial = runpy.run_path(str(DEV / "diagnostic-preview-trial.py"))
        with tempfile.TemporaryDirectory(prefix="strfence-雪-") as directory:
            scratch = Path(directory)
            trial["cargo_diagnostic"](scratch / "short", trial["TYPE_ERROR"], None)
            trial["verify_lockfile_fallback"](scratch)

    def test_reported_lockfile_matches_aliases_crlf_and_rejects_malformed_evidence(self):
        import runpy
        from unittest.mock import patch

        matches = runpy.run_path(str(DEV / "diagnostic-preview-trial.py"))["reported_lockfile_matches"]
        with tempfile.TemporaryDirectory(prefix="strfence-雪-") as directory:
            root = Path(directory)
            real_base = root / "long-runner-account"
            project = real_base / "strfence-雪-case" / "short"
            project.mkdir(parents=True)
            lockfile = project / "Cargo.lock"
            lockfile.write_text('version = 4\n', encoding="utf-8")

            other_dir = root / "other"
            other_dir.mkdir()
            other_lockfile = other_dir / "Cargo.lock"
            other_lockfile.write_text('version = 4\n', encoding="utf-8")

            def frame(line, newline=b"\n"):
                return (
                    b"Cargo dependency resolution blocked by --locked" + newline
                    + line + newline + newline
                    + b"Reconcile and verify: compare the affected Cargo.toml files" + newline
                )

            resolved_str = str(lockfile.resolve())
            quoted_ascii = json.dumps(resolved_str, ensure_ascii=True).encode("ascii")
            self.assertIn(b"\\u96ea", quoted_ascii)

            # Accepts canonical ASCII JSON-quoted path with both LF and CRLF line endings.
            for newline in (b"\n", b"\r\n"):
                with self.subTest(newline=newline):
                    self.assertTrue(matches(frame(b"Reported lockfile: " + quoted_ascii, newline), lockfile))

            # Accepts symlinked alias parent directories (macOS /var vs /private/var, POSIX symlinks).
            alias_base = root / "RUNNER~1"
            try:
                alias_base.symlink_to(real_base, target_is_directory=True)
            except OSError as exc:
                if os.name != "nt" or getattr(exc, "winerror", None) != 1314:
                    raise
            else:
                alias_lockfile = alias_base / "strfence-雪-case" / "short" / "Cargo.lock"
                alias_quoted = json.dumps(str(alias_lockfile), ensure_ascii=True).encode("ascii")
                self.assertNotEqual(alias_quoted, quoted_ascii)
                self.assertTrue(matches(frame(b"Reported lockfile: " + alias_quoted), lockfile))
                self.assertTrue(matches(frame(b"Reported lockfile: " + alias_quoted, b"\r\n"), alias_lockfile))
                self.assertTrue(matches(frame(b"Reported lockfile: " + quoted_ascii), alias_lockfile))

            # Simulates Windows 8.3 short-path aliasing where Path.resolve() expands the reported path.
            short_alias = root / "SHORT~1" / "strfence-雪-case" / "short" / "Cargo.lock"
            short_quoted = json.dumps(str(short_alias), ensure_ascii=True).encode("ascii")
            orig_resolve = Path.resolve

            def fake_resolve(path_self, strict=False):
                if path_self == short_alias:
                    return orig_resolve(lockfile, strict=strict)
                return orig_resolve(path_self, strict=strict)

            with patch.object(Path, "resolve", fake_resolve):
                self.assertTrue(matches(frame(b"Reported lockfile: " + short_quoted), lockfile))
                self.assertTrue(matches(frame(b"Reported lockfile: " + short_quoted, b"\r\n"), short_alias))

            # Falls back to os.path.samefile when resolve() fails (e.g. SUBST/ramdisk) or returns distinct spellings.
            other_quoted = json.dumps(str(other_lockfile.resolve()), ensure_ascii=True).encode("ascii")
            dir_lockfile = other_dir / "dir-lock" / "Cargo.lock"
            dir_lockfile.mkdir(parents=True)
            dir_quoted = json.dumps(str(dir_lockfile.resolve()), ensure_ascii=True).encode("ascii")

            def failing_resolve(path_self, strict=False):
                raise OSError("GetFinalPathNameByHandleW unsupported")

            def distinct_resolve(path_self, strict=False):
                distinct_resolve.calls += 1
                if distinct_resolve.calls % 2 == 0:
                    return orig_resolve(other_lockfile, strict=strict)
                return orig_resolve(path_self, strict=strict)

            with patch.object(Path, "resolve", failing_resolve):
                self.assertTrue(matches(frame(b"Reported lockfile: " + quoted_ascii), lockfile))
                self.assertFalse(matches(frame(b"Reported lockfile: " + other_quoted), lockfile))
                self.assertFalse(matches(frame(b"Reported lockfile: " + dir_quoted), dir_lockfile))

            distinct_resolve.calls = 0
            with patch.object(Path, "resolve", distinct_resolve):
                self.assertTrue(matches(frame(b"Reported lockfile: " + quoted_ascii), lockfile))
                self.assertFalse(matches(frame(b"Reported lockfile: " + other_quoted), lockfile))
            self.assertEqual(distinct_resolve.calls, 4)

            # Rejects unescaped UTF-8, unquoted paths, non-canonical JSON, relative/wrong/missing/directory/CR-spoofed/duplicate paths.
            renamed_lockfile = project / "Other.lock"
            renamed_lockfile.write_text('version = 4\n', encoding="utf-8")
            abs_nul_path = os.path.join(str(project.resolve()), "\x00", "Cargo.lock")
            self.assertTrue(Path(abs_nul_path).is_absolute())
            self.assertEqual(Path(abs_nul_path).name, "Cargo.lock")
            bad_cases = [
                ("unescaped_utf8", b"Reported lockfile: " + json.dumps(resolved_str, ensure_ascii=False).encode("utf-8")),
                ("unquoted", b"Reported lockfile: " + resolved_str.encode("utf-8")),
                ("trailing_space", b"Reported lockfile: " + quoted_ascii + b" "),
                ("escaped_ascii_char", b"Reported lockfile: " + quoted_ascii.replace(b"Cargo", b"\\u0043argo")),
                ("non_string_json", b"Reported lockfile: 123"),
                ("relative_path", b'Reported lockfile: "Cargo.lock"'),
                ("wrong_filename", b"Reported lockfile: " + json.dumps(str(renamed_lockfile.resolve())).encode("ascii")),
                ("different_lockfile", b"Reported lockfile: " + other_quoted),
                ("missing_file", b"Reported lockfile: " + json.dumps(str((other_dir / "missing" / "Cargo.lock").resolve())).encode("ascii")),
                ("embedded_nul", b"Reported lockfile: " + json.dumps(abs_nul_path, ensure_ascii=True).encode("ascii")),
            ]
            for label, bad_line in bad_cases:
                with self.subTest(bad=label):
                    self.assertFalse(matches(frame(bad_line), lockfile))

            # Rejects a directory named Cargo.lock and bare-CR / double-CR line spoofing.
            self.assertFalse(matches(frame(b"Reported lockfile: " + dir_quoted), dir_lockfile))
            for cr_label, cr_payload in (
                ("bare_cr_midline", b"prefix\rReported lockfile: " + quoted_ascii + b"\n"),
                ("double_cr_lf", b"Reported lockfile: " + quoted_ascii + b"\r\r\n"),
                ("bare_cr_eof", b"Reported lockfile: " + quoted_ascii + b"\r"),
            ):
                with self.subTest(bad=cr_label):
                    self.assertFalse(matches(cr_payload, lockfile))

            # Missing or duplicate Reported lockfile lines must be rejected.
            self.assertFalse(matches(b"Cargo dependency resolution blocked by --locked\n", lockfile))
            duplicate = (
                b"Reported lockfile: " + quoted_ascii + b"\n"
                b"Reported lockfile: " + quoted_ascii + b"\n"
            )
            self.assertFalse(matches(duplicate, lockfile))

    def test_lockfile_trial_rejects_a_seed_from_another_package(self):
        import runpy
        from unittest.mock import patch

        trial = runpy.run_path(str(DEV / "diagnostic-preview-trial.py"))
        with tempfile.TemporaryDirectory() as directory:
            scratch = Path(directory)
            project = scratch / "short"
            trial["write_project"](project, trial["TYPE_ERROR"])
            (project / "Cargo.lock").write_text(
                'version = 4\n\n[[package]]\nname = "another-package"\nversion = "0.0.0"\n',
                encoding="utf-8",
            )
            original_manifest = (project / "Cargo.toml").read_bytes()
            with patch.object(subprocess, "run") as cargo:
                with self.assertRaisesRegex(RuntimeError, "expected dependency-free lockfile"):
                    trial["verify_lockfile_fallback"](scratch)
                cargo.assert_not_called()
            self.assertEqual((project / "Cargo.toml").read_bytes(), original_manifest)

    def test_trial_rejects_a_missing_numbered_build_warning_even_when_cargo_repeats_the_rest(self):
        import runpy
        from unittest.mock import patch

        diagnose = runpy.run_path(str(DEV / "diagnostic-preview-trial.py"))["cargo_diagnostic"]
        compiler_error = b'{"reason":"compiler-message","message":{"level":"error","rendered":"type error"}}\n'
        lines = [
            f"warning: preview-trial-noisy@0.0.0: preview trial setup {n:02} with build output before the compiler error\n"
            for n in range(80)
        ]
        for missing in (None, 39):
            with self.subTest(missing=missing), tempfile.TemporaryDirectory() as directory:
                project = Path(directory) / "noisy"
                emitted = "".join(line for n, line in enumerate(lines) if n != missing)
                result = subprocess.CompletedProcess([], 101, compiler_error, (emitted * 2).encode())
                with patch.object(subprocess, "run", return_value=result):
                    if missing is None:
                        self.assertEqual(diagnose(project, "", ""), b"type error")
                    else:
                        with self.assertRaisesRegex(RuntimeError, "preview trial setup 39"):
                            diagnose(project, "", "")

    def test_trial_validates_the_complete_report_even_when_the_marker_survives(self):
        import runpy
        from unittest.mock import patch

        measure = runpy.run_path(str(DEV / "diagnostic-preview-trial.py"))["measure_preview"]
        marker = "expected type"
        head = b'error: "expected type"\n'
        padding = b"a" * (4095 - len(head))
        original = head + padding + "é".encode()
        # The last scalar crosses the cap. Preserve all 4095 preceding bytes.
        correct = (b'preview="error: \\"expected type\\"\\n' + padding
                   + b'"\noriginal_bytes=4097\ntruncated=true\n')
        with patch.object(subprocess, "run") as render:
            render.return_value = subprocess.CompletedProcess([], 0, correct, b"")
            self.assertEqual(measure(original, marker, DEV), (len(correct), True, True))
            self.assertEqual(render.call_args.kwargs["input"], original)
            for problem, report in [
                ("changed body", correct.replace(b"error:", b"xxxxx:")),
                ("short prefix", correct.replace(padding, padding[:-1024])),
                ("missing newline", correct[:-1]),
                ("wrong length", correct.replace(b"4097", b"4095")),
                ("wrong truncation flag", correct.replace(b"true", b"false")),
            ]:
                with self.subTest(problem=problem):
                    self.assertIn(marker.encode(), report)
                    render.return_value = subprocess.CompletedProcess([], 0, report, b"")
                    with self.assertRaises(RuntimeError):
                        measure(original, marker, DEV)

    @unittest.skipUnless(os.name == "posix" and _find_rust_tool("rustup"), "requires Bash and stable Rust")
    def test_preview_smoke_detects_a_backdated_source_change_with_shared_intermediates(self):
        rustup = _find_rust_tool("rustup")
        if subprocess.run([rustup, "which", "--toolchain", "stable", "rustc"], capture_output=True).returncode:
            self.skipTest("stable Rust unavailable")
        repo = DEV.parent
        workflow = (repo / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        step = workflow.split("      - name: Smoke-test the diagnostic preview command\n")[1]
        shell = dedent(step.split("        run: |\n")[1].split("      - name:")[0])
        command = ["bash", "-eo", "pipefail", "-c", shell.replace("${{ matrix.rust }}", "stable")]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # A fresh checkout has no root Cargo.lock. The offline smoke build creates it.
            for name in ("Cargo.toml", "README.md"):
                shutil.copyfile(repo / name, root / name)
            for name in ("examples", "src"):
                shutil.copytree(repo / name, root / name)
            env = _env_with_rust_tools({
                "CARGO_BUILD_BUILD_DIR": str(root / "shared"),
                "RUNNER_OS": "Linux" if sys.platform.startswith("linux") else "macOS",
            })
            healthy = subprocess.run(command, cwd=root, env=env, capture_output=True)
            self.assertEqual(healthy.returncode, 0, healthy.stderr)
            self.assertTrue((root / "Cargo.lock").is_file())
            self.assertIn(b"Checking oversized input", healthy.stdout)

            # Keep the byte length and mtime that Cargo saw on the healthy build.
            source = root / "examples/diagnostic_preview.rs"
            before = source.read_bytes()
            stat = source.stat()
            after = before.replace(b"original_bytes=", b"Original_bytes=")
            self.assertNotEqual(before, after)
            source.write_bytes(after)
            os.utime(source, ns=(stat.st_atime_ns, stat.st_mtime_ns))
            broken = subprocess.run(command, cwd=root, env=env, capture_output=True)
            self.assertEqual(broken.returncode, 1, (broken.stdout, broken.stderr))
            self.assertIn(b"+Original_bytes=4097", broken.stdout)

    def test_empty_skipped_and_broken_suites_cannot_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runner = root / "run_tests.py"
            shutil.copyfile(DEV / runner.name, runner)
            module = root / "test_probe.py"
            for body, expected_exit in [
                (None, 1),
                ("self.skipTest('unavailable')", 1),
                ("self.assertEqual(1, 2)", 1),
                ("self.assertEqual(1, 1)", 0),
            ]:
                with self.subTest(body=body):
                    if body is not None:
                        module.write_text("import unittest\nclass Probe(unittest.TestCase):\n"
                                          f"    def test_probe(self):\n        {body}\n")
                    result = subprocess.run([sys.executable, "-EB", str(runner)], capture_output=True)
                    self.assertEqual(result.returncode, expected_exit, result.stderr)

    def test_ci_workers_require_a_pass_for_every_discovered_test(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runner = root / "run_tests.py"
            shutil.copyfile(DEV / runner.name, runner)
            good = "import unittest\nclass Probe(unittest.TestCase):\n    def test_ok(self): pass\n"
            (root / "test_first.py").write_text(good)
            second = root / "test_second.py"
            command = [sys.executable, "-EB", str(runner), "--ci-jobs", "2"]
            for body, expected in [
                (good, 0),
                (good + "    def test_missing(self): self.skipTest('missing')\n", 1),
                (good + "    def test_bad(self): self.fail('broken')\n", 1),
                (good + "    def test_crash(self): __import__('os')._exit(0)\n", 1),
            ]:
                with self.subTest(body=body):
                    second.write_text(body)
                    result = subprocess.run(command, capture_output=True, timeout=30)
                    self.assertEqual(result.returncode, expected, result.stderr)
                    if expected == 0:
                        self.assertEqual(result.stderr.count(b"PASS test_"), 2)
                        self.assertIn(b"Ran 2 of 2 tests", result.stderr)
                    else:
                        self.assertIn(b"FAILED", result.stderr)

    def test_ci_requires_complete_discovery_before_accepting_success(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runner = root / "run_tests.py"
            shutil.copyfile(DEV / runner.name, runner)
            # An unrelated passing module keeps an incomplete inventory nonempty.
            (root / "test_first.py").write_text(
                "import unittest\nclass First(unittest.TestCase):\n    def test_ok(self): pass\n"
            )
            second = root / "test_second.py"
            module = dedent("""\
                import os, sys, unittest
                class Second(unittest.TestCase):
                    def test_a(self): pass
                    def test_b(self): pass
                def load_tests(loader, tests, pattern):
                    print("discovery hook reached", file=sys.stderr, flush=True)
            """)
            for hook, failure in [
                ("return tests", None),
                ("raise SystemExit(0)", b"FAILED"),
                ("os._exit(0)", b"FAILED"),
                ("return unittest.TestSuite()", b"Empty modules ['test_second']"),
                ("return unittest.TestSuite([Second('test_a')])", b"test_second.Second.test_b"),
                (None, b"Empty modules ['test_second']"),
            ]:
                with self.subTest(hook=hook):
                    second.write_text(module + f"    {hook}\n" if hook else "")
                    result = subprocess.run([sys.executable, "-EB", str(runner), "--ci-jobs", "2"],
                                            capture_output=True, timeout=30)
                    if hook:
                        self.assertIn(b"discovery hook reached", result.stderr)
                    if failure is None:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertIn(b"Ran 3 of 3 tests", result.stderr)
                        self.assertIn(b"PASS test_second.Second.test_b", result.stderr)
                    else:
                        self.assertEqual(result.returncode, 1, result.stderr)
                        self.assertIn(failure, result.stderr)

    def test_ci_platform_strict_allows_only_allowlisted_os_skips(self):
        import run_tests

        self.assertEqual(run_tests.platform_allowed_skips(False, "win32"), frozenset())
        self.assertEqual(run_tests.platform_allowed_skips(True, "linux"), frozenset())
        self.assertEqual(run_tests.platform_allowed_skips(True, "darwin"), frozenset())
        self.assertGreater(len(run_tests.platform_allowed_skips(True, "win32")), 0)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runner = root / "run_tests.py"
            shutil.copyfile(DEV / runner.name, runner)
            # Without --ci-jobs, --ci-platform-strict is rejected by argparse.
            bad_cli = subprocess.run(
                [sys.executable, "-EB", str(runner), "--ci-platform-strict"],
                capture_output=True, text=True, timeout=30,
            )
            self.assertNotEqual(bad_cli.returncode, 0)
            self.assertIn("--ci-platform-strict requires --ci-jobs", bad_cli.stderr)

            # A non-allowlisted skip fails closed even with --ci-platform-strict.
            (root / "test_probe.py").write_text(dedent("""\
                import unittest
                class Probe(unittest.TestCase):
                    def test_ok(self): pass
                    def test_unexpected_skip(self): self.skipTest("not allowed")
            """), encoding="utf-8")
            failed = subprocess.run(
                [sys.executable, "-EB", str(runner), "--ci-jobs", "1", "--ci-platform-strict"],
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(failed.returncode, 1, failed.stderr)
            self.assertIn("Unexpected skipped tests", failed.stderr)

            # An allowlisted skip passes when paired with at least one passing test.
            class FakeCase(unittest.TestCase):
                def test_ok(self):
                    pass

                def test_allowed(self):
                    self.skipTest("os-impossible")

            suite = unittest.TestSuite([FakeCase("test_ok"), FakeCase("test_allowed")])
            allowed_id = FakeCase("test_allowed").id()
            clean, ran, passed, skipped, log = run_tests.run_group(suite, frozenset({allowed_id}))
            self.assertTrue(clean, log)
            self.assertEqual(ran, 2)
            self.assertEqual(passed, [FakeCase("test_ok").id()])
            self.assertEqual(skipped, [allowed_id])

    def test_ci_runner_fails_fast_with_actionable_diagnostic_on_python_below_311(self):
        from contextlib import redirect_stderr
        import io
        from unittest.mock import patch
        import run_tests

        self.assertIsNone(run_tests.ci_python_error((3, 11, 0), "/usr/bin/python3.11", has_tomllib=True))
        old_msg = run_tests.ci_python_error((3, 9, 6), "/usr/bin/python3", has_tomllib=False, ci_jobs=2)
        self.assertIn("Python 3.11+", old_msg)
        self.assertIn("3.9.6", old_msg)
        self.assertIn("tomllib", old_msg)
        self.assertIn("--ci-jobs 2", old_msg)
        no_toml = run_tests.ci_python_error((3, 12, 0), "/opt/py", has_tomllib=False, ci_jobs=2)
        self.assertIn("lacks stdlib 'tomllib'", no_toml)

        err = io.StringIO()
        with patch.object(sys, "argv", ["run_tests.py", "--ci-jobs", "2"]), \
                patch.object(run_tests.sys, "version_info", (3, 9, 6, "final", 0)), \
                patch.object(run_tests, "supervised_ci") as supervised, \
                redirect_stderr(err):
            with self.assertRaises(SystemExit) as exited:
                run_tests.main()
        self.assertEqual(exited.exception.code, 1)
        supervised.assert_not_called()
        self.assertIn("Python 3.11+", err.getvalue())
        self.assertIn("tomllib", err.getvalue())

    def test_diagnostic_preview_trial_honors_cargo_home_and_reports_missing_cargo(self):
        import runpy
        from unittest.mock import patch

        trial = runpy.run_path(str(DEV / "diagnostic-preview-trial.py"))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            bin_dir = root / "cargo-home" / "bin"
            bin_dir.mkdir(parents=True)
            fake_cargo = bin_dir / ("cargo.cmd" if os.name == "nt" else "cargo")
            fake_cargo.write_text("#!/bin/sh\nexit 0\n")
            fake_cargo.chmod(0o700)
            exe, child_env = trial["resolve_cargo"](
                {"PATH": str(root), "CARGO_HOME": str(root / "cargo-home"), "RUSTUP_HOME": str(root / "rustup")}
            )
            self.assertEqual(Path(exe).resolve(), fake_cargo.resolve())
            self.assertEqual(child_env["RUSTUP_HOME"], str(root / "rustup"))
            self.assertEqual(Path(child_env["PATH"].split(os.pathsep)[0]).resolve(), bin_dir.resolve())

            empty_env = {k: v for k, v in os.environ.items() if k not in ("CARGO", "CARGO_HOME")}
            empty_env["PATH"] = str(root)
            run = subprocess.run([sys.executable, "-EB", str(DEV / "diagnostic-preview-trial.py")],
                                 env=empty_env, capture_output=True, timeout=15)
            self.assertEqual(run.returncode, 1)
            self.assertIn(b"CARGO_HOME", run.stderr)
            self.assertIn(b"RUSTUP_HOME", run.stderr)

    def test_ci_scheduler_preserves_module_and_class_fixtures_and_handles_single_job_exit(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runner = root / "run_tests.py"
            shutil.copyfile(DEV / runner.name, runner)
            log_file = root / "fixture.log"
            # Use a splittable module name to prove fixture detection prevents splitting.
            (root / "test_showcase.py").write_text(dedent(f"""\
                from pathlib import Path
                import unittest
                LOG = Path({str(log_file)!r})
                def setUpModule():
                    with LOG.open("a") as f: f.write("mod_up\\n")
                def tearDownModule():
                    with LOG.open("a") as f: f.write("mod_down\\n")
                class FixtureCase(unittest.TestCase):
                    @classmethod
                    def setUpClass(cls):
                        with LOG.open("a") as f: f.write("cls_up\\n")
                    @classmethod
                    def tearDownClass(cls):
                        with LOG.open("a") as f: f.write("cls_down\\n")
                    def test_one(self): pass
                    def test_two(self): pass
            """))
            (root / "test_preview_captures.py").write_text(dedent("""\
                import unittest
                class PlainCase(unittest.TestCase):
                    def test_a(self): pass
                    def test_b(self): pass
            """))
            res = subprocess.run([sys.executable, "-EB", str(runner), "--ci-jobs", "2"],
                                 capture_output=True, text=True, timeout=30)
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(log_file.read_text().splitlines(), ["mod_up", "cls_up", "cls_down", "mod_down"])
            pass_lines = [l for l in res.stderr.splitlines() if l.startswith("PASS ")]
            self.assertEqual(pass_lines, [
                "PASS test_preview_captures.PlainCase.test_a",
                "PASS test_preview_captures.PlainCase.test_b",
                "PASS test_showcase.FixtureCase.test_one",
                "PASS test_showcase.FixtureCase.test_two",
            ])
            # Single-job direct execution still fails closed on os._exit(0).
            (root / "test_preview_captures.py").write_text(
                "import os, unittest\nclass Crash(unittest.TestCase):\n    def test_crash(self): os._exit(0)\n"
            )
            crashed = subprocess.run([sys.executable, "-EB", str(runner), "--ci-jobs", "1"],
                                     capture_output=True, text=True, timeout=30)
            self.assertEqual(crashed.returncode, 1, crashed.stderr)
            self.assertIn("FAILED", crashed.stderr)

    def test_ci_workflow_covers_release_tests_no_std_pedantic_packaging_and_repeatability(self):
        import re

        workflow = (DEV.parent / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        test_job = workflow.split("\n  test:\n")[1].split("\n  lint:\n")[0]
        self.assertIn("    defaults:\n      run:\n        shell: bash\n", test_job)
        self.assertNotIn("cmp -s", workflow)
        for command in (
            "cargo +${{ matrix.rust }} check --lib --offline",
            "cargo +${{ matrix.rust }} check --lib --release --offline",
            "cargo +${{ matrix.rust }} test --offline --all-features",
            "cargo +${{ matrix.rust }} test --offline --example diagnostic_preview",
            "cargo +${{ matrix.rust }} test --offline --example strfence_bench",
            "cargo +${{ matrix.rust }} test --release --offline --all-features",
            "cargo +${{ matrix.rust }} test --release --offline --example diagnostic_preview",
            "cargo +${{ matrix.rust }} test --release --offline --example strfence_bench",
            'cmp "$scratch/expected-stdout" "$scratch/stdout"',
            "RUSTUP_TOOLCHAIN=1.85.0 python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/diagnostic-preview-trial.py",
            "cargo +${{ matrix.rust }} test --release --offline --locked --manifest-path dev/path-consumer/Cargo.toml",
            "cargo +stable clippy --offline --all-targets --all-features --message-format=json -- -D warnings",
            "cargo +stable clippy --offline --all-targets --all-features -- -D warnings -D clippy::pedantic",
            "cargo +stable clippy --offline --locked --manifest-path dev/path-consumer/Cargo.toml --all-targets -- -D warnings -D clippy::pedantic",
            "python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_tests.py --ci-jobs 2",
            "--ci-platform-strict",
            'dev/run_showcase.py --output "$scratch/showcase1"',
            'dev/run_showcase.py --output "$scratch/showcase2"',
            'diff -ru "$scratch/showcase1" "$scratch/showcase2"',
        ):
            with self.subTest(command=command):
                self.assertIn(command, workflow)

        package_step = workflow.split("      - name: Verify and test the packaged crate\n")[1].split("\n  lint:\n")[0]
        self.assertIn(".packages[0].publish == null", package_step)
        self.assertIn("CHANGELOG.md", package_step)
        self.assertIn("cargo +1.85.0 test --release --offline --manifest-path \"$package_manifest\"", package_step)
        match = re.search(r"grep -E '([^']+)' <<< \"\$archive_paths\"", package_step)
        self.assertIsNotNone(match, "missing packaged crate exclusion regex")
        excluded = re.compile(match.group(1))
        for repo_only in (
            "dev/run_tests.py",
            "docs/showcase.md",
            "examples/strfence_bench.rs",
            "CONTRIBUTING.md",
            "SECURITY.md",
            "CODE_OF_CONDUCT.md",
        ):
            with self.subTest(repo_only=repo_only):
                self.assertRegex(repo_only, excluded)
        for packaged in (
            "README.md",
            "CHANGELOG.md",
            "LICENSE-MIT",
            "LICENSE-APACHE",
            "docs/architecture.md",
            "src/lib.rs",
            "tests/clamp_utf8.rs",
            "examples/diagnostic_preview.rs",
        ):
            with self.subTest(packaged=packaged):
                self.assertNotRegex(packaged, excluded)

    def test_packaged_markdown_has_no_broken_relative_links_and_manifest_compat(self):
        import re
        import tomllib
        from cargo_compatibility import compatibility_evidence

        repo = DEV.parent
        manifest_bytes = (repo / "Cargo.toml").read_bytes()
        readme_bytes = (repo / "README.md").read_bytes()
        ev = compatibility_evidence(manifest_bytes, readme=readme_bytes)
        self.assertEqual(ev.status, "manifest", ev)

        manifest = tomllib.loads(manifest_bytes.decode("utf-8"))
        included = manifest["package"]["include"]
        packaged_files = set()
        for entry in included:
            rel = entry.lstrip("/")
            candidate = repo / rel
            if candidate.is_dir():
                for child in candidate.rglob("*"):
                    if child.is_file():
                        packaged_files.add(child.relative_to(repo).as_posix())
            elif candidate.is_file():
                packaged_files.add(rel)

        link_re = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
        broken = []
        for rel in sorted(packaged_files):
            if not rel.endswith(".md"):
                continue
            md_path = repo / rel
            in_fence = False
            for lineno, line in enumerate(md_path.read_text(encoding="utf-8").splitlines(), 1):
                if line.lstrip().startswith(("```", "~~~")):
                    in_fence = not in_fence
                    continue
                if in_fence:
                    continue
                for target in link_re.findall(line):
                    target = target.strip()
                    if target.startswith(("http://", "https://", "mailto:", "#")):
                        continue
                    rel_target = target.split("#", 1)[0].split("?", 1)[0]
                    if not rel_target:
                        continue
                    resolved = (md_path.parent / rel_target).resolve()
                    try:
                        resolved_rel = resolved.relative_to(repo.resolve()).as_posix()
                    except ValueError:
                        broken.append(f"{rel}:{lineno} -> {target} (escapes repo)")
                        continue
                    if resolved_rel not in packaged_files:
                        broken.append(f"{rel}:{lineno} -> {target} (not in .crate include list)")
        self.assertEqual(broken, [], "Broken or unpackaged relative links:\n" + "\n".join(broken))

    def test_oss_repository_has_no_private_term_leaks(self):
        import hashlib
        import re

        # One-way salted SHA-256 digests of excluded internal/private terms plus
        # generic email/home-path hygiene patterns so this guard embeds zero
        # plaintext or reversibly encoded private identifiers in the public repo.
        salt = b"strfence-oss-hygiene-v1\x00"
        sentinel_digest = "4010cec396628a748b8181244801dbf0"
        sentinel_prefix_digest = "3ebc7d61cdd7f286fe5a6e2cc10d5c62"
        blocked_digests = frozenset({
            "077ef07dbae657c99244ac289ca3f802",
            "0d8b6483ec55372c3924fe43d4ec1367",
            "150b45ec2715b0d0f88bcb9040974349",
            "1782937b6e69768f3da068dbebdbfe65",
            "1fa9166fc16f1843f488e7389e126efb",
            "276fd9908fc6ae574f30a8a3e4f058fe",
            "32de288936b8126e092b4b009b64e732",
            "44499bbd57662617ac9730359363da42",
            "4eb32ce91ed496c6d5715a90c0cdabd5",
            "4eb52826b72da6f6d32ce5eae12cdc92",
            "5580486d294d8fddc7e4368adfb963f9",
            "56ffb84bed758c9cf7f94ba822b9803d",
            "5893830100fe70dbeebe520e26b67266",
            "5a597fa0e2d96d9994f9f0aea0351ef3",
            "61edeb2c5e57e7be852ba2669ef66b3d",
            "686637c3924025b3b6d1889e84e665c3",
            "701a8868610d005b7e84279c9d75f7fd",
            "72bc5116449f1be38fdcb4b362cd3c6e",
            "7d087d535f4503a77452bc192a02f854",
            "7e70eea0b6fdc17084a45ae290488916",
            "81871f2638895e4bb623cadc035ffc7f",
            "8833bdcb4a0f0150c1a3226487851627",
            "915f780bba5dd739bc71248475137524",
            "9c22c3a687dc735a8b7c759681503caa",
            "9ff4820e899cb40226fa9e22c0d4410d",
            "a7c941f3f0385d1b16a4ae0fd9cbc233",
            "d09120455b2a96f04d6175e74e16ec87",
            "d58f8f8a741a658304e47577b7a592f7",
            "d7d31aaf67182f78f82dd49b7f38cb8e",
            "dadf52f94994e84411583c7c4ec1aa3e",
            "dee7a6b2e14b063b58e908809b3fa840",
            "e27ab6c16eb47fdd39b61d17e8888674",
            "e81bf00221f51e1f0942e1d3d533d6d9",
            "fe6b2d9defb6ae3e0d86f5f4351ed843",
            sentinel_digest,
            sentinel_prefix_digest,
        })
        generic_patterns = (
            re.compile(
                r"\b[A-Za-z0-9._%+-]+@(?:gmail|yahoo|hotmail|outlook|icloud|protonmail|proton)(?:\.[A-Za-z]{2,})?\b",
                re.IGNORECASE,
            ),
            re.compile(r"/[Uu]sers/", re.ASCII),
            re.compile(r"\\[Uu]sers\\", re.ASCII),
        )
        ident_re = re.compile(r"[A-Za-z0-9_]+")
        camel_re = re.compile(r"[A-Z]+(?=[A-Z][a-z]|\b)|[A-Z]?[a-z]+|[0-9]+")
        hyphen_re = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)+")
        prefix_hyphen_re = re.compile(r"[a-z0-9]+-")
        path_re = re.compile(r"/?[a-z0-9_.-]+(?:/[a-z0-9_.-]+)+")
        word_re = re.compile(r"[a-z0-9_-]+")
        digest_cache = {}

        def is_blocked_candidate(candidate):
            blocked = digest_cache.get(candidate)
            if blocked is None:
                digest = hashlib.sha256(salt + candidate.encode("utf-8")).hexdigest()[:32]
                blocked = digest in blocked_digests
                digest_cache[candidate] = blocked
            return blocked

        def line_has_leak(line):
            for pat in generic_patterns:
                if pat.search(line):
                    return True
            low = line.lower()
            candidates = set()
            for tok in ident_re.findall(line):
                tok_low = tok.lower()
                candidates.add(tok_low)
                if "_" in tok_low:
                    parts = [part for part in tok_low.split("_") if part]
                    candidates.update(parts)
                    for idx in range(len(parts) - 1):
                        candidates.add(f"{parts[idx]}_{parts[idx + 1]}")
                cparts = [part.lower() for part in camel_re.findall(tok)]
                candidates.update(cparts)
                for idx in range(len(cparts) - 1):
                    first, second = cparts[idx], cparts[idx + 1]
                    candidates.add(f"{first}{second}")
                    candidates.add(f"{first}_{second}")
                    candidates.add(f"{first}-{second}")
                    candidates.add(f"{first} {second}")
            candidates.update(prefix_hyphen_re.findall(low))
            for h in hyphen_re.findall(low):
                candidates.add(h)
                parts = h.split("-")
                for idx in range(len(parts) - 1):
                    candidates.add(f"{parts[idx]}-{parts[idx + 1]}")
            for p in path_re.findall(low.replace("\\", "/")):
                leading = "/" if p.startswith("/") else ""
                segs = [seg for seg in p.split("/") if seg]
                for idx in range(len(segs) - 1):
                    candidates.add(f"{leading}{segs[idx]}/{segs[idx + 1]}")
                    if leading:
                        candidates.add(f"{segs[idx]}/{segs[idx + 1]}")
            words = word_re.findall(low)
            for idx in range(len(words) - 1):
                first, second = words[idx], words[idx + 1]
                candidates.add(f"{first} {second}")
                candidates.add(f"{first}_{second}")
                candidates.add(f"{first}-{second}")
            for idx in range(len(words) - 2):
                candidates.add(f"{words[idx]} {words[idx + 1]} {words[idx + 2]}")
            return any(is_blocked_candidate(candidate) for candidate in candidates)

        # Self-check: ensure sentinel hashes and generic personal-email/home-path rules fire.
        self.assertTrue(line_has_leak("__strfence_" + "hygiene_sentinel__"))
        self.assertTrue(line_has_leak("strfence" + "sentinel-1"))
        self.assertTrue(line_has_leak("contact: alice@" + "gmail.com"))
        self.assertTrue(line_has_leak("path = " + "/" + "Users" + "/alice/repo"))
        self.assertTrue(line_has_leak("path = C:" + "\\" + "Users" + "\\alice\\repo"))
        self.assertFalse(line_has_leak("strfence::clamp_utf8 clean public line"))

        repo = DEV.parent
        paths = None
        if (repo / ".git").exists() and shutil.which("git"):
            ls = subprocess.run(
                ["git", "-C", str(repo), "ls-files", "-z"],
                capture_output=True,
                timeout=15,
            )
            if ls.returncode == 0 and ls.stdout:
                paths = [repo / raw.decode("utf-8") for raw in ls.stdout.split(b"\x00") if raw]
        if paths is None:
            skip_dirs = {".git", "target", "__pycache__", ".ruff_cache"}
            paths = [
                path for path in sorted(repo.rglob("*"))
                if path.is_file()
                and not any(part in skip_dirs for part in path.relative_to(repo).parts)
                and path.suffix not in (".pyc", ".pyo")
            ]

        hits = []
        for path in paths:
            if not path.is_file():
                continue
            try:
                text = path.read_text(encoding="utf-8")
            except UnicodeDecodeError:
                continue
            rel = path.relative_to(repo).as_posix()
            for lineno, line in enumerate(text.splitlines(), 1):
                if line_has_leak(line):
                    hits.append(f"{rel}:{lineno}: matched blocked OSS hygiene rule")
        self.assertEqual(hits, [], "Private term leak(s) detected:\n" + "\n".join(hits))

    def test_ci_runner_fails_closed_on_unraisable_resource_warning(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            runner = root / "run_tests.py"
            shutil.copyfile(DEV / runner.name, runner)
            (root / "test_leak.py").write_text(dedent("""\
                import tempfile, unittest
                class Leak(unittest.TestCase):
                    def test_unclosed_file(self):
                        with tempfile.TemporaryDirectory() as d:
                            open(d + "/leaked.txt", "w")
            """), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, "-W", "error::ResourceWarning", "-EB", str(runner), "--ci-jobs", "2"],
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("Unraisable exception", result.stderr)
            self.assertIn("ResourceWarning", result.stderr)
