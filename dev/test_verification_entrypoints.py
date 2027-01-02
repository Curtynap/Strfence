import json
import os
from pathlib import Path
import re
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


def _python_binding_job_names(workflow):
    """Return every ``Python bindings (<os>, <python>)`` check name the workflow's matrix produces."""
    job = workflow.split("\n  bindings-python:\n")[1].split("\n  lint:\n")[0]
    match = re.search(r"matrix:\n\s+os: \[(.*?)\]\n\s+python: \[(.*?)\]", job)
    if not match:
        raise AssertionError("bindings-python matrix is not a plain os x python product")
    unquote = lambda item: item.strip().strip("\"'")
    names = {
        f"Python bindings ({os_name}, {python})"
        for os_name in map(unquote, match.group(1).split(","))
        for python in map(unquote, match.group(2).split(","))
    }
    for os_name, python in re.findall(r"- os: (\"?[.\w-]+\"?)\n\s+python: (\"?[.\w-]+\"?)", job):
        names.add(f"Python bindings ({unquote(os_name)}, {unquote(python)})")
    return names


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
        self.assertIn("fetch-depth: 0", workflow)
        self.assertIn("dev/privacy.py --history --staged --worktree --archive", workflow)
        self.assertIn("  test:\n    needs: privacy", workflow)
        self.assertIn("  lint:\n    needs: privacy", workflow)
        self.assertIn("--no-default-features --target riscv64gc-unknown-none-elf", workflow)
        self.assertIn("--no-default-features --target wasm32-unknown-unknown", workflow)
        self.assertIn("git status --porcelain", workflow)
        guide = (DEV.parent / "CONTRIBUTING.md").read_text(encoding="utf-8")
        for line in guide.splitlines():
            if "dev/path-consumer/Cargo.toml" in line and " fmt " not in line:
                self.assertIn("--target-dir target/path-consumer", line)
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
            "cargo +stable clippy --offline --locked --manifest-path dev/path-consumer/Cargo.toml --target-dir target/path-consumer --all-targets -- -D warnings -D clippy::pedantic",
            "python3 -W error::ResourceWarning -W error::DeprecationWarning -EB dev/run_tests.py --ci-jobs 2",
            "--ci-platform-strict",
            'dev/run_showcase.py --output "$scratch/showcase1"',
            'dev/run_showcase.py --output "$scratch/showcase2"',
            'diff -ru "$scratch/showcase1" "$scratch/showcase2"',
        ):
            with self.subTest(command=command):
                self.assertIn(command, workflow)

        package_step = workflow.split("      - name: Verify and test the packaged crate\n")[1].split("\n  lint:\n")[0]
        self.assertIn('tags: ["v*", "V*"]', workflow)
        self.assertIn("run --offline --release --example chunk_bench", workflow)
        self.assertIn("dev/benchmark_platform.py --mode windows", workflow)
        self.assertIn(".packages[0].publish == []", package_step)
        self.assertIn('dev/privacy.py --rev HEAD --archive "$package_dir/$package_name.crate"', package_step)
        self.assertIn("CHANGELOG.md", package_step)
        self.assertIn("cargo +1.85.0 test --release --offline --manifest-path \"$package_manifest\"", package_step)
        match = re.search(r"grep -E '([^']+)' <<< \"\$archive_paths\"", package_step)
        self.assertIsNotNone(match, "missing packaged crate exclusion regex")
        excluded = re.compile(match.group(1))
        for repo_only in (
            "dev/run_tests.py",
            "docs/showcase.md",
            "examples/strfence_bench.rs",
            "examples/chunk_bench.rs",
            "examples/support/alloc.rs",
            ".idea/settings.xml",
            "target/release",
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
            "docs/diagnostics.md",
            "src/chunk.rs",
            "tests/chunks.rs",
            "tests/stream_chunks.rs",
            "src/lib.rs",
            "src/stream.rs",
            "src/json.rs",
            "src/csv.rs",
            "src/cstr.rs",
            "src/hygiene.rs",
            "src/markdown.rs",
            "src/markdown/chunk.rs",
            "src/preview.rs",
            "src/stream_encode.rs",
            "src/utf16.rs",
            "src/writer.rs",
            "src/url.rs",
            "src/xml.rs",
            "tests/clamp_utf8.rs",
            "tests/clamp_str_and_suffix.rs",
            "tests/stream_utf8.rs",
            "tests/stream_io_writer.rs",
            "tests/json_cstr_hygiene.rs",
            "tests/csv.rs",
            "tests/markdown.rs",
            "tests/markdown_chunks.rs",
            "tests/preview.rs",
            "tests/stream_encode.rs",
            "tests/utf16.rs",
            "tests/writer.rs",
            "tests/url.rs",
            "tests/xml.rs",
            "tests/property_invariants.rs",
            "tests/vectors.rs",
            "tests/support/vectors.rs",
            "tests/support/corpus.rs",
            "tests/support/strfence-vectors.tsv",
            "examples/diagnostic_preview.rs",
        ):
            with self.subTest(packaged=packaged):
                self.assertNotRegex(packaged, excluded)
                self.assertIn(packaged, package_step)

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
        self.assertIs(manifest["package"]["publish"], False)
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

    def test_launch_rules_protect_both_branches_and_release_tag_spellings(self):
        rules = DEV / "rulesets"
        branches = json.loads((rules / "integration.json").read_text(encoding="utf-8"))
        tags = json.loads((rules / "releases.json").read_text(encoding="utf-8"))
        for policy in [branches, tags]:
            self.assertEqual(policy["enforcement"], "active")
            self.assertEqual(policy["bypass_actors"], [])
            self.assertEqual(policy["conditions"]["ref_name"]["exclude"], [])
        self.assertCountEqual(branches["conditions"]["ref_name"]["include"],
                              ["refs/heads/main", "refs/heads/develop"])
        required = {rule["type"]: rule for rule in branches["rules"]}
        self.assertIn("deletion", required)
        self.assertIn("non_fast_forward", required)
        settings = required["required_status_checks"]["parameters"]
        self.assertTrue(settings["strict_required_status_checks_policy"])
        self.assertCountEqual([job["context"] for job in settings["required_status_checks"]],
                              ["Privacy and history", "Format and lint",
                               "Test (ubuntu-latest, Rust 1.85.0)",
                               "Test (ubuntu-latest, Rust stable)",
                               "Test (windows-latest, Rust stable)",
                               "Test (macos-latest, Rust stable)",
                               "Python bindings (ubuntu-24.04, 3.9)",
                               "Python bindings (ubuntu-latest, 3.14)",
                               "Python bindings (ubuntu-latest, 3.14t)",
                               "Python bindings (macos-latest, 3.14)",
                               "Python bindings (windows-latest, 3.14)"])
        self.assertEqual(len({job["integration_id"] for job in settings["required_status_checks"]}), 1)
        # Every required check must be a job the workflow can actually report; a check
        # that never reports would wait forever. The in-between interpreter versions, the
        # macOS/Windows free-threaded entries, the nightly sanitizer job, and the PyPy
        # refusal job stay advisory.
        workflow = (DEV.parent / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        templates = set(re.findall(r"^    name: (.+)$", workflow, re.MULTILINE))
        python_jobs = _python_binding_job_names(workflow)
        self.assertEqual(len(python_jobs), 11, python_jobs)
        # bindings/python/README.md promises free-threaded 3.14t on Linux, macOS, and Windows;
        # the two non-Linux entries are matrix `include:` additions, not part of the os x
        # python product, so a dropped include line would silently shrink the coverage.
        python_job = workflow.split("\n  bindings-python:\n")[1].split("\n  sanitizers:\n")[0]
        for os_name in ("macos-latest", "windows-latest"):
            with self.subTest(free_threaded_on=os_name):
                self.assertRegex(python_job, rf'- os: {os_name}\n\s+python: "3\.14t"')
        for context in [job["context"] for job in settings["required_status_checks"]]:
            with self.subTest(context=context):
                if context.startswith("Python bindings ("):
                    self.assertIn(context, python_jobs)
                elif context.startswith("Test ("):
                    self.assertRegex(context, r"^Test \((ubuntu|macos|windows)-latest, Rust (stable|1\.85\.0)\)$")
                else:
                    self.assertIn(context, templates)
        self.assertNotIn("Sanitizers", [job["context"] for job in settings["required_status_checks"]])
        launch = (DEV.parent / "docs/launch.md").read_text(encoding="utf-8")
        self.assertIn("require all eleven", launch)
        self.assertNotIn("all six", launch)
        self.assertCountEqual(tags["conditions"]["ref_name"]["include"],
                              ["refs/tags/v*", "refs/tags/V*"])
        self.assertCountEqual([rule["type"] for rule in tags["rules"]], ["update", "deletion"])

    def test_documented_selector_fallback_uses_the_original_stderr(self):
        guide = (DEV.parent / "docs/diagnostics.md").read_text(encoding="utf-8")
        snippet = guide.split("```python\n", 1)[1].split("```", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            capture = Path(tmp)
            (capture / "check.stderr").write_bytes(b"fallback")
            for messages, expected in [(b"", b"fallback"), (
                b'{"reason":"compiler-message","message":{"level":"error","rendered":"selected"}}\n',
                b"selected",
            )]:
                (capture / "check.jsonl").write_bytes(messages)
                run = subprocess.run([sys.executable, "-B", "-c", snippet + "\nprint(view.hex())"],
                                     env=dict(os.environ, PYTHONPATH=str(DEV), STRFENCE_CAPTURE=tmp),
                                     cwd=tmp, capture_output=True, timeout=15)
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertEqual(bytes.fromhex(run.stdout.decode().strip()), expected)

    def test_repository_privacy_includes_untracked_sources(self):
        from privacy import main

        self.assertEqual(main(["--worktree"], root=DEV.parent), 0)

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
