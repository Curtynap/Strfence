from io import BytesIO
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from textwrap import dedent
import unittest

from capture_clippy import capture, capture_status


def _find_rust_tool(name):
    override = os.environ.get(name.upper())
    if override:
        return shutil.which(override)
    found = shutil.which(name)
    if found:
        return found
    cargo_home = os.environ.get("CARGO_HOME")
    return shutil.which(name, path=os.path.join(cargo_home, "bin")) if cargo_home else None


def _env_with_tools(root, *tool_paths, extra=None):
    env = dict(os.environ)
    if extra:
        env.update(extra)
    path_entries = [str(root)]
    for tool in tool_paths:
        if tool:
            bin_dir = str(Path(tool).resolve().parent)
            if bin_dir not in path_entries:
                path_entries.append(bin_dir)
    if env.get("PATH"):
        path_entries.append(env["PATH"])
    env["PATH"] = os.pathsep.join(path_entries)
    return env


def workflow_clippy_step():
    repo = Path(__file__).resolve().parents[1]
    workflow = (repo / ".github/workflows/ci.yml").read_text()
    return dedent(workflow.split("      - name: Run Clippy\n")[1].split("        run: |\n")[1].split("      - name:")[0])


class CaptureTests(unittest.TestCase):
    def test_strict_capture_keeps_objects_distinct_from_arrays_across_decoder_boundary(self):
        terminal = b'{"reason":"build-finished","success":true}\n'
        for message, expected, rendered in (
            (b'{"level":"warning","rendered":"denied"}', 4, b"denied"),
            (b'{"level":"warning","l\\u0065vel":"note","rendered":"ambiguous"}', 3, b"ambiguous"),
            (b'[["level","warning"],["rendered","array"]]', 3, None),
            (b'{"level":"note","children":[{"level":"warning"}],"rendered":"ok"}', 0, b"ok"),
        ):
            prefix = b'{"reason":"compiler-message","message":' + message + b',"padding":"'
            for size in (4095, 4096, 4097):
                with self.subTest(message=message, size=size):
                    line = prefix + b"x" * (size - len(prefix) - 3) + b'"}\n'
                    self.assertEqual(len(line), size)
                    native, ordinary = BytesIO(), BytesIO()
                    status = capture_status(BytesIO(line + terminal), native, ordinary, deny_warnings=True)
                    self.assertEqual(status, expected)
                    self.assertEqual(native.getvalue(), line + terminal)
                    self.assertEqual(ordinary.getvalue(), line if rendered is None else rendered)

    def test_strict_capture_rejects_damaged_diagnostics_and_still_drains_both_sinks(self):
        header = b'{"reason":"compiler-message","package_id":"local","message":'
        warning = b'{"level":"warning","rendered":"warning: dep\\n"}'
        terminal = b'{"reason":"build-finished","success":true}\n'
        followup = b'{"reason":"compiler-message","message":{"level":"note","rendered":"later\\n"}}\n'
        damaged = (
            header + warning + b'\n',
            header + warning + b'}',
            b'{"message":' + warning + b',"reason":"compiler-message"\n',
            b'{"r\\u0065ason":"compiler-message","message":' + warning + b'\n',
            b'{"reason":"compiler-message","message":' + warning + b'\n',
            b'{"reason":"compiler-artifact"}' + header + warning + b'}\n',
            header + b'{"level":"warn\xffing"}}\n',
            header + b'null}\n',
            header + b'{"rendered":"missing level"}}\n',
            header + b'{"level":null}}\n',
            header + b'{"level":"warning","l\\u0065vel":"note"}}\n',
            header + warning + b',"message":{"level":"note"}}\n',
            b'{"extra":0,"r\\u0065ason":"compiler-message","message":' + warning
            + b',"reason":"compiler-artifact"}\n',
        )
        for first in damaged:
            with self.subTest(first=first):
                stream = first + b'{"reason":"compiler-artifact"}\n' + followup + terminal
                original = BytesIO()
                capture(BytesIO(stream), BytesIO(), original)
                native, ordinary = BytesIO(), BytesIO()
                self.assertEqual(capture_status(BytesIO(stream), native, ordinary, deny_warnings=True), 3)
                self.assertEqual(native.getvalue(), stream)
                self.assertEqual(ordinary.getvalue(), original.getvalue())
                self.assertTrue(ordinary.getvalue().endswith(b"later\n"))

    def test_strict_capture_accepts_unrelated_output_and_nested_warning_text(self):
        stream = (b'ordinary text\n{"reason":\n'
                  b'{"user":{"reason":"compiler-message","message":{"level":"warning"}}\n'
                  b'{"reason":"future","reason":"other","inside":{"reason":"compiler-message"}}\n'
                  b'{"reason":"compiler-message","message":{"level":"note","children":[{"level":"warning"}]}}\n'
                  b'{"reason":"build-finished","success":true}\n')
        native, ordinary = BytesIO(), BytesIO()
        self.assertEqual(capture_status(BytesIO(stream), native, ordinary, deny_warnings=True), 0)
        self.assertEqual(native.getvalue(), stream)
        self.assertEqual(ordinary.getvalue(), stream[:stream.rindex(b'{"reason":"build-finished"')])

    def test_warning_policy_preserves_both_streams_and_requires_a_confirmed_terminal(self):
        warning = b'{"reason":"compiler-message","message":{"level":"warning","rendered":"early\\n"}}\n'
        note = b'{"reason":"compiler-message","message":{"level":"note","rendered":"warning: quoted\\n"}}\n'
        success = b'{"reason":"build-finished","success":true}\n'
        for stream, expected in ((note + success, 0), (warning + note + success, 4),
                                 (warning, 3), (warning + success + success, 3),
                                 (warning + success.rstrip(), 3)):
            with self.subTest(stream=stream):
                native, ordinary = BytesIO(), BytesIO()
                status = capture_status(BytesIO(stream), native, ordinary, deny_warnings=True)
                self.assertEqual(status, expected)
                self.assertEqual(native.getvalue(), stream)
                self.assertEqual(ordinary.getvalue(), (b"early\n" if warning in stream else b"")
                                 + (b"warning: quoted\n" if note in stream else b""))

    def test_check_only_discards_both_streams_and_keeps_the_strict_policy(self):
        script = Path(__file__).with_name("capture_clippy.py")
        terminal = b'{"reason":"build-finished","success":true}\n'
        warning = b'{"reason":"compiler-message","message":{"level":"warning","rendered":"private-marker"}}\n'
        for data, code in ((terminal, 0), (warning + terminal, 4), (warning, 3), (b"", 3)):
            with self.subTest(status=code), TemporaryDirectory() as directory:
                run = subprocess.run([sys.executable, "-EB", script, "--check-only"], cwd=directory,
                                     input=data, capture_output=True, timeout=10)
                self.assertEqual((run.returncode, run.stdout, run.stderr), (code, b"", b""))
                self.assertEqual(list(Path(directory).iterdir()), [])

    def test_ci_requires_a_complete_unambiguous_final_success_without_changing_output(self):
        success = b'{"reason":"build-finished","success":true}\n'
        failed = b'{"reason":"build-finished","success":false}\n'
        error = b'{"reason":"compiler-message","message":{"level":"error","rendered":"error: blocked\\n"}}\n'
        warning = b'{"reason":"compiler-message","message":{"level":"warning","rendered":"error: quoted\\n"}}\n'
        for stream, expected in (
            (b"", False), (success, True),
            (warning + success, True), (error + success, False),
            (b'{"reason":"compiler-message","message":{"level":"error"}}\n' + success, False),
            (failed + success, False), (success + success, False),
            (success + warning + success, False), (error + warning + success, False),
            (b'{"extra":{},"success": true,"reason": "build-finished"}\r\n', True),
            (success.rstrip(), False), (success + b"trailing output\n", False),
            (success + b'{"reason":\n', False), (success + b"\n", False),
            (b'{"reason":"build-finished","success":false}\n', False),
            (b'{"reason":"build-finished","success":1}\n', False),
            (b'{"reason":"future","reason":"build-finished","success":true}\n', False),
            (b'{"reason":"build-finished","success":false,"success":true}\n', False),
            (b'{"reason":"build-finished","success":true,"extra":[NaN,Infinity,-Infinity]}\n', False),
            (b'{"reason":"build-finished","success":true,"extra":"NaN"}\n', True),
            (b'{"message":{"reason":"build-finished","success":true}}\n', False),
            (success.decode().encode("utf-16-be"), False),
        ):
            with self.subTest(stream=stream):
                original, ordinary = BytesIO(), BytesIO()
                self.assertIsNone(capture(BytesIO(stream), original, ordinary))
                native, checked = BytesIO(), BytesIO()
                self.assertIs(capture(BytesIO(stream), native, checked, check_build_finished=True), expected)
                self.assertEqual(native.getvalue(), original.getvalue())
                self.assertEqual(checked.getvalue(), ordinary.getvalue())

    @unittest.skipUnless(os.name == "posix", "requires the Bash CI pipeline")
    def test_ci_hides_diagnostics_and_preserves_exit_codes(self):
        repo = Path(__file__).resolve().parents[1]
        terminal = '{"reason":"build-finished","success":true}\n'
        warning = '{"reason":"compiler-message","message":{"level":"warning","rendered":"private-marker"}}\n'
        for data, producer, expected in (
            (terminal, 0, 0), (warning + terminal, 0, 4), ("", 0, 3),
            (terminal, 101, 101), (warning + terminal, 101, 101), ("", 101, 101),
        ):
            with self.subTest(status=expected), TemporaryDirectory() as directory:
                root = Path(directory)
                cargo = root / "cargo"
                cargo.write_text("#!/bin/sh\necho private-marker >&2\ncat <<'JSON'\n" +
                                 data + f"JSON\nexit {producer}\n")
                cargo.chmod(0o700)
                (root / "python3").symlink_to(sys.executable)
                env = _env_with_tools(root, extra={"RUNNER_TEMP": directory})
                before = set(root.iterdir())
                run = subprocess.run(["bash", "-eo", "pipefail", "-c", workflow_clippy_step()],
                                     cwd=repo, env=env, capture_output=True, timeout=10)
                self.assertEqual(run.returncode, expected, run.stderr)
                self.assertNotIn(b"private-marker", run.stdout + run.stderr)
                self.assertEqual(set(root.iterdir()), before)

    def test_ci_does_not_upload_raw_diagnostics(self):
        workflow = (Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml").read_text()
        self.assertNotIn("upload-artifact", workflow)
        self.assertIn("dev/capture_clippy.py --check-only", workflow)
        for line in workflow.splitlines():
            if "cargo +stable clippy " in line and "pedantic" in line:
                self.assertTrue(line.endswith(">/dev/null 2>&1"))

    @unittest.skipUnless(os.name == "posix" and _find_rust_tool("rustup"), "requires Bash and installed stable Clippy")
    def test_ci_lints_test_targets_with_nondefault_features_and_denies_the_warning(self):
        rustup = _find_rust_tool("rustup")
        cargo = _find_rust_tool("cargo")
        rustc = _find_rust_tool("rustc")
        installed = subprocess.run([rustup, "which", "--toolchain", "stable", "cargo-clippy"], capture_output=True)
        if installed.returncode:
            self.skipTest("stable Clippy unavailable")
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            (bin_dir / "python3").symlink_to(sys.executable)
            for directory in ("src", "tests", "dev"):
                (root / directory).mkdir()
            shutil.copyfile(Path(__file__).with_name("capture_clippy.py"), root / "dev/capture_clippy.py")
            (root / "Cargo.toml").write_text('[package]\nname="probe"\nversion="0.1.0"\nedition="2021"\n'
                                             '[features]\nextra=[]\n[workspace]\n')
            (root / "src/lib.rs").write_text("")
            site = root / "tests/feature.rs"
            for stage, expression in (("lint", "if x { true } else { false }"), ("fixed", "x")):
                with self.subTest(stage=stage):
                    site.write_text('#[cfg(feature = "extra")]\n' + f'pub fn enabled(x: bool) -> bool {{ {expression} }}\n')
                    out = root / stage
                    out.mkdir()
                    env = _env_with_tools(
                        bin_dir,
                        cargo,
                        rustc,
                        rustup,
                        extra={
                            "CARGO_NET_OFFLINE": "true",
                            "CARGO_TARGET_DIR": str(root / "target"),
                            "CARGO_TERM_COLOR": "never",
                            "GITHUB_OUTPUT": str(out / "marker"),
                            "RUNNER_TEMP": str(out),
                        },
                    )
                    run = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c",
                                          workflow_clippy_step()], cwd=root, env=env, capture_output=True, timeout=60)
                    self.assertEqual(run.returncode, 101 if stage == "lint" else 0, run.stderr)
                    self.assertNotIn(b"tests/feature.rs", run.stdout + run.stderr)
                    self.assertNotIn(b"if x", run.stdout + run.stderr)
                    self.assertEqual(list(out.iterdir()), [])

    def test_short_writes_finish_each_record_before_the_next_input(self):
        class ShortWriter(BytesIO):
            def write(self, data):
                return super().write(data[:3])

        native, ordinary = ShortWriter(), ShortWriter()
        message = b'{"reason":"compiler-message","message":{"rendered":"first diagnostic"}}\n'
        def lines():
            yield message
            self.assertEqual(native.getvalue(), message)
            self.assertEqual(ordinary.getvalue(), b"first diagnostic")
            yield b"next\n"
        capture(lines(), native, ordinary)
        self.assertEqual(native.getvalue(), message + b"next\n")
        self.assertEqual(ordinary.getvalue(), b"first diagnosticnext\n")

    def test_invalid_write_counts_stop_before_reading_another_record(self):
        def lines():
            yield b"x"
            self.fail("read past a failed write")

        class BrokenWriter(BytesIO):
            def __init__(self, count):
                super().__init__()
                self.count = count

            def write(self, data):
                return self.count

            def flush(self):
                raise AssertionError("flushed an incompletely written record")

        for count in (None, 0, -1, 2, True, 1.0):
            for role in ("native", "ordinary"):
                with self.subTest(count=count, role=role):
                    working, broken = BytesIO(), BrokenWriter(count)
                    sinks = (broken, working) if role == "native" else (working, broken)
                    with self.assertRaises(BlockingIOError if count is None else OSError):
                        capture(lines(), *sinks)
                    self.assertEqual(working.getvalue(), b"" if role == "native" else b"x")

    @unittest.skipUnless(os.name == "posix", "requires a nonblocking output pipe")
    def test_unbuffered_cli_reports_a_full_ordinary_output_pipe(self):
        script = Path(__file__).with_name("capture_clippy.py")
        read_fd, write_fd = os.pipe()
        try:
            os.set_blocking(write_fd, False)
            try:
                while True:
                    os.write(write_fd, b"x" * 4096)
            except BlockingIOError:
                pass
            # A sub-PIPE_BUF write can still fit after a larger write was refused.
            try:
                while True:
                    os.write(write_fd, b"x")
            except BlockingIOError:
                pass
            with TemporaryDirectory() as directory:
                native = Path(directory) / "native.jsonl"
                payload = b"visible\n"
                p = subprocess.run([sys.executable, "-Bu", script, native], input=payload,
                                   stdout=write_fd, stderr=subprocess.PIPE, timeout=10)
                self.assertNotEqual(p.returncode, 0)
                self.assertIn(b"BlockingIOError", p.stderr)
                self.assertEqual(native.read_bytes(), payload)
        finally:
            os.close(write_fd)
            os.close(read_fd)

    def test_cli_accepts_dash_paths_and_preserves_existing_output(self):
        script = Path(__file__).with_name("capture_clippy.py").resolve()
        with TemporaryDirectory() as directory:
            for argv, name in ((["-"], "-"), (["--", "--help"], "--help"), (["ordinary"], "ordinary")):
                with self.subTest(name=name):
                    run = subprocess.run([sys.executable, "-B", script, *argv], cwd=directory,
                                         input=b"original\n", capture_output=True)
                    self.assertEqual((run.returncode, run.stdout, run.stderr), (0, b"original\n", b""))
                    repeat = subprocess.run([sys.executable, "-B", script, *argv], cwd=directory,
                                            input=b"replacement\n", capture_output=True)
                    self.assertEqual(repeat.returncode, 1)
                    self.assertIn(b"FileExistsError", repeat.stderr)
                    self.assertEqual(repeat.stdout, b"")
                    self.assertEqual((Path(directory) / name).read_bytes(), b"original\n")

    def test_native_bytes_and_ordinary_stdout(self):
        records = (b'{"reason":"compiler-artifact"}\n'
                   b'{"reason":"compiler-message","message":{"rendered":"error: example\\n"}}\n'
                   b'plain output\xff\n'
                   b'{"reason":"future-event","details":1}\n'
                   b'{"reason":"compiler-message","message":{}}\n'
                   b'{"reason":"build-finished","success":false}\n')
        native, ordinary = BytesIO(), BytesIO()
        capture(BytesIO(records), native, ordinary)
        self.assertEqual(native.getvalue(), records)
        self.assertEqual(ordinary.getvalue(), b'error: example\nplain output\xff\n'
                         b'{"reason":"future-event","details":1}\n'
                         b'{"reason":"compiler-message","message":{}}\n')

    def test_visible_output_is_flushed_before_consuming_another_record(self):
        class FlushLog(BytesIO):
            def __init__(self):
                super().__init__()
                self.flushes = []

            def flush(self):
                self.flushes.append(self.getvalue())

        ordinary = FlushLog()
        native = BytesIO()
        message = b'{"reason":"compiler-message","message":{"rendered":"error!"}}\n'
        artifact = b'{"reason":"compiler-artifact"}\n'

        def lines():
            yield artifact
            self.assertEqual(native.getvalue(), artifact)
            self.assertEqual(ordinary.flushes, [])
            yield message
            self.assertEqual(ordinary.flushes, [b"error!"])
            yield artifact
            yield b"tail\n"

        capture(lines(), native, ordinary)
        self.assertEqual(ordinary.flushes, [b"error!", b"error!tail\n"])
        self.assertEqual(native.getvalue(), artifact + message + artifact + b"tail\n")

    def test_full_record_controls_selection_and_preserves_other_encodings(self):
        malformed = b'{"reason":"compiler-artifact","bad":}\n'
        duplicate = b'{"reason":"compiler-artifact","reason":"other"}\n'
        nested = b'{"nested":{"reason":"compiler-artifact"}}\n'
        message = json.dumps({"reason": "compiler-message", "message": {"rendered": "warning\n"}})
        for encoding in ("utf-8", "utf-8-sig", "utf-16", "utf-32"):
            with self.subTest(encoding=encoding):
                records = [malformed, duplicate, nested, message.encode(encoding)]
                native, ordinary = BytesIO(), BytesIO()
                capture(records, native, ordinary)
                self.assertEqual(native.getvalue(), b"".join(records))
                self.assertEqual(ordinary.getvalue(), malformed + duplicate + nested + b"warning\n")
