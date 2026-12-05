import json
from io import BufferedReader, BytesIO
import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from cargo_diagnostic import WORKSPACE_BLOCK_BYTES, WORKSPACE_ERROR, cargo_error_blocks, write_selected


SELECTOR = Path(__file__).with_name("cargo_diagnostic.py")


def compiler_message(rendered, level="error"):
    record = {"reason": "compiler-message", "message": {"level": level, "rendered": rendered}}
    return json.dumps(record, ensure_ascii=False).encode("utf-8") + b"\n"


class CargoDiagnosticTest(unittest.TestCase):
    def test_oversized_workspace_line_is_drained_before_the_next_header(self):
        chunk_size = WORKSPACE_BLOCK_BYTES + 1
        first_chunk = WORKSPACE_ERROR.ljust(chunk_size, b"x")
        inside_line = b"error: not a separate Cargo error".ljust(chunk_size, b"y")
        actual_header = b"error: next physical line"
        with BufferedReader(BytesIO(first_chunk + inside_line + b"end\r\n" + actual_header + b"\n")) as stream:
            self.assertEqual(list(cargo_error_blocks(stream)), [[WORKSPACE_ERROR], [actual_header]])

    def test_buffered_iteration_keeps_reading_the_enrolled_stream(self):
        with BufferedReader(BytesIO(b"error: correct\n")) as stream:
            stream.readline = BytesIO(b"error: different input\n").readline
            stream.read = BytesIO(b"error: different input\n").read
            self.assertEqual(list(cargo_error_blocks(stream)), [[b"error: correct"]])

    def test_chunk_boundary_error_headers_and_adjacent_oversized_blocks(self):
        for offset in range(32760, 32777):
            with self.subTest(offset=offset):
                payload = b"a" * (offset - 1) + b"\nerror: boundary hit\nnext line\nerror: second\n"
                with BufferedReader(BytesIO(payload)) as stream:
                    self.assertEqual(
                        list(cargo_error_blocks(stream)),
                        [[b"error: boundary hit", b"next line"], [b"error: second"]],
                    )

        legacy = b"error: " + b"z" * (3 * WORKSPACE_BLOCK_BYTES)
        with BufferedReader(BytesIO(b"noise\n" * 100 + legacy + b"\nerror: after\n")) as stream:
            self.assertEqual(list(cargo_error_blocks(stream)), [[legacy], [b"error: after"]])

    def test_saved_workspace_error_keeps_peak_allocations_below_the_line_length(self):
        with TemporaryDirectory() as directory:
            capture = Path(directory) / "cargo.stdout"
            stderr = Path(directory) / "cargo.stderr"
            capture.write_bytes(b"")
            size = 2 * 1024 * 1024
            stderr.write_bytes(WORKSPACE_ERROR + b"x" * size + b"\n")
            probe = (
                "import runpy, sys, tracemalloc\n"
                "from pathlib import Path\n"
                "select = runpy.run_path(sys.argv[1])['select_diagnostic']\n"
                "tracemalloc.start()\n"
                "view = select(Path(sys.argv[2]), Path(sys.argv[3]))\n"
                "print(view is None, tracemalloc.get_traced_memory()[1])\n"
            )
            result = subprocess.run(
                [sys.executable, "-IB", "-c", probe, str(SELECTOR), str(capture), str(stderr)],
                check=True, capture_output=True, text=True,
            )
            refused, peak = result.stdout.split()
            self.assertEqual(refused, "True")
            self.assertLess(int(peak), size // 2)

    def test_retained_legacy_line_and_ordinary_iterable_keep_their_contracts(self):
        legacy = b"error: " + b"a" * (2 * WORKSPACE_BLOCK_BYTES)
        with BufferedReader(BytesIO(legacy + b"\n")) as stream:
            self.assertEqual(list(cargo_error_blocks(stream)), [[legacy]])

        class IterableLines:
            def __iter__(self):
                return iter([legacy + b"\n"])

            def readline(self):
                raise AssertionError("unsolicited physical read")

        self.assertEqual(list(cargo_error_blocks(IterableLines())), [[legacy]])

    def test_retries_only_the_unwritten_selected_bytes(self):
        class ShortWriter(BytesIO):
            def write(self, data):
                return super().write(data[:3])

        with TemporaryDirectory() as directory:
            path = Path(directory) / "native.jsonl"
            path.write_bytes(compiler_message("edit 界 here"))
            output = ShortWriter()
            self.assertTrue(write_selected(path, None, output))
            self.assertEqual(output.getvalue(), "edit 界 here".encode())

    def test_unwritable_output_cannot_report_a_successful_selection(self):
        class StalledWriter(BytesIO):
            def __init__(self, count):
                super().__init__()
                self.count = count

            def write(self, data):
                return self.count

        with TemporaryDirectory() as directory:
            path = Path(directory) / "native.jsonl"
            path.write_bytes(compiler_message("x"))
            for count in (None, 0, True, -1, 2, 1.0):
                with self.subTest(count=count):
                    with self.assertRaises(BlockingIOError if count is None else OSError):
                        write_selected(path, None, StalledWriter(count))

    def test_isolated_single_file_selector(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            script = root / SELECTOR.name
            shutil.copyfile(SELECTOR, script)
            capture = root / "capture.jsonl"
            capture.write_bytes(compiler_message("full diagnostic"))
            result = subprocess.run([sys.executable, "-IB", script, capture], capture_output=True)
            self.assertEqual((result.returncode, result.stdout, result.stderr), (0, b"full diagnostic", b""))

    def test_cli_reads_dash_paths_and_reports_unknown_options(self):
        with TemporaryDirectory() as directory:
            for argv, name in ((["-"], "-"), (["--", "--help"], "--help")):
                with self.subTest(name=name):
                    (Path(directory) / name).write_bytes(compiler_message("selected field"))
                    result = subprocess.run([sys.executable, "-B", SELECTOR.resolve(), *argv],
                                            cwd=directory, capture_output=True)
                    self.assertEqual((result.returncode, result.stdout, result.stderr), (0, b"selected field", b""))

            (Path(directory) / "--unknown").write_bytes(compiler_message("must select explicitly"))
            result = subprocess.run([sys.executable, "-B", SELECTOR.resolve(), "--unknown"],
                                    cwd=directory, capture_output=True)
            self.assertEqual((result.returncode, result.stdout), (2, b""))
            self.assertIn(b"usage:", result.stderr)

    def run_selector(self, contents, cargo_stderr=None):
        with TemporaryDirectory() as directory:
            capture = Path(directory) / "check.jsonl"
            capture.write_bytes(contents)
            command = [sys.executable, "-B", SELECTOR, capture]
            if cargo_stderr is not None:
                stderr = Path(directory) / "check.stderr"
                stderr.write_bytes(cargo_stderr)
                command.extend(["--triage-stderr", stderr])
            result = subprocess.run(command, capture_output=True)
            self.assertEqual(capture.read_bytes(), contents)
            if cargo_stderr is not None:
                self.assertEqual(stderr.read_bytes(), cargo_stderr)
            return result

    def test_selects_first_rendered_error_from_noisy_capture(self):
        diagnostic = "error: café\r\n  fix this"
        contents = b"".join([
            b"proc macro output\n",
            b'{"reason":"compiler-artifact"}\n',
            compiler_message("warning: setup", level="warning"),
            compiler_message(None),
            compiler_message(""),
            compiler_message(diagnostic),
            compiler_message("error: later"),
        ])

        result = self.run_selector(contents)

        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, diagnostic.encode("utf-8"))
        self.assertEqual(result.stderr, b"")

    def test_reports_when_no_rendered_error_exists(self):
        contents = compiler_message("warning: setup", level="warning")
        contents += compiler_message(None) + compiler_message("")

        result = self.run_selector(contents)

        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"no rendered compiler error found", result.stderr)
        self.assertIn(b"Inspect the saved Cargo captures.", result.stderr)

    def test_reports_the_line_containing_invalid_cargo_json(self):
        result = self.run_selector(b"tool output\n{\"reason\":\n" + compiler_message("error: later"))

        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"invalid Cargo JSON on line 2", result.stderr)
        self.assertIn(b"Inspect the saved Cargo captures.", result.stderr)

    def test_triage_keeps_compiler_error_bytes_and_precedence(self):
        rendered = "error: café\r\n  full diagnostic\r\n  no final newline"
        cargo_stderr = (
            b"error: cannot update the lock file /fixture/Cargo.lock because --locked was passed to prevent this\n"
        )

        result = self.run_selector(compiler_message(rendered), cargo_stderr)

        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stderr, b"")
        self.assertEqual(result.stdout, rendered.encode("utf-8"))

    def test_triage_recognizes_locked_resolution_and_gives_conditional_recovery(self):
        lockfile = b"/checkout with spaces/oracle/Cargo.lock"
        messages = [
            b"error: cannot update the lock file " + lockfile + b" because --locked was passed to prevent this\n",
            b"error: the lock file " + lockfile + b" needs to be updated but --locked was passed to prevent this\r\n",
        ]
        for message in messages:
            with self.subTest(message=message):
                result = self.run_selector(b"", b"Updating crates.io index\n" + message)
                self.assertEqual(result.returncode, 0)
                self.assertEqual(result.stderr, b"")
                self.assertIn(lockfile, result.stdout)
                guidance = [
                    b"Reconcile and verify: compare the affected Cargo.toml",
                    b"regenerate and review this lockfile only if intentional",
                    b"correct an unexpected change in the manifest",
                    b"rerun the original Cargo command with --locked",
                ]
                offsets = [result.stdout.index(step) for step in guidance]
                self.assertEqual(offsets, sorted(offsets))

    def test_triage_falls_back_for_unrecognized_or_ambiguous_stderr(self):
        unknown = b"error: unable to find dependency while running --locked with Cargo.lock\n"
        ambiguous = (
            b"error: cannot update the lock file /first/Cargo.lock because --locked was passed to prevent this\n"
            b"error: cannot update the lock file /second/Cargo.lock because --locked was passed to prevent this\n"
        )
        for cargo_stderr in (unknown, ambiguous):
            with self.subTest(cargo_stderr=cargo_stderr):
                result = self.run_selector(b"", cargo_stderr)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, b"")
                self.assertIn(b"Inspect the saved Cargo captures.", result.stderr)

    def test_missing_local_package_shows_the_path_and_conditional_repair(self):
        for directory in (b"/checkout/local crates/codec", rb"C:\checkout\local crates\codec"):
            with self.subTest(directory=directory):
                error = (
                    b"error: no matching package named `codec` found\r\nlocation searched: " + directory
                    + b"\r\nrequired by package `consumer v0.1.0`\r\n"
                )
                result = self.run_selector(b"", error)
                self.assertEqual(result.returncode, 0)
                self.assertEqual(result.stderr, b"")
                self.assertIn(b'Unresolved local Cargo dependency "codec"', result.stdout)
                self.assertIn(b'Required by "consumer v0.1.0"', result.stdout)
                self.assertIn(json.dumps(directory.decode()).encode(), result.stdout)
                self.assertIn(b"Confirm the local Cargo.toml declares the requested package", result.stdout)
                self.assertIn(b"restore that crate and its Cargo.toml", result.stdout)
                self.assertIn(b"rerun the original Cargo command", result.stdout)

    def test_workspace_dependency_chain_keeps_manifest_paths_and_dependency_names_distinct(self):
        nested = (
            b"error: failed to load manifest for workspace member `/ws/application`\n"
            b"referenced by workspace at `/ws/Cargo.toml`\n"
            b"\nCaused by:\n  failed to load manifest for dependency `middle`\n"
            b"\nCaused by:\n  failed to load manifest for dependency `underlying-crate`\n"
            b"\nCaused by:\n  failed to read `/ws/vendored-source/Cargo.toml`\n"
            b"\nCaused by:\n  No such file or directory (os error 2)\n"
        )
        middle = b"\nCaused by:\n  failed to load manifest for dependency `middle`\n"
        direct = nested.replace(middle, b"")
        deeper = nested.replace(middle, middle + middle.replace(b"middle", b"lower"))
        boundary = direct + b"\n" * (16 * 1024 - len(direct))
        for report, chain in (
            (direct, b'"underlying-crate"'),
            (nested, b'"middle" -> "underlying-crate"'),
            (deeper, b'"middle" -> "lower" -> "underlying-crate"'),
            (boundary, b'"underlying-crate"'),
        ):
            with self.subTest(chain=chain):
                result = self.run_selector(b"", report)
                self.assertEqual((result.returncode, result.stderr), (0, b""))
                self.assertIn(b'Workspace member: "/ws/application"', result.stdout.splitlines())
                self.assertIn(b'Workspace manifest: "/ws/Cargo.toml"', result.stdout.splitlines())
                self.assertIn(b'Missing manifest: "/ws/vendored-source/Cargo.toml"', result.stdout.splitlines())
                self.assertIn(b"Dependency references reported by Cargo: " + chain, result.stdout.splitlines())

        for unsupported in (
            boundary + b"\n",
            boundary + b"Caused by:\n  unexpected follow-on failure",
            deeper + b"Caused by:\n  unexpected follow-on failure",
            direct.replace(b"No such file or directory (os error 2)", b"Permission denied (os error 13)"),
            direct.replace(b"/ws/vendored-source/", b"/another-workspace/"),
            direct.replace(b"underlying-crate", b"co\x1b[2Jdec"),
            nested.replace(b"middle", b"mis\tleading"),
            direct.replace(b"vendored-source", b"vendor\x00ed"),
            direct.replace(b"vendored-source", b"vendor//ed"),
            direct.replace(b"/ws/vendored-source/", b"/ws/application/"),
            direct.replace(b"/ws/vendored-source/", b"/ws/../external/"),
            nested + b"\nCaused by:\n  unrelated cause\n",
            nested + direct,
            b"error: unrelated manifest failure\n" + direct,
            direct + b"error: unrelated manifest failure\n",
        ):
            with self.subTest(unsupported=unsupported):
                result = self.run_selector(b"", unsupported)
                self.assertEqual((result.returncode, result.stdout), (1, b""))
                self.assertIn(b"Inspect the saved Cargo captures.", result.stderr)

    def test_recognizes_a_missing_local_manifest_only_from_matching_causes(self):
        causes = (
            b"error: failed to get `codec` as a dependency of package `consumer v0.1.0`\n"
            b"\nCaused by:\n  failed to load source for dependency `codec`\n"
            b"\nCaused by:\n  Unable to update /fixture/local crates/codec\n"
            b"\nCaused by:\n  failed to read `/fixture/local crates/codec/Cargo.toml`\n"
            b"\nCaused by:\n  No such file or directory (os error 2)\n"
        )
        result = self.run_selector(b"", causes)
        self.assertEqual(result.returncode, 0)
        self.assertIn(b'Local directory searched: "/fixture/local crates/codec"', result.stdout)
        mismatches = (
            causes.replace(b"(os error 2)", b"(os error 13)"),
            causes.replace(b"Unable to update /fixture/local crates/codec", b"Unable to update https://example.com/codec"),
            causes.replace(b"read `/fixture", b"read `/somewhere-else"),
            causes.replace(b"source for dependency `codec`", b"source for dependency `extra`"),
        )
        for unmatched in mismatches:
            with self.subTest(unmatched=unmatched):
                result = self.run_selector(b"", unmatched)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, b"")

    def test_registry_and_incomplete_search_reports_keep_saved_capture_fallback(self):
        header = b"error: no matching package named `codec` found\n"
        consumer = b"required by package `consumer v0.1.0`\n"
        for error in (
            header + b"location searched: crates.io index\n" + consumer,
            header + b"location searched: https://example.com/index\n" + consumer,
            header + b"location searched: /fixture/package\n",
            header + b"location searched: /fixture/package\n" + consumer
            + header + b"location searched: /second/package\n" + consumer,
        ):
            with self.subTest(error=error):
                result = self.run_selector(b"", error)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, b"")
                self.assertIn(b"Inspect the saved Cargo captures.", result.stderr)

    def test_triage_does_not_mask_malformed_json_with_a_stderr_match(self):
        cargo_stderr = (
            b"error: cannot update the lock file /fixture/Cargo.lock because --locked was passed to prevent this\n"
        )

        result = self.run_selector(b"ordinary output\n{\"reason\":\n", cargo_stderr)

        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"invalid Cargo JSON on line 2", result.stderr)
        self.assertIn(b"Inspect the saved Cargo captures.", result.stderr)
