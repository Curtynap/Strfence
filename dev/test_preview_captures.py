"""Exercise selection, output ownership and renderer failures through the group CLI."""
import argparse
import errno
import io
import json
import os
from pathlib import Path, PureWindowsPath
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import preview_captures


CLI = Path(__file__).with_name("preview_captures.py")


class PreviewParserTests(unittest.TestCase):
    def test_both_commands_honor_the_configured_default_help_formatter(self):
        class LocalHelp(argparse.HelpFormatter):
            def format_help(self):
                return "Configured help layout\n" + super().format_help()

        initialize = argparse.ArgumentParser.__init__

        def configured(parser, *args, **kwargs):
            kwargs.setdefault("formatter_class", LocalHelp)
            initialize(parser, *args, **kwargs)

        with patch.object(argparse.ArgumentParser, "__init__", configured):
            for build in (False, True):
                with self.subTest(build=build):
                    parser = preview_captures.preview_parser(build=build)
                    self.assertTrue(parser.format_help().startswith("Configured help layout\n"))

    def test_configured_option_registration_sees_the_ordinary_parser_and_formatter(self):
        add = argparse.ArgumentParser.add_argument

        def configured(parser, *names, **kwargs):
            if (names == ("--max-bytes",) and type(parser) is argparse.ArgumentParser
                    and parser.formatter_class is argparse.HelpFormatter):
                names = (*names, "--byte-budget")
            return add(parser, *names, **kwargs)

        with patch.object(argparse.ArgumentParser, "add_argument", configured):
            for build in (False, True):
                with self.subTest(build=build):
                    parser = preview_captures.preview_parser(build=build)
                    args = ["--output-dir", "out", "--byte-budget", "96", "--batch-preview", "log"]
                    if not build:
                        args.extend(["--renderer", "bin"])
                    parsed = parser.parse_args(args)
                    self.assertEqual((parsed.max_bytes, parsed.captures, parsed.batch_preview), ("96", [Path("log")], True))

    def test_help_uses_the_terminal_width_when_displayed(self):
        for build in (False, True):
            with self.subTest(build=build):
                parser = preview_captures.preview_parser(build=build)
                with patch.dict(os.environ, COLUMNS="42"):
                    narrow = parser.format_help()
                with patch.dict(os.environ, COLUMNS="120"):
                    wide = parser.format_help()
                self.assertIn("--batch-preview", narrow)
                self.assertIn("--batch-preview", wide)
                self.assertNotEqual(narrow, wide)


class PreviewCapturesTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.output = self.root / "selected"

    def capture(self, project, field):
        path = self.root / project / "output.jsonl"
        path.parent.mkdir()
        path.write_text(json.dumps({"reason": "compiler-message", "message": {
            "level": "error", "rendered": field,
        }}) + "\n", encoding="utf-8")
        return path

    def run_group(self, *captures, renderer=sys.executable, flags=()):
        # The only fields used with the Python test renderer are fixed test programs.
        options = {"umask": 0o022} if os.name == "posix" else {}
        return subprocess.run(
            [sys.executable, "-EB", str(CLI), "--renderer", renderer, "--output-dir", str(self.output),
             *flags, "--", *map(str, captures)], capture_output=True, **options,
        )

    def test_group_continues_after_selection_and_renderer_errors(self):
        partial = "import sys\nsys.stdout.buffer.write(b'partial')\nsys.exit(7)"
        good = "import sys\nsys.stdout.buffer.write(b'final')"
        deep = self.root / "nested.jsonl"
        depth = 32_768
        record = b'{"extra":' + b'[' * depth + b'0' + b']' * depth + b'}\n'
        deep.write_bytes(record)
        # The interpreter decides its JSON nesting limit. An accepted record
        # with only metadata has no rendered error to select.
        try:
            json.loads(record)
        except RecursionError:
            reason = b"Cargo JSON nesting exceeds the parser limit on line 1"
        else:
            reason = b"no rendered compiler error found"
        missing = self.root / "missing.jsonl"
        first = self.capture("a", partial)
        last = self.capture("b", good)
        original = last.read_bytes()
        proc = self.run_group(first, deep, missing, last)
        self.assertEqual((proc.returncode, proc.stdout), (1, b"partialfinal"))
        self.assertIn(os.fsencode(deep) + b": " + reason + b". Inspect the saved Cargo captures.",
                      proc.stderr.splitlines())
        self.assertIn(os.fsencode(missing), proc.stderr)
        files = sorted(self.output.iterdir())
        self.assertEqual([p.name for p in files], [f"{i:04d}.diagnostic" for i in range(1, 5)])
        self.assertEqual([p.read_bytes() for p in files], [partial.encode(), b"", b"", good.encode()])
        self.assertEqual(last.read_bytes(), original)
        if os.name == "posix":
            self.assertEqual(self.output.stat().st_mode & 0o777, 0o700)
            self.assertEqual({p.stat().st_mode & 0o777 for p in files}, {0o600})

    def test_decoder_recursion_reports_its_line_and_continues(self):
        deep = self.root / "nested.jsonl"
        deep.write_bytes(b"cargo status\n{}\n")
        marker = self.root / "rendered"
        field = f"open({str(marker)!r}, 'w').close()"
        last = self.capture("next", field)
        decode = json.JSONDecoder.decode

        def refuse_nested(decoder, text):
            if text == "{}\n":
                raise RecursionError("decoder nesting limit")
            return decode(decoder, text)

        args = [str(CLI), "--renderer", sys.executable, "--output-dir", str(self.output), str(deep), str(last)]
        with patch.object(sys, "argv", args), patch.object(json.JSONDecoder, "decode", refuse_nested):
            with patch.object(sys, "stderr", new_callable=io.StringIO) as stderr:
                self.assertEqual(preview_captures.main(), 1)
        self.assertEqual(stderr.getvalue(), f"{deep}: Cargo JSON nesting exceeds the parser limit on line 2. "
                                           "Inspect the saved Cargo captures.\n")
        self.assertEqual((self.output / "0001.diagnostic").read_bytes(), b"")
        self.assertEqual((self.output / "0002.diagnostic").read_bytes(), field.encode())
        self.assertTrue(marker.is_file())

    def test_success_and_existing_directory(self):
        field = "import sys\nsys.stdout.buffer.write(b'ok')"
        source = self.capture("a", field)
        run = self.run_group(source, source)
        self.assertEqual((run.returncode, run.stdout, run.stderr), (0, b"okok", b""))
        first = self.output / "0001.diagnostic"
        first.write_bytes(b"preserve")
        repeated = self.run_group(source)
        self.assertNotEqual(repeated.returncode, 0)
        self.assertEqual((repeated.stdout, first.read_bytes()), (b"", b"preserve"))

    def test_missing_renderer_keeps_all_selected_fields(self):
        source = self.capture("a", "selected text")
        run = self.run_group(source, source, renderer=str(self.root / "absent-renderer"))
        self.assertEqual((run.returncode, run.stdout), (1, b""))
        self.assertIn(b"absent-renderer", run.stderr)
        self.assertEqual([p.read_bytes() for p in sorted(self.output.iterdir())], [b"selected text"] * 2)

    def test_batch_reports_a_saved_field_that_cannot_be_read(self):
        if os.name != "posix" or os.geteuid() == 0:
            self.skipTest("requires unprivileged POSIX file permissions")
        source = self.capture("a", "selected text")
        renderer = self.framed_fixture()
        run = subprocess.run(
            [sys.executable, "-EB", str(CLI), "--renderer", renderer, "--output-dir", self.output,
             "--batch-preview", "--", source, source],
            umask=0o400, capture_output=True,
        )
        self.output.chmod(0o700)
        self.assertEqual((run.returncode, run.stdout), (1, b""))
        self.assertFalse((self.root / "trace.jsonl").exists())
        for number in (1, 2):
            saved = self.output / f"{number:04}.diagnostic"
            self.assertIn(os.fsencode(saved), run.stderr)
            self.assertEqual(saved.stat().st_mode & 0o777, 0o200)
            saved.chmod(0o600)
            self.assertEqual(saved.read_bytes(), b"selected text")

    def test_source_cannot_be_created_by_opening_its_destination(self):
        missing_input = self.output / "0001.diagnostic"
        result = self.run_group(missing_input)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.output.exists())

    def test_manual_cap_is_forwarded_while_intermediate_fields_stay_complete(self):
        source = self.capture("a", "évidence")
        renderer = self.root / "renderer"
        args = [str(CLI), "--renderer", str(renderer), "--output-dir", str(self.output),
                "--max-bytes", "1", "--", str(source)]
        with patch.object(sys, "argv", args), patch.object(subprocess, "run") as run:
            run.return_value.returncode = 0
            self.assertEqual(preview_captures.main(), 0)
        self.assertEqual(run.call_args.args[0], [renderer, "--max-bytes", "1"])
        self.assertEqual((self.output / "0001.diagnostic").read_bytes(), "évidence".encode())

    def framed_fixture(self):
        if os.name != "posix":
            self.skipTest("standalone test renderer uses a POSIX shebang")
        path = self.root / "renderer"
        path.write_text(r'''#!/usr/bin/env python3
import fcntl
import json
import os
from pathlib import Path
import sys

stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
batch = sys.argv[1:] == ["--batch"]
trace = Path(__file__).with_name("trace.jsonl")
lock = Path(__file__).with_name("active-worker").open("ab")
try:
    fcntl.flock(lock, (fcntl.LOCK_EX if batch else fcntl.LOCK_SH) | fcntl.LOCK_NB)
except BlockingIOError:
    sys.exit("renderer overlaps a live batch worker")

def record(field, cap):
    with trace.open("a") as log:
        print(json.dumps([os.getpid(), sys.argv[1:], len(field), cap]), file=log)

if not batch:
    field = stdin.read()
    arg = sys.argv[2] if len(sys.argv) == 3 else "4096"
    record(field, arg)
    if arg == "bad":
        print("invalid native cap", file=sys.stderr)
        sys.exit(1)
    stdout.write(field[:int(arg)] + b"\n")
    sys.exit()

trailing = False
while header := stdin.read(8):
    size = int.from_bytes(header[:4], "big")
    cap = int.from_bytes(header[4:], "big")
    field = stdin.read(size)
    record(field, cap)
    if field == b"reject":
        print("native field rejection", file=sys.stderr)
        sys.exit(7)
    if field == b"short-header":
        stdout.write(b"\x00\x00")
        break
    if field in (b"empty-length", b"huge-length", b"short-body"):
        size = {b"empty-length": 0, b"huge-length": 0xffffffff, b"short-body": 30}[field]
        stdout.write(size.to_bytes(4, "big") + (b"partial" if field == b"short-body" else b""))
        if field == b"empty-length":
            # Keep the worker alive until the client aborts the rejected frame.
            stdout.flush()
            stdin.read()
        break
    trailing |= field == b"trailing"
    report = field[:cap] + b"\n"
    stdout.write(len(report).to_bytes(4, "big") + report)
    stdout.flush()
if trailing:
    stdout.write(b"unexpected")
''', encoding="utf-8")
        path.chmod(0o700)
        return path

    def trace(self):
        return [json.loads(line) for line in (self.root / "trace.jsonl").read_text().splitlines()]

    def test_dedicated_renderer_reads_from_byte_zero_after_buffered_probe(self):
        saved = self.root / "field"
        received = self.root / "received"
        script = "from pathlib import Path\nimport sys\nPath(sys.argv[1]).write_bytes(sys.stdin.buffer.read())"
        command = [sys.executable, "-c", script, str(received)]
        batch = preview_captures.BatchPreview(command, 4096)
        line = b"complete diagnostic\n"
        for size in (4100, 130001):
            with self.subTest(size=size):
                field = (line * (size // len(line) + 1))[:size]
                saved.write_bytes(field)
                with saved.open("rb", buffering=65536) as stream:
                    self.assertEqual(batch.render(stream), 0)
                actual = received.read_bytes()
                self.assertEqual(len(actual), size)
                self.assertEqual(actual, field)

    def test_batch_routes_by_complete_field_size_and_keeps_the_full_field(self):
        renderer = self.framed_fixture()
        fields = ["d" * 4097, "a" * 4096, "e", "b" * 4097, "c"]
        inputs = [self.capture(str(i), field) for i, field in enumerate(fields)]
        result = self.run_group(*inputs, renderer=renderer, flags=("--batch-preview", "--max-bytes", "+002"))
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, b"dd\naa\ne\nbb\nc\n", b""))
        first_large, small, next_small, large, last = self.trace()
        self.assertEqual(first_large[1:], [["--max-bytes", "+002"], 4097, "+002"])
        self.assertEqual(small[1:], [["--batch"], 4096, 2])
        self.assertEqual(next_small, [small[0], ["--batch"], 1, 2])
        self.assertEqual(large[1:], [["--max-bytes", "+002"], 4097, "+002"])
        self.assertEqual(last[1:], [["--batch"], 1, 2])
        self.assertNotEqual(last[0], small[0])
        self.assertEqual([f.read_bytes() for f in sorted(self.output.iterdir())], [v.encode() for v in fields])

    def test_failed_frames_do_not_emit_partial_reports_or_replay_the_field(self):
        renderer = self.framed_fixture()
        failures = ["short-header", "empty-length", "huge-length", "short-body", "reject"]
        fields = ["ok", *failures, "last"]
        result = self.run_group(*(self.capture(str(i), s) for i, s in enumerate(fields)),
                                renderer=renderer, flags=("--batch-preview",))
        self.assertEqual((result.returncode, result.stdout), (1, b"ok\nlast\n"))
        self.assertEqual(result.stderr.count(b"incomplete batch preview response header"), 1)
        self.assertEqual(result.stderr.count(b"invalid batch preview response length"), 2)
        self.assertEqual(result.stderr.count(b"incomplete batch preview response body"), 1)
        self.assertEqual(result.stderr.count(b"native field rejection"), 1)
        rows = self.trace()
        self.assertEqual([r[2] for r in rows], [len(s) for s in fields])
        self.assertEqual(len({r[0] for r in rows}), len(failures) + 1)
        self.assertEqual([f.read_text() for f in sorted(self.output.iterdir())], fields)

    def test_fixture_rejects_overlap_and_releases_a_killed_worker(self):
        renderer = self.framed_fixture()
        # A reply proves the owner has acquired the lock before either contender starts.
        import select
        with subprocess.Popen([renderer, "--batch"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as owner:
            try:
                owner.stdin.write(b"\x00\x00\x00\x02\x00\x00\x00\x02ok")
                owner.stdin.flush()
                self.assertTrue(select.select([owner.stdout], [], [], 10)[0], "worker did not answer")
                self.assertEqual(owner.stdout.read(7), b"\x00\x00\x00\x03ok\n")
                for flags in ([], ["--batch"]):
                    contender = subprocess.run([renderer, *flags], input=b"", capture_output=True, timeout=10)
                    self.assertNotEqual(contender.returncode, 0)
                    self.assertEqual(contender.stdout, b"")
            finally:
                owner.kill()
                owner.wait(timeout=10)
        last = self.capture("last", "last")
        result = self.run_group(last, renderer=renderer, flags=("--batch-preview",))
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, b"last\n", b""))
        self.assertEqual([r[2] for r in self.trace()], [2, 4])

    def test_batch_detects_trailing_worker_output(self):
        renderer = self.framed_fixture()
        run = self.run_group(self.capture("a", "trailing"), renderer=renderer, flags=("--batch-preview",))
        self.assertEqual((run.returncode, run.stdout), (1, b"trailing\n"))
        self.assertIn(b"unexpected trailing output", run.stderr)

    def test_trailing_worker_output_does_not_skip_the_next_large_field(self):
        renderer = self.framed_fixture()
        fields = ["trailing", "a" * 4097, "last"]
        run = self.run_group(*(self.capture(str(i), s) for i, s in enumerate(fields)),
                             renderer=renderer, flags=("--batch-preview", "--max-bytes", "3"))
        self.assertEqual((run.returncode, run.stdout), (1, b"tra\naaa\nlas\n"))
        self.assertIn(b"unexpected trailing output", run.stderr)

    def test_unrepresentable_or_invalid_caps_use_the_single_field_command(self):
        renderer = self.framed_fixture()
        source = self.capture("a", "keep")
        for cap, status, output in (("4294967296", 0, b"keep\nkeep\n"), ("bad", 1, b"")):
            with self.subTest(cap=cap):
                self.output = self.root / cap
                run = self.run_group(source, source, renderer=renderer, flags=("--batch-preview", "--max-bytes", cap))
                self.assertEqual((run.returncode, run.stdout), (status, output))
                self.assertEqual([row[1] for row in self.trace()[-2:]], [["--max-bytes", cap]] * 2)
                self.assertEqual([f.read_bytes() for f in self.output.iterdir()], [b"keep", b"keep"])

    def test_capture_limits_follow_the_input_in_both_render_modes(self):
        renderer = self.framed_fixture()
        a, b, c, d = [self.capture(name, name * 4) for name in "abcd"]
        for flags in ((), ("--batch-preview",)):
            with self.subTest(flags=flags):
                self.output = self.root / ("batch" if flags else "single")
                result = self.run_group(a, b, c, a, d, b, renderer=renderer, flags=(
                    *flags, "--max-bytes", "2", "--capture-max-bytes", a, "0",
                    "--capture-max-bytes", c, "+4294967296", "--capture-max-bytes", d, "bad",
                ))
                self.assertEqual((result.returncode, result.stdout, result.stderr),
                                 (1, b"\nbb\ncccc\n\nbb\n", b"invalid native cap\n"))
                self.assertEqual([p.read_bytes() for p in sorted(self.output.iterdir())],
                                 [b"aaaa", b"bbbb", b"cccc", b"aaaa", b"dddd", b"bbbb"])
                if flags:
                    first, second, wide, third, invalid, last = self.trace()[-6:]
                    self.assertEqual((first[0], first[3], second[3]), (second[0], 0, 2))
                    self.assertEqual(wide[1], ["--max-bytes", "+4294967296"])
                    self.assertEqual(invalid[1], ["--max-bytes", "bad"])
                    self.assertEqual((third[3], last[3]), (0, 2))

    def test_capture_limits_reject_unknown_and_repeated_bindings_before_writing(self):
        source = self.capture("a", "complete")
        for bindings in (("--capture-max-bytes", self.root / "absent", "1"),
                         ("--capture-max-bytes", source, "1", "--capture-max-bytes", source, "2")):
            with self.subTest(bindings=bindings):
                result = self.run_group(source, flags=bindings)
                self.assertEqual(result.returncode, 2)
                self.assertIn(b"distinct input capture", result.stderr)
                self.assertFalse(self.output.exists())

    def test_windows_bindings_distinguish_files_and_preserve_true_aliases(self):
        upper, lower, alias, missing = map(PureWindowsPath, ["Case.jsonl", "case.jsonl", "CASE.JSONL", "CaSe.jsonl"])
        paths = {str(name): self.root / str(i) for i, name in enumerate((upper, lower, alias, missing))}
        paths[str(upper)].write_bytes(b"identical contents")
        paths[str(lower)].write_bytes(b"identical contents")
        os.link(paths[str(upper)], paths[str(alias)])
        samefile = os.path.samefile

        def compare(left, right):
            return samefile(paths[str(left)], paths[str(right)])

        bind = preview_captures._windows_capture_bindings
        with patch.object(os.path, "samefile", side_effect=compare):
            for first, second in [("0", "96"), (Path("one.stderr"), Path("two.stderr"))]:
                captures = [upper, lower, alias, upper]
                result = bind(captures, [(upper, first), (lower, second)])
                self.assertEqual([result.get(p) for p in captures], [first, second, first, first])
                alias_only = bind(captures, [(alias, first)])
                self.assertEqual([alias_only.get(p) for p in captures], [first, None, first, first])
                self.assertIsNone(bind(captures, [(upper, first), (alias, second)]))
                self.assertIsNone(bind([upper], [(lower, first)]))
                self.assertIsNone(bind([upper], [(missing, first)]))
                self.assertEqual(bind([upper], [(alias, first)]).get(upper), first)

    def test_windows_unbound_or_identically_spelled_inputs_need_no_file_identity_check(self):
        upper, lower, other = map(PureWindowsPath, ["Case", "case", "another"])
        with patch.object(os.path, "samefile", side_effect=AssertionError("unexpected stat")):
            for options in ([], [(other, "1")]):
                result = preview_captures._windows_capture_bindings([upper, lower, other, other], options)
                self.assertIs(type(result), dict)
                self.assertIsNone(result.get(upper))
            self.assertIsNone(preview_captures._windows_capture_bindings([other], [(other, "1"), (other, "2")]))

    def test_library_renderer_observes_fallback_published_between_fields(self):
        first, second = self.capture("first", "initial"), self.capture("second", "")
        stderr = self.root / "second.stderr"
        stderr.write_bytes(b"error: cannot update the lock file /sample/Cargo.lock because --locked was passed to prevent this\n")
        fallbacks = {}
        seen = []

        class Renderer:
            def render(self, saved):
                seen.append(saved.read())
                fallbacks[second] = stderr
                return 0

        self.output.mkdir()
        args = argparse.Namespace(captures=[first, second], output_dir=self.output)
        self.assertEqual(preview_captures.render_captures(args, fallbacks, ["unused"], Renderer()), 0)
        self.assertEqual(seen[0], b"initial")
        self.assertIn(b"/sample/Cargo.lock", seen[1])

    def test_existing_group_renderer_receives_only_the_saved_field(self):
        class Recorder:
            def render(self, saved):
                return int(saved.read() != b"complete")

        source = self.capture("a", "complete")
        self.output.mkdir()
        args = argparse.Namespace(captures=[source], output_dir=self.output)
        self.assertEqual(preview_captures.render_captures(args, {}, ["unused"], Recorder()), 0)

    def test_batch_missing_renderer_continues_and_retains_both_selections(self):
        source = self.capture("a", "keep")
        result = self.run_group(source, source, renderer=self.root / "missing", flags=("--batch-preview",))
        self.assertEqual((result.returncode, result.stdout), (1, b""))
        self.assertEqual(result.stderr.count(os.fsencode(self.root / "missing")), 2)
        self.assertEqual([f.read_bytes() for f in self.output.iterdir()], [b"keep", b"keep"])

    def test_missing_renderer_oserror_without_filename_includes_renderer_path(self):
        def win_missing(*_args, **_kwargs):
            error = FileNotFoundError(errno.ENOENT, "The system cannot find the file specified")
            self.assertIsNone(error.filename)
            raise error

        renderer = (self.root / "absent-renderer").absolute()
        small = self.capture("small", "keep")
        large = self.capture("large", "x" * 4097)

        for name, flags, inputs, target_attr in (
            ("single_shot", [], [small, small], "run"),
            ("batch_worker", ["--batch-preview"], [small, small], "Popen"),
            ("batch_fallback", ["--batch-preview"], [large], "run"),
        ):
            with self.subTest(case=name):
                out_dir = self.root / f"out-{name}"
                argv = [
                    str(CLI), "--renderer", str(renderer), "--output-dir", str(out_dir),
                    *flags, "--", *map(str, inputs),
                ]
                stderr = io.StringIO()
                with patch.object(sys, "argv", argv), \
                        patch.object(subprocess, target_attr, side_effect=win_missing), \
                        patch.object(sys, "stderr", stderr):
                    self.assertEqual(preview_captures.main(), 1)
                self.assertEqual(stderr.getvalue().count(str(renderer)), len(inputs))
                self.assertIn("The system cannot find the file specified", stderr.getvalue())
                expected_bytes = [b"x" * 4097] if name == "batch_fallback" else [b"keep"] * len(inputs)
                self.assertEqual([f.read_bytes() for f in sorted(out_dir.iterdir())], expected_bytes)

        # Windows-style backslash paths must not be double-escaped and OSError subclasses stay intact.
        win_path = PureWindowsPath(r"C:\runner\tmp\absent-renderer")
        with patch.object(subprocess, "run", side_effect=win_missing):
            with self.assertRaises(FileNotFoundError) as run_err:
                preview_captures._run_renderer([win_path], stdin=None)
        self.assertIn(r"C:\runner\tmp\absent-renderer", str(run_err.exception))
        with patch.object(subprocess, "Popen", side_effect=win_missing):
            with self.assertRaises(FileNotFoundError) as popen_err:
                preview_captures._spawn_batch_worker(win_path)
        self.assertIn(r"C:\runner\tmp\absent-renderer", str(popen_err.exception))

        # Empty-string filename and PermissionError(filename=None) also attach the path and keep subclass.
        def win_denied(*_args, **_kwargs):
            raise PermissionError(errno.EACCES, "Access is denied", "")

        with patch.object(subprocess, "run", side_effect=win_denied):
            with self.assertRaises(PermissionError) as denied_err:
                preview_captures._run_renderer([win_path], stdin=None)
        self.assertIn(r"C:\runner\tmp\absent-renderer", str(denied_err.exception))
        self.assertIn("Access is denied", str(denied_err.exception))

        # Non-launch OSErrors with filename=None keep their original message verbatim.
        class FailingRenderer:
            def render(self, _saved):
                raise OSError("plain renderer failure")

        non_launch_out = self.root / "non-launch"
        non_launch_out.mkdir()
        args = argparse.Namespace(captures=[small], output_dir=non_launch_out)
        stderr = io.StringIO()
        with patch.object(sys, "stderr", stderr):
            self.assertEqual(preview_captures.render_captures(args, {}, [renderer], FailingRenderer()), 1)
        self.assertEqual(stderr.getvalue(), "plain renderer failure\n")

    def test_closed_stdout_pipe_reports_each_failure_and_keeps_all_selections(self):
        renderer = self.framed_fixture()
        captures = [self.capture("a", "first"), self.capture("b", "second")]
        reader, writer = os.pipe()
        os.close(reader)
        with os.fdopen(writer, "wb") as closed_pipe:
            result = subprocess.run([sys.executable, "-EB", str(CLI), "--renderer", renderer, "--batch-preview",
                                     "--output-dir", self.output, "--", *captures], stdout=closed_pipe,
                                    stderr=subprocess.PIPE)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stderr, (f"{os.strerror(errno.EPIPE)} (os error {errno.EPIPE})\n" * 2).encode())
        self.assertEqual([f.read_bytes() for f in sorted(self.output.iterdir())], [b"first", b"second"])
        self.assertEqual(len(self.trace()), 2)

    def test_partial_destination_writes_only_offer_the_remaining_suffix(self):
        with patch.object(sys, "stdout") as stdout, patch.object(os, "write", side_effect=[2, 1, 3]) as write:
            stdout.fileno.return_value = 1
            preview_captures.write_report(b"abcdef")
        self.assertEqual([bytes(call.args[1]) for call in write.call_args_list], [b"abcdef", b"cdef", b"def"])
