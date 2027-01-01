"""Offline tests for `dev/benchmark_strfence.py`."""

import errno
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import benchmark_strfence as bench


MOCK_PREVIEW_SOURCE = f"""#!{sys.executable}
import json
import struct
import sys

def render_report(payload, cap):
    text = payload.decode("utf-8")
    end = min(len(payload), cap)
    while end > 0 and (payload[end] & 0xC0) == 0x80 if end < len(payload) else False:
        end -= 1
    prefix = payload[:end].decode("utf-8")
    truncated = "true" if len(prefix.encode("utf-8")) < len(payload) else "false"
    return (
        f"preview={{json.dumps(prefix, ensure_ascii=False)}}\\n"
        f"original_bytes={{len(payload)}}\\n"
        f"truncated={{truncated}}\\n"
    ).encode("utf-8")

args = sys.argv[1:]
if args in (["--batch"], ["--batch-size-bound"]):
    stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
    while True:
        header = stdin.read(8)
        if not header:
            break
        size, cap = struct.unpack(">II", header)
        payload = stdin.read(size)
        report = render_report(payload, cap)
        stdout.write(struct.pack(">I", len(report)) + report)
        stdout.flush()
elif len(args) == 2 and args[0] == "--max-bytes":
    cap = int(args[1])
    payload = sys.stdin.buffer.read()
    sys.stdout.buffer.write(render_report(payload, cap))
else:
    sys.stderr.write("invalid mock args\\n")
    sys.exit(2)
"""


MOCK_BENCH_SOURCE = f"""#!{sys.executable}
import json
import sys

payload = {{
    "schema_version": 1,
    "allocator_probe_detected": True,
    "allocator_probe_calls": 1,
    "allocator_probe_bytes": 64,
    "cases": [
        {{
            "name": "ascii_4k_early",
            "encoding": "ascii",
            "input_bytes": 4096,
            "cap_mode": "early",
            "max_bytes": 2039,
            "retained_bytes": 2039,
            "backed_off_bytes": 0,
            "was_truncated": True,
            "samples": 3,
            "iters_per_sample": 1000,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 120.0,
            "median_ns": 125.0,
            "p95_ns": 130.0,
            "mean_ns": 125.0,
            "max_ns": 130.0,
            "median_throughput_mib_s": 31250.0,
            "median_throughput_gb_s": 32.768,
            "samples_ns_per_op": [120.0, 125.0, 130.0],
        }},
        {{
            "name": "utf8_4byte_4k_early",
            "encoding": "utf8_4byte",
            "input_bytes": 4096,
            "cap_mode": "early",
            "max_bytes": 2039,
            "retained_bytes": 2036,
            "backed_off_bytes": 3,
            "was_truncated": True,
            "samples": 3,
            "iters_per_sample": 1000,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 400.0,
            "median_ns": 410.0,
            "p95_ns": 420.0,
            "mean_ns": 410.0,
            "max_ns": 420.0,
            "median_throughput_mib_s": 9527.5,
            "median_throughput_gb_s": 9.990,
            "samples_ns_per_op": [400.0, 410.0, 420.0],
        }},
    ],
}}
print(json.dumps(payload))
"""


class BenchmarkStatsAndParsersTests(unittest.TestCase):
    def test_summarize_samples_handles_odd_even_and_empty(self):
        odd = bench.summarize_samples([30.0, 10.0, 20.0, 50.0, 40.0])
        self.assertEqual(odd["samples"], 5)
        self.assertEqual(odd["min"], 10.0)
        self.assertEqual(odd["median"], 30.0)
        self.assertEqual(odd["p95"], 50.0)
        self.assertEqual(odd["mean"], 30.0)
        self.assertEqual(odd["max"], 50.0)

        even = bench.summarize_samples([10.0, 40.0, 20.0, 30.0])
        self.assertEqual(even["median"], 25.0)
        self.assertEqual(even["p95"], 40.0)

        with self.assertRaises(ValueError):
            bench.summarize_samples([])

    def test_ru_maxrss_unit_conversion(self):
        self.assertEqual(bench.ru_maxrss_to_bytes(2_097_152, "darwin"), 2_097_152)
        self.assertEqual(bench.ru_maxrss_to_bytes(2048, "linux"), 2_097_152)
        with self.assertRaises(ValueError):
            bench.ru_maxrss_to_bytes(-1, "darwin")

    def test_parse_time_stderr_for_macos_and_linux(self):
        mac_stderr = (
            "        0.01 real         0.00 user         0.00 sys\n"
            "             1867776  maximum resident set size\n"
            "              983040  peak memory footprint\n"
        )
        self.assertEqual(
            bench.parse_time_stderr(mac_stderr, "darwin"),
            {"max_rss_bytes": 1_867_776, "peak_footprint_bytes": 983_040},
        )

        linux_stderr = (
            "\tUser time (seconds): 0.00\n"
            "\tMaximum resident set size (kbytes): 2048\n"
        )
        self.assertEqual(
            bench.parse_time_stderr(linux_stderr, "linux"),
            {"max_rss_bytes": 2_097_152, "peak_footprint_bytes": None},
        )

    def test_validate_clamp_results_enforces_zero_allocations_and_live_probe(self):
        valid = {
            "schema_version": 1,
            "allocator_probe_detected": True,
            "allocator_probe_calls": 1,
            "allocator_probe_bytes": 64,
            "cases": [{"name": "c", "alloc_calls": 0, "alloc_bytes": 0}],
        }
        self.assertEqual(bench.validate_clamp_results(valid), valid)

        for bad in (
            {**valid, "allocator_probe_detected": False},
            {**valid, "allocator_probe_calls": 0},
            {**valid, "cases": []},
            {**valid, "cases": [{"name": "c", "alloc_calls": 1, "alloc_bytes": 0}]},
            {**valid, "cases": [{"name": "c", "alloc_calls": 0, "alloc_bytes": 16}]},
        ):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    bench.validate_clamp_results(bad)

    def test_closing_stdin_after_the_child_exited_is_not_an_error(self):
        # Under load the child can exit before the harness flushes its last buffered bytes,
        # so close() itself raises EPIPE after write() already returned. Reproduce that exact
        # state: the child is gone and bytes are still sitting in the parent's buffer.
        with tempfile.TemporaryDirectory() as tmp:
            script = Path(tmp) / "gone.py"
            script.write_text("import sys\nsys.stdout.write('x')\n", encoding="utf-8")

            def exited_child():
                proc = subprocess.Popen(
                    [sys.executable, str(script)],
                    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                )
                self.assertEqual(proc.wait(timeout=60), 0)
                proc.stdout.close()
                proc.stderr.close()
                return proc

            naive = exited_child()
            with self.assertRaises(OSError) as ctx:
                naive.stdin.write(b"pending")  # Windows fails here (EINVAL)
                naive.stdin.close()            # POSIX flushes here (EPIPE)
            self.assertIn(ctx.exception.errno, (errno.EPIPE, errno.EINVAL))
            quiet = exited_child()
            try:
                quiet.stdin.write(b"pending")
            except OSError as err:
                if not bench._is_broken_pipe(err):
                    raise
            bench._close_stdin_quietly(quiet)
            self.assertTrue(quiet.stdin.closed)
            bench._close_stdin_quietly(quiet)  # idempotent

    def test_single_invocation_tolerates_children_that_never_drain_stdin(self):
        # The parity cases run binaries that exit without reading stdin (`--help`, invalid
        # arguments). Close the read end up front so a mid-payload write hits a closed pipe
        # deterministically instead of by timing.
        closes_stdin = [
            sys.executable,
            "-c",
            "import os, sys, time; os.close(0); sys.stdout.write('x'); sys.stdout.flush(); time.sleep(0.2)",
        ]
        for payload in (b"pending input", b"a" * 65536):
            with self.subTest(payload_len=len(payload)):
                code, out, err, *_ = bench._run_single_invocation(closes_stdin, payload)
                self.assertEqual((code, out, err), (0, b"x", b""))

    def test_workloads_are_deterministic_valid_utf8_and_straddle_4k_boundary(self):
        first = bench.build_cli_workloads(4)
        second = bench.build_cli_workloads(4)
        self.assertEqual(
            [(w["name"], w["payloads_sha256"]) for w in first],
            [(w["name"], w["payloads_sha256"]) for w in second],
        )

        by_name = {w["name"]: w for w in first}
        self.assertEqual(
            set(by_name),
            {
                "short_ascii",
                "utf8_boundary_4k",
                "large_diagnostic_64k",
                "mixed_realistic",
                "step_summary_size_bound",
                "rustc_unicode_diag",
            },
        )
        for payload, cap in by_name["utf8_boundary_4k"]["items"]:
            self.assertEqual(cap, 4096)
            payload.decode("utf-8")
            self.assertEqual(payload[4096] & 0xC0, 0x80)
            self.assertGreater(len(payload), 4096)
        for payload, cap in by_name["rustc_unicode_diag"]["items"]:
            self.assertEqual(cap, 4096)
            decoded = payload.decode("utf-8")
            for needle in ("│", "─", "╭", "╰", "^", "\x1b[", "日本語", "🦀"):
                self.assertIn(needle, decoded)
            self.assertGreater(len(payload), 4096)


    def test_encode_batch_frame_and_parse_preview_report_validation(self):
        frame = bench.encode_batch_frame(b"caf\xc3\xa9", 4)
        self.assertEqual(frame, b"\x00\x00\x00\x05\x00\x00\x00\x04caf\xc3\xa9")
        with self.assertRaises(ValueError):
            bench.encode_batch_frame(b"a" * (bench.ONE_MIB + 1), 0)
        with self.assertRaises(ValueError):
            bench.encode_batch_frame(b"ok", 0x1_0000_0000)

        self.assertEqual(
            bench.parse_preview_report(b'preview="ok"\noriginal_bytes=2\ntruncated=false\n'),
            ('"ok"', 2, False),
        )
        for bad_report in (
            b'preview="ok"\noriginal_bytes=2\n',
            b'bad="ok"\noriginal_bytes=2\ntruncated=false\n',
            b'preview="ok"\noriginal_bytes=2\ntruncated=maybe\n',
            b'preview="ok"\noriginal_bytes=2\ntruncated=false',
        ):
            with self.subTest(bad_report=bad_report):
                with self.assertRaises(ValueError):
                    bench.parse_preview_report(bad_report)


class BenchmarkEndToEndMockTests(unittest.TestCase):
    def _write_executable(self, directory, name, content):
        script = directory / name
        script.write_text(content, encoding="utf-8")
        if os.name == "nt":
            shim = directory / (script.stem + ".cmd")
            shim.write_text(f'@"{sys.executable}" "{script}" %*\r\n', encoding="utf-8")
            return shim
        script.chmod(script.stat().st_mode | stat.S_IXUSR)
        return script

    def test_end_to_end_cli_harness_with_mock_binaries_and_size_bound_skips(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            mock_bench = self._write_executable(root, "mock_bench.py", MOCK_BENCH_SOURCE)
            mock_preview = self._write_executable(root, "mock_preview.py", MOCK_PREVIEW_SOURCE)
            out_dir = root / "bench_out"

            stdout = io.StringIO()
            stderr = io.StringIO()
            with patch.object(sys, "stdout", stdout), patch.object(sys, "stderr", stderr):
                code = bench.main([
                    "--output", str(out_dir),
                    "--bench-bin", str(mock_bench),
                    "--preview-bin", str(mock_preview),
                    "--cli-runs", "2",
                    "--cli-fields", "4",
                    "--no-time-probe",
                ])
            self.assertEqual(code, 0, stderr.getvalue())
            self.assertTrue((out_dir / "benchmark_results.json").is_file())
            self.assertTrue((out_dir / "summary.md").is_file())
            self.assertTrue((out_dir / "raw" / "clamp_utf8_raw.json").is_file())

            results = json.loads((out_dir / "benchmark_results.json").read_text(encoding="utf-8"))
            self.assertEqual(results["schema_version"], 1)
            self.assertTrue(results["clamp_utf8"]["allocator_probe_detected"])
            self.assertEqual(len(results["clamp_utf8"]["cases"]), 2)

            workloads = {
                w["name"]: w for w in results["diagnostic_preview"]["workloads"]
            }
            budget_modes = workloads["step_summary_size_bound"]["modes"]
            self.assertEqual(budget_modes["batch"]["frames_skipped"], 0)
            self.assertGreater(budget_modes["batch_size_bound"]["frames_skipped"], 0)
            self.assertLess(
                budget_modes["batch_size_bound"]["frames_sent"],
                budget_modes["batch"]["frames_sent"],
            )

            summary_md = (out_dir / "summary.md").read_text(encoding="utf-8")
            self.assertIn("# Strfence Benchmark Summary", summary_md)
            self.assertIn("`utf8_4byte_4k_early`", summary_md)
            self.assertIn("`step_summary_size_bound`", summary_md)

            # Re-using an existing output directory must fail without overwriting.
            existing_content = (out_dir / "benchmark_results.json").read_bytes()
            err_repeat = io.StringIO()
            with patch.object(sys, "stderr", err_repeat):
                repeat_code = bench.main([
                    "--output", str(out_dir),
                    "--bench-bin", str(mock_bench),
                    "--preview-bin", str(mock_preview),
                    "--cli-runs", "1",
                    "--cli-fields", "2",
                    "--no-time-probe",
                ])
            self.assertEqual(repeat_code, 1)
            self.assertEqual((out_dir / "benchmark_results.json").read_bytes(), existing_content)

    def test_ab_schedule_and_compare_mode_verify_equivalence_and_report_deltas(self):
        self.assertEqual(
            bench.ab_schedule(4),
            [("A", "B"), ("B", "A"), ("B", "A"), ("A", "B")],
        )
        with self.assertRaises(ValueError):
            bench.ab_schedule(0)

        # Extend mock preview with --help, invalid args, 1 MiB limit, and UTF-8 validation
        # so verify_binary_equivalence can exercise every adversarial case without Cargo.
        full_mock = f"""#!{sys.executable}
import json
import struct
import sys

MAX_INPUT = 1024 * 1024
USAGE = "usage: diagnostic_preview [--max-bytes BYTES | --batch | --batch-size-bound | --help | -h]"

def render_report(payload, cap):
    try:
        payload.decode("utf-8")
    except UnicodeDecodeError as exc:
        sys.stderr.write(f"invalid UTF-8 at byte offset {{exc.start}}\\n")
        sys.exit(1)
    end = min(len(payload), cap)
    while end > 0 and (payload[end] & 0xC0) == 0x80 if end < len(payload) else False:
        end -= 1
    prefix = payload[:end].decode("utf-8")
    truncated = "true" if len(prefix.encode("utf-8")) < len(payload) else "false"
    return (
        f"preview={{json.dumps(prefix, ensure_ascii=False)}}\\n"
        f"original_bytes={{len(payload)}}\\n"
        f"truncated={{truncated}}\\n"
    ).encode("utf-8")

args = sys.argv[1:]
if args in (["--help"], ["-h"]):
    sys.stdout.write(USAGE + "\\n")
elif args in (["--batch"], ["--batch-size-bound"]):
    stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
    while True:
        header = stdin.read(8)
        if not header:
            break
        if len(header) < 8:
            sys.stderr.write("truncated header\\n")
            sys.exit(1)
        size, cap = struct.unpack(">II", header)
        if size > MAX_INPUT:
            sys.stderr.write(f"diagnostic exceeds the {{MAX_INPUT}}-byte input limit\\n")
            sys.exit(1)
        payload = stdin.read(size)
        if len(payload) < size:
            sys.stderr.write("incomplete batch field\\n")
            sys.exit(1)
        report = render_report(payload, cap)
        stdout.write(struct.pack(">I", len(report)) + report)
        stdout.flush()
elif len(args) == 2 and args[0] == "--max-bytes":
    try:
        cap = int(args[1])
        if cap < 0:
            raise ValueError()
    except ValueError:
        sys.stderr.write("--max-bytes requires a non-negative integer that fits usize\\n")
        sys.exit(1)
    payload = sys.stdin.buffer.read(MAX_INPUT + 1)
    if len(payload) > MAX_INPUT:
        sys.stderr.write(f"diagnostic exceeds the {{MAX_INPUT}}-byte input limit\\n")
        sys.exit(1)
    sys.stdout.buffer.write(render_report(payload, cap))
else:
    sys.stderr.write(USAGE + "\\n")
    sys.exit(1)
"""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_a = self._write_executable(root, "mock_a.py", full_mock)
            bin_b = self._write_executable(root, "mock_b.py", full_mock)
            bad_b = self._write_executable(
                root,
                "mock_bad.py",
                full_mock.replace("original_bytes=", "Original_bytes="),
            )

            out_dir = root / "ab_out"
            stdout, stderr = io.StringIO(), io.StringIO()
            with patch.object(sys, "stdout", stdout), patch.object(sys, "stderr", stderr):
                code = bench.main([
                    "--output", str(out_dir),
                    "--compare-preview-a", str(bin_a),
                    "--compare-preview-b", str(bin_b),
                    "--label-a", "base",
                    "--label-b", "cand",
                    "--ab-pairs", "2",
                    "--cli-fields", "4",
                    "--stress-fields", "4",
                    "--compare-modes", "batch,batch_size_bound",
                    "--no-time-probe",
                ])
            self.assertEqual(code, 0, stderr.getvalue())
            data = json.loads((out_dir / "ab_comparison.json").read_text(encoding="utf-8"))
            self.assertEqual(data["kind"], "diagnostic_preview_ab_comparison")
            self.assertGreater(data["equivalence_checks_passed"], 20)
            self.assertEqual(data["schedule"], [["A", "B"], ["B", "A"]])
            workloads = {c["workload"] for c in data["comparisons"]}
            self.assertIn("rustc_unicode_diag", workloads)
            self.assertIn("stress_4_mixed", workloads)
            self.assertIn("stress_4_large_64k", workloads)
            self.assertIn("stress_4_rustc_unicode_diag", workloads)
            summary = (out_dir / "ab_summary.md").read_text(encoding="utf-8")
            self.assertIn("Counterbalanced A/B Comparison", summary)

            # A 1-byte output divergence must fail the equivalence gate cleanly.
            fail_out = root / "ab_fail"
            err_fail = io.StringIO()
            with patch.object(sys, "stderr", err_fail):
                fail_code = bench.main([
                    "--output", str(fail_out),
                    "--compare-preview-a", str(bin_a),
                    "--compare-preview-b", str(bad_b),
                    "--ab-pairs", "1",
                    "--cli-fields", "2",
                    "--no-time-probe",
                ])
            self.assertEqual(fail_code, 1)
            self.assertIn("equivalence mismatch", err_fail.getvalue())

    def test_compare_bench_mode_runs_counterbalanced_pairs_and_enforces_equivalence_and_zero_allocs(self):
        mock_bench_a = f"""#!{sys.executable}
import json
import sys

payload = {{
    "schema_version": 1,
    "allocator_probe_detected": True,
    "allocator_probe_calls": 1,
    "allocator_probe_bytes": 64,
    "cases": [
        {{
            "name": "ascii_4k_early",
            "encoding": "ascii",
            "input_bytes": 4096,
            "cap_mode": "early",
            "max_bytes": 2039,
            "retained_bytes": 2039,
            "backed_off_bytes": 0,
            "was_truncated": True,
            "samples": 3,
            "iters_per_sample": 1000,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 100.0,
            "median_ns": 100.0,
            "p95_ns": 105.0,
            "mean_ns": 100.0,
            "max_ns": 105.0,
            "median_throughput_mib_s": 39062.5,
            "median_throughput_gb_s": 40.96,
            "samples_ns_per_op": [95.0, 100.0, 105.0],
        }},
        {{
            "name": "utf8_rustc_diag_1mib_early",
            "encoding": "utf8_rustc_diag",
            "input_bytes": 1048576,
            "cap_mode": "early",
            "max_bytes": 4091,
            "retained_bytes": 4090,
            "backed_off_bytes": 1,
            "was_truncated": True,
            "samples": 3,
            "iters_per_sample": 10,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 150000.0,
            "median_ns": 160000.0,
            "p95_ns": 165000.0,
            "mean_ns": 160000.0,
            "max_ns": 165000.0,
            "median_throughput_mib_s": 6250.0,
            "median_throughput_gb_s": 6.554,
            "samples_ns_per_op": [150000.0, 160000.0, 165000.0],
        }},
    ],
}}
print(json.dumps(payload))
"""
        mock_bench_b = mock_bench_a.replace("160000.0", "40000.0").replace("150000.0", "38000.0").replace("165000.0", "42000.0")
        mock_bench_bad_meta = mock_bench_a.replace('"retained_bytes": 4090', '"retained_bytes": 4089')
        mock_bench_bad_alloc = mock_bench_a.replace('"alloc_calls": 0', '"alloc_calls": 1', 1)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_a = self._write_executable(root, "bench_a.py", mock_bench_a)
            bin_b = self._write_executable(root, "bench_b.py", mock_bench_b)
            bad_meta = self._write_executable(root, "bench_bad_meta.py", mock_bench_bad_meta)
            bad_alloc = self._write_executable(root, "bench_bad_alloc.py", mock_bench_bad_alloc)

            out_dir = root / "clamp_ab_out"
            stdout, stderr = io.StringIO(), io.StringIO()
            with patch.object(sys, "stdout", stdout), patch.object(sys, "stderr", stderr):
                code = bench.main([
                    "--output", str(out_dir),
                    "--compare-bench-a", str(bin_a),
                    "--compare-bench-b", str(bin_b),
                    "--label-a", "baseline",
                    "--label-b", "simd_cand",
                    "--ab-pairs", "4",
                    "--clamp-samples", "3",
                    "--clamp-sample-ms", "1",
                ])
            self.assertEqual(code, 0, stderr.getvalue())
            data = json.loads((out_dir / "ab_comparison.json").read_text(encoding="utf-8"))
            self.assertEqual(data["kind"], "clamp_utf8_ab_comparison")
            self.assertEqual(data["equivalence_checks_passed"], 2)
            self.assertEqual(data["schedule"], [["A", "B"], ["B", "A"], ["B", "A"], ["A", "B"]])
            self.assertTrue((out_dir / "raw" / "pair_01_A.json").is_file())
            self.assertTrue((out_dir / "raw" / "pair_04_B.json").is_file())

            by_name = {c["name"]: c for c in data["comparisons"]}
            diag = by_name["utf8_rustc_diag_1mib_early"]
            self.assertAlmostEqual(diag["speedup_a_over_b"], 4.0, places=3)
            self.assertEqual(diag["pairs_b_faster"], 4)
            self.assertEqual(diag["resolved_direction"], "faster")
            self.assertEqual(diag["A"]["total_alloc_calls"], 0)
            self.assertEqual(diag["B"]["total_alloc_calls"], 0)

            groups = {g["group"]: g for g in data["group_summary"]}
            self.assertIn("rustc_diag_clamped", groups)
            self.assertAlmostEqual(groups["rustc_diag_clamped"]["geomean_speedup_a_over_b"], 4.0, places=3)

            summary = (out_dir / "ab_summary.md").read_text(encoding="utf-8")
            self.assertIn("`clamp_utf8` Counterbalanced A/B Comparison", summary)
            self.assertIn("`utf8_rustc_diag_1mib_early`", summary)
            self.assertIn("4.00x", summary)

            # Retained-byte mismatch must fail the equivalence gate.
            err_meta = io.StringIO()
            with patch.object(sys, "stderr", err_meta):
                code_meta = bench.main([
                    "--output", str(root / "clamp_ab_bad_meta"),
                    "--compare-bench-a", str(bin_a),
                    "--compare-bench-b", str(bad_meta),
                    "--ab-pairs", "1",
                    "--clamp-samples", "1",
                    "--clamp-sample-ms", "1",
                ])
            self.assertEqual(code_meta, 1)
            self.assertIn("clamp equivalence mismatch", err_meta.getvalue())

            # Non-zero heap allocation in Arm B must fail strictly.
            err_alloc = io.StringIO()
            with patch.object(sys, "stderr", err_alloc):
                code_alloc = bench.main([
                    "--output", str(root / "clamp_ab_bad_alloc"),
                    "--compare-bench-a", str(bin_a),
                    "--compare-bench-b", str(bad_alloc),
                    "--ab-pairs", "1",
                    "--clamp-samples", "1",
                    "--clamp-sample-ms", "1",
                ])
            self.assertEqual(code_alloc, 1)
            self.assertIn("non-zero heap allocation", err_alloc.getvalue())

            # Mixing bench and preview compare flags in one invocation must fail clearly.
            err_mix = io.StringIO()
            with patch.object(sys, "stderr", err_mix):
                code_mix = bench.main([
                    "--output", str(root / "clamp_ab_mix"),
                    "--compare-bench-a", str(bin_a),
                    "--compare-bench-b", str(bin_b),
                    "--compare-preview-a", str(bin_a),
                    "--compare-preview-b", str(bin_b),
                ])
            self.assertEqual(code_mix, 1)
            self.assertIn("specify either", err_mix.getvalue())

    def test_rlib_inspection_compile_telemetry_and_invalid_utf8_compare_groups(self):
        def _make_ar(members):
            out = bytearray(b"!<arch>\n")
            for name, body in members:
                name_bytes = name.encode("utf-8")
                if len(name_bytes) > 15 or "/" in name:
                    # BSD extended name format (#1/<len>), as produced by macOS ar/rustc.
                    pad_name = name_bytes + b"\x00" * ((4 - len(name_bytes) % 4) % 4)
                    hdr_name = f"#1/{len(pad_name)}"
                    payload = pad_name + body
                else:
                    hdr_name = name + "/"
                    payload = body
                hdr = (
                    f"{hdr_name:<16}"
                    f"{'0':<12}"
                    f"{'0':<6}"
                    f"{'0':<6}"
                    f"{'100644':<8}"
                    f"{len(payload):<10}"
                    "`\n"
                ).encode("ascii")
                out.extend(hdr)
                out.extend(payload)
                if len(payload) & 1:
                    out.extend(b"\n")
            return bytes(out)

        mock_with_invalid_a = f"""#!{sys.executable}
import json
payload = {{
    "schema_version": 1,
    "allocator_probe_detected": True,
    "allocator_probe_calls": 1,
    "allocator_probe_bytes": 64,
    "cases": [
        {{
            "name": "ascii_4k_early",
            "encoding": "ascii",
            "input_bytes": 4096,
            "cap_mode": "early",
            "max_bytes": 2039,
            "expect_error": False,
            "invalid_position": None,
            "error_valid_up_to": None,
            "error_len": None,
            "retained_bytes": 2039,
            "backed_off_bytes": 0,
            "was_truncated": True,
            "samples": 2,
            "iters_per_sample": 100,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 100.0,
            "median_ns": 100.0,
            "p95_ns": 100.0,
            "mean_ns": 100.0,
            "max_ns": 100.0,
            "median_throughput_mib_s": 39062.5,
            "median_throughput_gb_s": 40.96,
            "samples_ns_per_op": [100.0, 100.0],
        }},
        {{
            "name": "invalid_utf8_1mib_early",
            "encoding": "utf8_rustc_diag",
            "input_bytes": 1048576,
            "cap_mode": "early",
            "max_bytes": 4091,
            "expect_error": True,
            "invalid_position": "early",
            "error_valid_up_to": 64,
            "error_len": 1,
            "retained_bytes": 0,
            "backed_off_bytes": 0,
            "was_truncated": False,
            "samples": 2,
            "iters_per_sample": 10,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 100000.0,
            "median_ns": 100000.0,
            "p95_ns": 100000.0,
            "mean_ns": 100000.0,
            "max_ns": 100000.0,
            "median_throughput_mib_s": None,
            "median_throughput_gb_s": None,
            "samples_ns_per_op": [100000.0, 100000.0],
        }},
    ],
}}
print(json.dumps(payload))
"""
        mock_with_invalid_b = mock_with_invalid_a.replace("100000.0", "1000.0")
        mock_bad_err_offset = mock_with_invalid_b.replace('"error_valid_up_to": 64', '"error_valid_up_to": 65')

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rlib_a = root / "libstrfence_a.rlib"
            rlib_b = root / "libstrfence_b.rlib"
            rlib_a.write_bytes(_make_ar([
                ("strfence-abc123.0.rcgu.o", b"A" * 4000),
                ("strfence-abc123.1.rcgu.o", b"B" * 2000),
                ("lib.rmeta", b"M" * 512),
            ]))
            rlib_b.write_bytes(_make_ar([
                ("strfence-def456.0.rcgu.o", b"C" * 1500),
                ("lib.rmeta", b"M" * 480),
            ]))
            parsed_a = bench.inspect_rlib(rlib_a)
            self.assertEqual(parsed_a["cgu_object_count"], 2)
            self.assertEqual(parsed_a["cgu_object_bytes"], 6000)
            self.assertEqual(parsed_a["rmeta_bytes"], 512)

            def _make_longname_ar(members, *, coff=False):
                out = bytearray(b"!<arch>\n")
                def _append(hdr_name, payload):
                    hdr = (
                        f"{hdr_name:<16}"
                        f"{'0':<12}"
                        f"{'0':<6}"
                        f"{'0':<6}"
                        f"{'100644':<8}"
                        f"{len(payload):<10}"
                        "`\n"
                    ).encode("ascii")
                    out.extend(hdr)
                    out.extend(payload)
                    if len(payload) & 1:
                        out.extend(b"\n")

                _append("/", b"\x00\x00\x00\x00")
                if coff:
                    _append("/", b"\x00\x00\x00\x00\x00\x00\x00\x00")
                table = bytearray()
                entries = []
                sep = b"\x00" if coff else b"/\n"
                for name, body in members:
                    raw = name.encode("utf-8")
                    if len(raw) > 15:
                        off = len(table)
                        table.extend(raw + sep)
                        entries.append((f"/{off}", body))
                    else:
                        entries.append((name + "/", body))
                if table:
                    _append("//", bytes(table))
                for hdr_name, body in entries:
                    _append(hdr_name, body)
                return bytes(out)

            for label, coff, ext in (("gnu", False, ".rcgu.o"), ("coff_o", True, ".rcgu.o"), ("coff_obj", True, ".obj")):
                with self.subTest(ar_format=label):
                    archive = root / f"libstrfence_{label}.rlib"
                    archive.write_bytes(_make_longname_ar([
                        (f"strfence-0123456789abcdef.cgu.0{ext}", b"A" * 1200),
                        (f"strfence-0123456789abcdef.cgu.1{ext}", b"B" * 800),
                        ("strfence-0123456789abcdef.lib.rmeta", b"M" * 640),
                    ], coff=coff))
                    parsed = bench.inspect_rlib(archive)
                    self.assertEqual(parsed["member_count"], 3)
                    self.assertEqual(parsed["cgu_object_count"], 2)
                    self.assertEqual(parsed["cgu_object_bytes"], 2000)
                    self.assertEqual(parsed["rmeta_bytes"], 640)

            bad_rlib = root / "not_ar.rlib"
            bad_rlib.write_bytes(b"not an archive")
            with self.assertRaises(ValueError):
                bench.inspect_rlib(bad_rlib)

            tel_a = root / "plat_a.json"
            tel_b = root / "plat_b.json"
            tel_a.write_text(json.dumps({
                "planned_cycles": 4,
                "results": [
                    {
                        "cache": "cold",
                        "verified_repair": True,
                        "first_error_ns": 225_000_000,
                        "verified_workflow_wall_ns": 350_000_000,
                    },
                    {
                        "cache": "warm",
                        "verified_repair": True,
                        "first_error_ns": 62_000_000,
                        "verified_workflow_wall_ns": 171_000_000,
                    },
                ],
            }), encoding="utf-8")
            tel_b.write_text(json.dumps({
                "planned_cycles": 4,
                "results": [
                    {
                        "cache": "cold",
                        "verified_repair": True,
                        "first_error_ns": 199_000_000,
                        "verified_workflow_wall_ns": 319_000_000,
                    },
                    {
                        "cache": "warm",
                        "verified_repair": True,
                        "first_error_ns": 61_000_000,
                        "verified_workflow_wall_ns": 170_000_000,
                    },
                ],
            }), encoding="utf-8")

            bin_a = self._write_executable(root, "inv_a.py", mock_with_invalid_a)
            bin_b = self._write_executable(root, "inv_b.py", mock_with_invalid_b)
            bad_b = self._write_executable(root, "inv_bad.py", mock_bad_err_offset)

            out_dir = root / "pareto_out"
            stdout, stderr = io.StringIO(), io.StringIO()
            with patch.object(sys, "stdout", stdout), patch.object(sys, "stderr", stderr):
                code = bench.main([
                    "--output", str(out_dir),
                    "--compare-bench-a", str(bin_a),
                    "--compare-bench-b", str(bin_b),
                    "--rlib-a", str(rlib_a),
                    "--rlib-b", str(rlib_b),
                    "--compile-telemetry-a", str(tel_a),
                    "--compile-telemetry-b", str(tel_b),
                    "--ab-pairs", "2",
                    "--clamp-samples", "2",
                    "--clamp-sample-ms", "1",
                ])
            self.assertEqual(code, 0, stderr.getvalue())
            data = json.loads((out_dir / "ab_comparison.json").read_text(encoding="utf-8"))
            groups = {g["group"]: g for g in data["group_summary"]}
            self.assertEqual(groups["valid_all"]["cases"], 1)
            self.assertAlmostEqual(groups["valid_all"]["geomean_speedup_a_over_b"], 1.0, places=3)
            self.assertEqual(groups["invalid_all"]["cases"], 1)
            self.assertAlmostEqual(groups["invalid_all"]["geomean_speedup_a_over_b"], 100.0, places=2)
            self.assertEqual(groups["invalid_early"]["cases"], 1)
            self.assertEqual(data["compile_and_size"]["rlib"]["delta_cgu_object_count"], -1)
            self.assertAlmostEqual(
                data["compile_and_size"]["telemetry"]["metrics"]["platform_cold_first_error_ms"]["delta"],
                -26.0,
                places=2,
            )
            summary = (out_dir / "ab_summary.md").read_text(encoding="utf-8")
            self.assertIn("## Compile-Time & Code-Size Telemetry", summary)
            self.assertIn("`rlib_bytes`", summary)
            self.assertIn("`platform_cold_first_error_ms`", summary)
            self.assertIn("`invalid_all`", summary)

            # Error offset mismatch must fail the equivalence gate.
            err_off = io.StringIO()
            with patch.object(sys, "stderr", err_off):
                code_off = bench.main([
                    "--output", str(root / "pareto_bad_err"),
                    "--compare-bench-a", str(bin_a),
                    "--compare-bench-b", str(bad_b),
                    "--ab-pairs", "1",
                    "--clamp-samples", "1",
                    "--clamp-sample-ms", "1",
                ])
            self.assertEqual(code_off, 1)
            self.assertIn("error_valid_up_to", err_off.getvalue())

            # Unpaired --rlib-a must fail cleanly.
            err_rlib = io.StringIO()
            with patch.object(sys, "stderr", err_rlib):
                code_rlib = bench.main([
                    "--output", str(root / "pareto_bad_rlib"),
                    "--compare-bench-a", str(bin_a),
                    "--compare-bench-b", str(bin_b),
                    "--rlib-a", str(rlib_a),
                ])
            self.assertEqual(code_rlib, 1)
            self.assertIn("--rlib-a and --rlib-b", err_rlib.getvalue())

    def test_standard_stress_fields_null_error_throughput_compare_guard_and_cargo_receipts(self):
        mock_bench_null_err = f"""#!{sys.executable}
import json
payload = {{
    "schema_version": 1,
    "debug_assertions": False,
    "build_profile": "release",
    "allocator_probe_detected": True,
    "allocator_probe_calls": 1,
    "allocator_probe_bytes": 64,
    "cases": [
        {{
            "name": "ascii_4k_early",
            "encoding": "ascii",
            "input_bytes": 4096,
            "cap_mode": "early",
            "max_bytes": 2039,
            "expect_error": False,
            "invalid_position": None,
            "invalid_kind": None,
            "error_valid_up_to": None,
            "error_len": None,
            "retained_bytes": 2039,
            "backed_off_bytes": 0,
            "was_truncated": True,
            "samples": 2,
            "iters_per_sample": 100,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 100.0,
            "median_ns": 100.0,
            "p95_ns": 100.0,
            "mean_ns": 100.0,
            "max_ns": 100.0,
            "median_throughput_mib_s": 39062.5,
            "median_throughput_gb_s": 40.96,
            "samples_ns_per_op": [100.0, 100.0],
        }},
        {{
            "name": "invalid_split_boundary_4k",
            "encoding": "ascii",
            "input_bytes": 4096,
            "cap_mode": "early",
            "max_bytes": 2039,
            "expect_error": True,
            "invalid_position": "split_boundary",
            "invalid_kind": "split_boundary",
            "error_valid_up_to": 2037,
            "error_len": 2,
            "retained_bytes": 0,
            "backed_off_bytes": 0,
            "was_truncated": False,
            "samples": 2,
            "iters_per_sample": 100,
            "alloc_calls": 0,
            "alloc_bytes": 0,
            "min_ns": 50.0,
            "median_ns": 50.0,
            "p95_ns": 50.0,
            "mean_ns": 50.0,
            "max_ns": 50.0,
            "median_throughput_mib_s": None,
            "median_throughput_gb_s": None,
            "samples_ns_per_op": [50.0, 50.0],
        }},
    ],
}}
print(json.dumps(payload))
"""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            mock_bench = self._write_executable(root, "mock_bench_null.py", mock_bench_null_err)
            mock_preview = self._write_executable(root, "mock_preview.py", MOCK_PREVIEW_SOURCE)

            # 1. Standard mode with --stress-fields + --samples alias + null error throughput
            out_dir = root / "std_stress_out"
            stdout, stderr = io.StringIO(), io.StringIO()
            with patch.object(sys, "stdout", stdout), patch.object(sys, "stderr", stderr):
                code = bench.main([
                    "--output", str(out_dir),
                    "--bench-bin", str(mock_bench),
                    "--preview-bin", str(mock_preview),
                    "--samples", "2",
                    "--cli-runs", "1",
                    "--cli-fields", "2",
                    "--stress-fields", "2",
                    "--no-time-probe",
                ])
            self.assertEqual(code, 0, stderr.getvalue())
            results = json.loads((out_dir / "benchmark_results.json").read_text(encoding="utf-8"))
            self.assertEqual(results["config"]["clamp_samples"], 2)
            self.assertEqual(results["config"]["stress_fields"], 2)
            self.assertEqual(results["clamp_utf8"]["build_profile"], "release")
            self.assertIs(results["clamp_utf8"]["debug_assertions"], False)
            by_case = {c["name"]: c for c in results["clamp_utf8"]["cases"]}
            self.assertIsNone(by_case["invalid_split_boundary_4k"]["median_throughput_mib_s"])
            self.assertIsNone(by_case["invalid_split_boundary_4k"]["median_throughput_gb_s"])
            workloads = {w["name"]: w for w in results["diagnostic_preview"]["workloads"]}
            self.assertIn("stress_2_mixed", workloads)
            self.assertIn("stress_2_large_64k", workloads)
            self.assertIn("stress_2_rustc_unicode_diag", workloads)
            self.assertNotIn("single_shot", workloads["stress_2_mixed"]["modes"])
            self.assertIn("batch", workloads["stress_2_mixed"]["modes"])
            self.assertIn("batch_size_bound", workloads["stress_2_mixed"]["modes"])
            summary_md = (out_dir / "summary.md").read_text(encoding="utf-8")
            self.assertIn("build_profile=`release`", summary_md)
            self.assertIn("| `invalid_split_boundary_4k` |", summary_md)
            self.assertIn("| n/a | n/a | 0 |", summary_md)

            # 2. Reject compare-only flags outside --compare-* and mismatched preview-only flags
            for bad_flags, expected_msg in (
                (["--ab-pairs", "2"], "compare-only"),
                (["--label-a", "custom"], "compare-only"),
                (["--compare-modes", "batch"], "compare-only"),
                (["--compile-jobs", "2"], "compare-only"),
                (["--only", "clamp", "--stress-fields", "2"], "--stress-fields requires CLI workloads"),
            ):
                with self.subTest(bad_flags=bad_flags):
                    err = io.StringIO()
                    with patch.object(sys, "stderr", err):
                        bad_code = bench.main([
                            "--output", str(root / "bad_compare_only"),
                            "--bench-bin", str(mock_bench),
                            "--preview-bin", str(mock_preview),
                            *bad_flags,
                        ])
                    self.assertEqual(bad_code, 1)
                    self.assertIn(expected_msg, err.getvalue())

            for bad_bench_compare_flag in (["--compare-modes", "batch"], ["--stress-fields", "2"]):
                with self.subTest(bad_bench_compare_flag=bad_bench_compare_flag):
                    err = io.StringIO()
                    with patch.object(sys, "stderr", err):
                        bad_code = bench.main([
                            "--output", str(root / "bad_bench_compare_only"),
                            "--compare-bench-a", str(mock_bench),
                            "--compare-bench-b", str(mock_bench),
                            *bad_bench_compare_flag,
                        ])
                    self.assertEqual(bad_code, 1)
                    self.assertIn("preview-compare-only", err.getvalue())

            # 3. Reject invalid debug_assertions / build_profile in validate_clamp_results
            base_valid = {
                "schema_version": 1,
                "allocator_probe_detected": True,
                "allocator_probe_calls": 1,
                "allocator_probe_bytes": 64,
                "cases": [{"name": "c", "alloc_calls": 0, "alloc_bytes": 0}],
            }
            with self.assertRaises(ValueError):
                bench.validate_clamp_results({**base_valid, "debug_assertions": "nope"})
            with self.assertRaises(ValueError):
                bench.validate_clamp_results({**base_valid, "build_profile": "custom"})

            # 4. CARGO_HOME/bin fallback, child PATH prepending, and JSON executable receipt parsing
            cargo_home = root / "cargo-home"
            bin_dir = cargo_home / "bin"
            bin_dir.mkdir(parents=True)
            fake_bench_exe = root / "custom-out" / "strfence_bench_receipt"
            fake_preview_exe = root / "custom-out" / "diagnostic_preview_receipt"
            fake_bench_exe.parent.mkdir(parents=True)
            fake_bench_exe.write_bytes(b"bin")
            fake_preview_exe.write_bytes(b"bin")
            fake_cargo_src = f"""#!{sys.executable}
import json, os, sys
print(json.dumps({{"reason": "compiler-artifact", "target": {{"name": "strfence_bench", "kind": ["example"]}}, "executable": {str(fake_bench_exe)!r}}}))
print(json.dumps({{"reason": "compiler-artifact", "target": {{"name": "diagnostic_preview", "kind": ["example"]}}, "executable": {str(fake_preview_exe)!r}}}))
"""
            if os.name == "nt":
                # Keep the Python helper outside bin_dir so PATHEXT with .PY cannot shadow cargo.cmd.
                helper_py = root / "_fake_cargo_helper.py"
                helper_py.write_text(fake_cargo_src, encoding="utf-8")
                fake_cargo = bin_dir / "cargo.cmd"
                fake_cargo.write_text(f'@"{sys.executable}" "{helper_py}" %*\r\n', encoding="utf-8")
            else:
                fake_cargo = self._write_executable(bin_dir, "cargo", fake_cargo_src)
            clean_env = {"PATH": str(root), "CARGO_HOME": str(cargo_home)}
            found_cargo = bench.discover_cargo(env=clean_env)
            self.assertEqual(Path(found_cargo).resolve(), fake_cargo.resolve())
            child_env = bench._cargo_child_env(found_cargo, base_env=clean_env)
            self.assertEqual(Path(child_env["PATH"].split(os.pathsep)[0]).resolve(), bin_dir.resolve())

            with patch.dict(os.environ, {"PATH": str(root), "CARGO_HOME": str(cargo_home)}, clear=False):
                os.environ.pop("CARGO", None)
                built_b, built_p = bench.build_rust_examples(root, root / "target", "release", offline=True)
            self.assertEqual(built_b, fake_bench_exe)
            self.assertEqual(built_p, fake_preview_exe)

    @unittest.skipUnless(bench._discover_rust_tool("cargo") and shutil.which("git"), "requires Cargo and git")
    def test_build_rust_examples_and_compile_lib_leave_lockfile_less_git_checkout_clean(self):
        repo = Path(__file__).resolve().parents[1]
        git = shutil.which("git")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            checkout = root / "checkout"
            for rel in (
                "Cargo.toml",
                ".gitignore",
                "README.md",
                "examples/diagnostic_preview.rs",
                "examples/strfence_bench.rs",
                "examples/support/alloc.rs",
            ):
                dest = checkout / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(repo / rel, dest)
            for src_path in sorted(p for p in (repo / "src").rglob("*") if p.is_file()):
                dest = checkout / src_path.relative_to(repo)
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(src_path, dest)
            git_env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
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

            built_bench, built_preview = bench.build_rust_examples(
                checkout, root / "target", "debug", offline=True
            )
            self.assertTrue(built_bench.is_file())
            self.assertTrue(built_preview.is_file())
            self.assertFalse((checkout / "Cargo.lock").exists())
            after_examples = subprocess.run(
                [git, "status", "--ignored", "-s"], cwd=checkout, env=git_env, check=True, capture_output=True, text=True
            )
            self.assertEqual(after_examples.stdout, "")

            elapsed_ms, rlib_info = bench._compile_lib_once(checkout, "debug", jobs=1, offline=True)
            self.assertGreater(elapsed_ms, 0.0)
            self.assertGreater(rlib_info["rlib_bytes"], 0)
            self.assertGreaterEqual(rlib_info["cgu_object_count"], 1)
            self.assertGreater(rlib_info["cgu_object_bytes"], 0)
            self.assertGreater(rlib_info["rmeta_bytes"], 0)
            self.assertFalse((checkout / "Cargo.lock").exists())
            after_lib = subprocess.run(
                [git, "status", "--ignored", "-s"], cwd=checkout, env=git_env, check=True, capture_output=True, text=True
            )
            self.assertEqual(after_lib.stdout, "")


if __name__ == "__main__":
    unittest.main()
