"""Reproducible offline benchmark harness for `strfence` and `diagnostic_preview`.

Builds (unless prebuilt binaries are supplied) and measures:
1. `strfence::clamp_utf8` latency, throughput, and confirmed zero heap allocations
   via `examples/strfence_bench.rs` across valid ASCII and multi-byte UTF-8
   (2/3/4-byte, mixed, and realistic rustc box-drawing/CJK/emoji diagnostics),
   early-cap vs full-slice vs zero-cap modes, 256 B to 1 MiB, plus invalid-UTF-8
   error paths (early/mid/late across 4 KiB & 1 MiB with exact `Utf8Error` parity).
2. `examples/diagnostic_preview.rs` single-shot vs `--batch` vs `--batch-size-bound`
   throughput, per-field latency, and per-process peak RSS (`os.wait4` `ru_maxrss`
   plus `/usr/bin/time -l` / `-v` cross-check) on realistic diagnostic payloads.
3. Counterbalanced `ABBABAAB` A/B comparisons for either `strfence_bench`
   (`--compare-bench-a` / `--compare-bench-b`) or `diagnostic_preview`
   (`--compare-preview-a` / `--compare-preview-b`), with strict output/allocation
   equivalence checks and optional compile-time & binary/rlib size telemetry
   (`--rlib-a`/`--rlib-b`, `--compile-telemetry-a`/`--compile-telemetry-b`, and
   `--measure-compile-repo-a`/`--measure-compile-repo-b`).

All artifacts are written to the caller-specified `--output` directory and any Cargo
build artifacts default to a temporary directory outside the repository.
"""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import math
import errno
import os
from pathlib import Path
import platform
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time


SCHEMA_VERSION = 1
DEFAULT_PREVIEW_CAP = 4096
ONE_MIB = 1024 * 1024
STEP_SUMMARY_TIGHT_BUDGET = 12 * 1024


def summarize_samples(values):
    """Compute min, median, nearest-rank p95, mean, and max for nonempty samples."""
    if not values:
        raise ValueError("cannot summarize an empty sample list")
    ordered = sorted(float(v) for v in values)
    n = len(ordered)
    mid = n // 2
    median = ordered[mid] if n % 2 == 1 else (ordered[mid - 1] + ordered[mid]) / 2.0
    p95_idx = min(n - 1, max(0, math.ceil(0.95 * n) - 1))
    return {
        "samples": n,
        "min": ordered[0],
        "median": median,
        "p95": ordered[p95_idx],
        "mean": sum(ordered) / n,
        "max": ordered[-1],
    }


def ru_maxrss_to_bytes(raw_maxrss, platform_name=None):
    """Convert POSIX `rusage.ru_maxrss` into bytes (bytes on macOS, KiB on Linux)."""
    plat = sys.platform if platform_name is None else platform_name
    if raw_maxrss < 0:
        raise ValueError(f"negative ru_maxrss: {raw_maxrss}")
    if plat == "darwin":
        return int(raw_maxrss)
    return int(raw_maxrss) * 1024


def parse_time_stderr(stderr_text, platform_name=None):
    """Parse `/usr/bin/time -l` (macOS) or `/usr/bin/time -v` (Linux) memory metrics."""
    plat = sys.platform if platform_name is None else platform_name
    max_rss_bytes = None
    peak_footprint_bytes = None
    if plat == "darwin":
        rss_match = re.search(r"^\s*(\d+)\s+maximum resident set size\b", stderr_text, re.MULTILINE)
        if rss_match:
            max_rss_bytes = int(rss_match.group(1))
        fp_match = re.search(r"^\s*(\d+)\s+peak memory footprint\b", stderr_text, re.MULTILINE)
        if fp_match:
            peak_footprint_bytes = int(fp_match.group(1))
    else:
        rss_match = re.search(
            r"^\s*Maximum resident set size \(kbytes\):\s*(\d+)\b", stderr_text, re.MULTILINE
        )
        if rss_match:
            max_rss_bytes = int(rss_match.group(1)) * 1024
    return {
        "max_rss_bytes": max_rss_bytes,
        "peak_footprint_bytes": peak_footprint_bytes,
    }


def encode_batch_frame(payload, cap):
    """Encode a single `diagnostic_preview --batch` request frame."""
    if len(payload) > ONE_MIB:
        raise ValueError(f"payload length {len(payload)} exceeds {ONE_MIB}")
    if not 0 <= cap <= 0xFFFFFFFF:
        raise ValueError(f"cap {cap} outside u32 range")
    return struct.pack(">II", len(payload), cap) + payload


def parse_preview_report(report):
    """Parse and validate a `diagnostic_preview` report body."""
    text = report.decode("utf-8")
    lines = text.splitlines()
    if len(lines) != 3 or not text.endswith("\n"):
        raise ValueError(f"unexpected preview report layout: {report!r}")
    if not (lines[0].startswith('preview="') and lines[0].endswith('"')):
        raise ValueError(f"malformed preview line: {lines[0]!r}")
    if not lines[1].startswith("original_bytes="):
        raise ValueError(f"malformed original_bytes line: {lines[1]!r}")
    if lines[2] not in ("truncated=true", "truncated=false"):
        raise ValueError(f"malformed truncated line: {lines[2]!r}")
    original_bytes = int(lines[1].split("=", 1)[1])
    truncated = lines[2] == "truncated=true"
    return lines[0][len("preview="):], original_bytes, truncated


def _make_realistic_diagnostic(index, target_bytes, *, utf8_boundary_at=None, extra_multibyte=False):
    """Generate a deterministic, realistic Cargo/rustc diagnostic payload of ~target_bytes."""
    header = (
        f"error[E0308]: mismatched types in case #{index:04d}\n"
        f"  --> src/module_{index % 16:02d}.rs:{100 + index}:17\n"
        f"   |\n"
        f"{100 + index:4d} |     let preview: &str = render_field(buf, cap);\n"
        f"   |                  ----   ^^^^^^^^^^^^^^^^^^^^^^ expected `&str`, found `u32`\n"
        f"   |\n"
    )
    if utf8_boundary_at is not None:
        # Place a 4-byte scalar ("🦀") so it strictly straddles `utf8_boundary_at`.
        prefix_bytes = header.encode("utf-8")
        lead_needed = utf8_boundary_at - 2 - len(prefix_bytes)
        if lead_needed < 0:
            raise ValueError("header exceeds requested UTF-8 boundary")
        note_line = "   = note: café résumé — expected borrowed diagnostic slice\n"
        filler = bytearray(prefix_bytes)
        note_bytes = note_line.encode("utf-8")
        while len(filler) + len(note_bytes) <= utf8_boundary_at - 2:
            filler.extend(note_bytes)
        pad_remaining = (utf8_boundary_at - 2) - len(filler)
        filler.extend(b"a" * pad_remaining)
        assert len(filler) == utf8_boundary_at - 2
        filler.extend("🦀".encode("utf-8"))  # occupies [boundary-2 .. boundary+2)
        tail = (
            f"\n   = help: retain complete UTF-8 scalar boundary at case {index:04d} (€ 雪 β)\n"
            + ("   = note: trailing diagnostic context line for full-slice validation\n" * 8)
        ).encode("utf-8")
        filler.extend(tail)
        payload = bytes(filler)
        # Verify valid UTF-8 and that byte `utf8_boundary_at` is a UTF-8 continuation byte.
        payload.decode("utf-8")
        assert (payload[utf8_boundary_at] & 0xC0) == 0x80
        return payload

    parts = [header.encode("utf-8")]
    total = len(parts[0])
    unit = (
        "   = note: required for `Preview<café, β, €, 雪, 🦀>` to implement `Display`\n"
        if extra_multibyte
        else "   = note: required because of the requirements on the impl of `Display` for `Field`\n"
    ).encode("utf-8")
    while total < target_bytes:
        parts.append(unit)
        total += len(unit)
    payload = b"".join(parts)
    if len(payload) > target_bytes:
        end = target_bytes
        while end > 0 and (payload[end] & 0xC0) == 0x80:
            end -= 1
        payload = payload[:end]
    payload.decode("utf-8")
    return payload


def _make_rustc_unicode_diagnostic(index, target_bytes):
    """Generate a realistic rustc/miette stderr diagnostic with box-drawing, ANSI, UTF-8 paths, CJK, and emoji."""
    header = (
        f"\x1b[1;31merror[E0308]\x1b[0m: mismatched types in `render_café_{index:04d}` (日本語 🦀)\n"
        f"  ╭─[src/モジュール/café_preview_{index % 8:02d}.rs:{140 + index}:17]\n"
        f"  │\n"
        f"{140 + index:4d} │     let preview: &str = clamp_utf8(input, 4096)?; // 境界: 雪 € β\n"
        f"  │                  ────   ^^^^^^^^^^^^^^^^^^^^^^^ expected `&str`, found `ClampResult<'_>`\n"
        f"  │\n"
        f"  ├─ \x1b[1;36mhelp\x1b[0m: call `.text()` to borrow the bounded UTF-8 slice\n"
        f"  ╰─ note: diagnostic spans include box-drawing (│─╭╰┬┴) and emoji (🦀)\n"
    ).encode("utf-8")
    span_unit = (
        f"  │   ╭─[src/診断/utf8_span_{index % 16:02d}.rs:208:9]\n"
        f"208 │   │ let msg = \"café 日本語 境界 € 雪 β 🦀 \\\"quoted\\\" \\\\path\";\n"
        f"  │   │           ────────────────────────────────────────────── ^^^^^^ mismatched span\n"
        f"  │   ╰─ \x1b[1;33mnote\x1b[0m: required by a bound in `strfence::clamp_utf8`\n"
    ).encode("utf-8")
    parts = [header]
    total = len(header)
    while total < target_bytes:
        parts.append(span_unit)
        total += len(span_unit)
    payload = b"".join(parts)
    if len(payload) > target_bytes:
        end = target_bytes
        while end > 0 and (payload[end] & 0xC0) == 0x80:
            end -= 1
        payload = payload[:end]
    payload.decode("utf-8")
    return payload


def build_cli_workloads(cli_fields, *, stress_fields=None):
    """Build deterministic CLI benchmark workloads covering short, boundary, large, mixed, and size-bound."""
    if cli_fields < 1:
        raise ValueError("cli_fields must be at least 1")
    if stress_fields is not None and stress_fields < 1:
        raise ValueError("stress_fields must be at least 1")

    short_items = [
        (_make_realistic_diagnostic(i, 560, extra_multibyte=False), DEFAULT_PREVIEW_CAP)
        for i in range(cli_fields)
    ]
    boundary_items = [
        (
            _make_realistic_diagnostic(i, 4600, utf8_boundary_at=DEFAULT_PREVIEW_CAP),
            DEFAULT_PREVIEW_CAP,
        )
        for i in range(cli_fields)
    ]
    large_items = [
        (_make_realistic_diagnostic(i, 65_536, extra_multibyte=True), DEFAULT_PREVIEW_CAP)
        for i in range(cli_fields)
    ]

    mixed_targets = (
        (560, False, None),
        (2800, True, None),
        (4600, True, DEFAULT_PREVIEW_CAP),
        (32_768, True, None),
    )
    mixed_items = []
    for i in range(cli_fields):
        size, multi, boundary = mixed_targets[i % len(mixed_targets)]
        mixed_items.append((
            _make_realistic_diagnostic(i, size, utf8_boundary_at=boundary, extra_multibyte=multi),
            DEFAULT_PREVIEW_CAP,
        ))

    budget_sizes = (900, 16_384, 65_536, 1500)
    budget_items = [
        (
            _make_realistic_diagnostic(i, budget_sizes[i % len(budget_sizes)], extra_multibyte=True),
            DEFAULT_PREVIEW_CAP,
        )
        for i in range(cli_fields)
    ]

    rustc_unicode_sizes = (4800, 16_384, 65_536, 8192)
    rustc_unicode_items = [
        (
            _make_rustc_unicode_diagnostic(i, rustc_unicode_sizes[i % len(rustc_unicode_sizes)]),
            DEFAULT_PREVIEW_CAP,
        )
        for i in range(cli_fields)
    ]

    workloads = [
        {
            "name": "short_ascii",
            "description": "Short (~560 B) ASCII rustc diagnostics within 4 KiB cap",
            "policy": "direct",
            "stress": False,
            "items": short_items,
        },
        {
            "name": "utf8_boundary_4k",
            "description": "Multi-byte (~4.6 KiB) diagnostics with 4-byte scalar straddling 4 KiB cap",
            "policy": "direct",
            "stress": False,
            "items": boundary_items,
        },
        {
            "name": "large_diagnostic_64k",
            "description": "Large (~64 KiB) mixed UTF-8 diagnostics capped to 4 KiB preview",
            "policy": "direct",
            "stress": False,
            "items": large_items,
        },
        {
            "name": "mixed_realistic",
            "description": "Mixed (560 B / 2.8 KiB / 4.6 KiB / 32 KiB) realistic capture session",
            "policy": "direct",
            "stress": False,
            "items": mixed_items,
        },
        {
            "name": "step_summary_size_bound",
            "description": "Budget-aware summary policy (12 KiB budget) where --batch-size-bound skips oversized full renders",
            "policy": "size_bound_budget",
            "budget_bytes": STEP_SUMMARY_TIGHT_BUDGET,
            "stress": False,
            "items": budget_items,
        },
        {
            "name": "rustc_unicode_diag",
            "description": "Realistic rustc stderr (4.8–64 KiB) with Unicode box-drawing (│─╭╰), ANSI, UTF-8 paths, CJK, and emoji",
            "policy": "direct",
            "stress": False,
            "items": rustc_unicode_items,
        },
    ]

    if stress_fields is not None:
        stress_mixed_targets = (
            (560, False, None),
            (4600, True, DEFAULT_PREVIEW_CAP),
            (16_384, True, None),
            (65_536, True, None),
        )
        stress_mixed_items = []
        for i in range(stress_fields):
            size, multi, boundary = stress_mixed_targets[i % len(stress_mixed_targets)]
            stress_mixed_items.append((
                _make_realistic_diagnostic(i, size, utf8_boundary_at=boundary, extra_multibyte=multi),
                DEFAULT_PREVIEW_CAP,
            ))
        stress_large_items = [
            (_make_realistic_diagnostic(i, 65_536, extra_multibyte=True), DEFAULT_PREVIEW_CAP)
            for i in range(stress_fields)
        ]
        stress_rustc_unicode_items = [
            (
                _make_rustc_unicode_diagnostic(i, rustc_unicode_sizes[i % len(rustc_unicode_sizes)]),
                DEFAULT_PREVIEW_CAP,
            )
            for i in range(stress_fields)
        ]
        workloads.extend([
            {
                "name": f"stress_{stress_fields}_mixed",
                "description": f"High-field stress ({stress_fields} mixed 560 B..64 KiB diagnostics)",
                "policy": "direct",
                "stress": True,
                "items": stress_mixed_items,
            },
            {
                "name": f"stress_{stress_fields}_large_64k",
                "description": f"High-field stress ({stress_fields} x 64 KiB mixed UTF-8 diagnostics)",
                "policy": "direct",
                "stress": True,
                "items": stress_large_items,
            },
            {
                "name": f"stress_{stress_fields}_rustc_unicode_diag",
                "description": (
                    f"High-field stress ({stress_fields} x 4.8–64 KiB rustc stderr with "
                    "box-drawing │─╭╰, ANSI, UTF-8 paths, CJK, and emoji)"
                ),
                "policy": "direct",
                "stress": True,
                "items": stress_rustc_unicode_items,
            },
        ])

    for w in workloads:
        digest = hashlib.sha256()
        total_bytes = 0
        for payload, cap in w["items"]:
            digest.update(struct.pack(">II", len(payload), cap))
            digest.update(payload)
            total_bytes += len(payload)
        w["total_input_bytes"] = total_bytes
        w["payloads_sha256"] = digest.hexdigest()
    return workloads


def _wait_process_with_rusage(proc):
    """Wait for `proc` via `os.wait4` and return `(exitcode, max_rss_bytes, user_ms, sys_ms)`."""
    if hasattr(os, "wait4") and hasattr(os, "waitstatus_to_exitcode"):
        _, status, rusage = os.wait4(proc.pid, 0)
        code = os.waitstatus_to_exitcode(status)
        proc.returncode = code
        return (
            code,
            ru_maxrss_to_bytes(rusage.ru_maxrss),
            rusage.ru_utime * 1000.0,
            rusage.ru_stime * 1000.0,
        )
    code = proc.wait()
    return code, None, None, None


def _is_broken_pipe(err):
    """Whether `err` only means the child closed its stdin.

    POSIX reports `EPIPE`; Windows reports `ERROR_NO_DATA` for a pipe whose reader has
    exited, which CPython surfaces as `OSError(EINVAL)`.
    """
    return isinstance(err, BrokenPipeError) or (
        sys.platform == "win32" and isinstance(err, OSError) and err.errno == errno.EINVAL
    )


def _close_stdin_quietly(proc):
    """Close `proc.stdin`, tolerating `EPIPE` from a child that exited without draining stdin.

    The adversarial parity cases deliberately run binaries that never read their input
    (`--help`, invalid arguments, oversized frames), so the final buffered bytes can hit a
    closed pipe. That is the child's documented behaviour, not a harness failure.
    """
    if proc.stdin is None or proc.stdin.closed:
        return
    try:
        proc.stdin.close()
    except OSError as err:
        if not _is_broken_pipe(err):
            raise
        # Closing flushes; the stream is closed afterwards, so the bytes the child
        # declined to read are simply dropped.


def _run_single_invocation(cmd, stdin_bytes):
    """Run one subprocess with deadlock-free piped I/O and per-child `wait4` resource metrics."""
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    stdout_chunks = []
    stderr_chunks = []

    def _drain(stream, sink):
        try:
            sink.append(stream.read())
        finally:
            stream.close()

    t_out = threading.Thread(target=_drain, args=(proc.stdout, stdout_chunks))
    t_err = threading.Thread(target=_drain, args=(proc.stderr, stderr_chunks))
    t_out.start()
    t_err.start()
    try:
        try:
            if stdin_bytes:
                proc.stdin.write(stdin_bytes)
        except OSError as err:
            if not _is_broken_pipe(err):
                raise
        finally:
            _close_stdin_quietly(proc)
        t_out.join()
        t_err.join()
        code, rss_bytes, user_ms, sys_ms = _wait_process_with_rusage(proc)
    except BaseException:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        _close_stdin_quietly(proc)
        t_out.join()
        t_err.join()
        raise
    return code, b"".join(stdout_chunks), b"".join(stderr_chunks), rss_bytes, user_ms, sys_ms


def _read_exact(stream, size):
    chunks = []
    remaining = size
    while remaining > 0:
        chunk = stream.read(remaining)
        if not chunk:
            break
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks)


def _execute_cli_pass(preview_bin, workload, mode, *, verify_reports=False, time_wrapper=None):
    """Execute one pass of `workload` in `mode` (`single_shot`, `batch`, or `batch_size_bound`)."""
    policy = workload["policy"]
    budget = workload.get("budget_bytes", STEP_SUMMARY_TIGHT_BUDGET)
    items = workload["items"]
    frames_sent = 0
    frames_skipped = 0
    reports = [] if verify_reports else None

    if mode == "single_shot":
        max_rss = None
        total_user_ms = 0.0
        total_sys_ms = 0.0
        have_cpu = False
        start = time.perf_counter_ns()
        for payload, cap in items:
            code, stdout, stderr, rss, user_ms, sys_ms = _run_single_invocation(
                [str(preview_bin), "--max-bytes", str(cap)], payload
            )
            if code != 0 or stderr:
                raise RuntimeError(f"single_shot failed (exit={code}): {stderr!r}")
            frames_sent += 1
            if rss is not None:
                max_rss = rss if max_rss is None else max(max_rss, rss)
            if user_ms is not None and sys_ms is not None:
                have_cpu = True
                total_user_ms += user_ms
                total_sys_ms += sys_ms
            if verify_reports:
                _, orig_len, trunc = parse_preview_report(stdout)
                if orig_len != len(payload) or trunc != (len(payload) > cap):
                    raise RuntimeError("single_shot report metadata mismatch")
                reports.append(stdout)
            if policy == "size_bound_budget" and len(payload) > cap:
                code2, stdout2, stderr2, rss2, user_ms2, sys_ms2 = _run_single_invocation(
                    [str(preview_bin), "--max-bytes", str(len(payload))], payload
                )
                if code2 != 0 or stderr2:
                    raise RuntimeError(f"single_shot full render failed (exit={code2}): {stderr2!r}")
                frames_sent += 1
                if rss2 is not None:
                    max_rss = rss2 if max_rss is None else max(max_rss, rss2)
                if user_ms2 is not None and sys_ms2 is not None:
                    have_cpu = True
                    total_user_ms += user_ms2
                    total_sys_ms += sys_ms2
                if verify_reports:
                    _, orig_len2, trunc2 = parse_preview_report(stdout2)
                    if orig_len2 != len(payload) or trunc2:
                        raise RuntimeError("single_shot full report metadata mismatch")
                    reports.append(stdout2)
        elapsed_ns = time.perf_counter_ns() - start
        return {
            "wall_ms": elapsed_ns / 1e6,
            "frames_sent": frames_sent,
            "frames_skipped": frames_skipped,
            "wait4_max_rss_bytes": max_rss,
            "child_user_ms": total_user_ms if have_cpu else None,
            "child_sys_ms": total_sys_ms if have_cpu else None,
            "child_cpu_ms": (total_user_ms + total_sys_ms) if have_cpu else None,
            "reports": reports,
        }

    flag = "--batch-size-bound" if mode == "batch_size_bound" else "--batch"
    cmd = [str(preview_bin), flag]
    if time_wrapper is not None:
        cmd = [*time_wrapper, *cmd]

    start = time.perf_counter_ns()
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    stderr_chunks = []

    def _drain_stderr():
        try:
            stderr_chunks.append(proc.stderr.read())
        finally:
            proc.stderr.close()

    t_err = threading.Thread(target=_drain_stderr)
    t_err.start()
    try:
        def _send_and_read(payload, cap):
            nonlocal frames_sent
            proc.stdin.write(encode_batch_frame(payload, cap))
            proc.stdin.flush()
            frames_sent += 1
            header = _read_exact(proc.stdout, 4)
            if len(header) != 4:
                raise RuntimeError(f"{mode}: incomplete response header on frame {frames_sent}")
            (length,) = struct.unpack(">I", header)
            if not 0 < length <= 10 * min(len(payload), cap) + 128:
                raise RuntimeError(f"{mode}: response length {length} outside bound")
            body = _read_exact(proc.stdout, length)
            if len(body) != length:
                raise RuntimeError(f"{mode}: incomplete response body on frame {frames_sent}")
            if verify_reports:
                _, orig_len, trunc = parse_preview_report(body)
                if orig_len != len(payload) or trunc != (len(payload) > cap):
                    raise RuntimeError(f"{mode}: report metadata mismatch")
                if mode == "batch_size_bound" and cap >= len(payload) and len(body) < len(payload):
                    raise RuntimeError(f"{mode}: violated size-bound lower length guarantee")
                reports.append(body)
            return body

        for payload, cap in items:
            _send_and_read(payload, cap)
            if policy == "size_bound_budget" and len(payload) > cap:
                # In `--batch-size-bound`, the first request already validated the entire field
                # and guaranteed the full report is at least `len(payload)` bytes long.
                if mode == "batch_size_bound" and len(payload) > budget:
                    frames_skipped += 1
                else:
                    _send_and_read(payload, len(payload))

        _close_stdin_quietly(proc)
        trailing = proc.stdout.read(1)
        proc.stdout.close()
        t_err.join()
        code, rss_bytes, user_ms, sys_ms = _wait_process_with_rusage(proc)
    except BaseException:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        _close_stdin_quietly(proc)
        if proc.stdout is not None and not proc.stdout.closed:
            proc.stdout.close()
        t_err.join()
        raise
    elapsed_ns = time.perf_counter_ns() - start
    stderr_bytes = b"".join(stderr_chunks)
    if trailing:
        raise RuntimeError(f"{mode}: unexpected trailing output from worker")
    if code != 0:
        raise RuntimeError(f"{mode} failed (exit={code}): {stderr_bytes!r}")
    if time_wrapper is None and stderr_bytes:
        raise RuntimeError(f"{mode}: unexpected stderr: {stderr_bytes!r}")
    return {
        "wall_ms": elapsed_ns / 1e6,
        "frames_sent": frames_sent,
        "frames_skipped": frames_skipped,
        "wait4_max_rss_bytes": rss_bytes,
        "child_user_ms": user_ms,
        "child_sys_ms": sys_ms,
        "child_cpu_ms": (user_ms + sys_ms) if (user_ms is not None and sys_ms is not None) else None,
        "time_stderr": stderr_bytes.decode("utf-8", errors="replace") if time_wrapper else None,
        "reports": reports,
    }


def _detect_time_wrapper():
    time_bin = Path("/usr/bin/time")
    if not time_bin.is_file():
        return None
    if sys.platform == "darwin":
        return [str(time_bin), "-l"]
    if sys.platform.startswith("linux"):
        return [str(time_bin), "-v"]
    return None


def _probe_time_rss(preview_bin, workload, mode, time_wrapper):
    """Run one dedicated `/usr/bin/time` probe to record child max RSS and (on macOS) footprint."""
    if not time_wrapper:
        return {"max_rss_bytes": None, "peak_footprint_bytes": None}
    if mode == "single_shot":
        largest_payload, largest_cap = max(workload["items"], key=lambda item: len(item[0]))
        code, _, stderr, _, _, _ = _run_single_invocation(
            [*time_wrapper, str(preview_bin), "--max-bytes", str(largest_cap)],
            largest_payload,
        )
        if code != 0:
            raise RuntimeError(f"single_shot /usr/bin/time probe failed (exit={code})")
        return parse_time_stderr(stderr.decode("utf-8", errors="replace"))
    probe = _execute_cli_pass(
        preview_bin, workload, mode, verify_reports=False, time_wrapper=time_wrapper
    )
    return parse_time_stderr(probe["time_stderr"] or "")


def ab_schedule(pairs):
    """Return counterbalanced ABBABAAB pair orderings `[(first, second), ...]`."""
    if pairs < 1:
        raise ValueError("pairs must be at least 1")
    pattern = (("A", "B"), ("B", "A"), ("B", "A"), ("A", "B"))
    return [pattern[i % len(pattern)] for i in range(pairs)]


def verify_binary_equivalence(bin_a, bin_b, workloads):
    """Verify 100% byte-for-byte stdout, stderr, and exit-code parity between two binaries."""
    adversarial_single = [
        ("help", ["--help"], b"unused"),
        ("invalid_neg", ["--max-bytes", "-1"], b"pending\xff"),
        ("invalid_text", ["--max-bytes", "abc"], b"pending\xff"),
        ("unknown_flag", ["--bogus"], b"pending"),
        ("empty_cap0", ["--max-bytes", "0"], b""),
        ("leading_2b_cap1", ["--max-bytes", "1"], "é".encode("utf-8")),
        ("leading_3b_cap2", ["--max-bytes", "2"], "€".encode("utf-8")),
        ("leading_4b_cap3", ["--max-bytes", "3"], "🦀".encode("utf-8")),
        ("all_ascii_controls", ["--max-bytes", "4096"], bytes(range(128))),
        (
            "combining_and_bidi",
            ["--max-bytes", "4096"],
            "\u0301e\u0301\n\u0301\u0327\"\u0301\\\u0327\0\u0085\u200f\u202e\U0010ffff👨‍👩‍👧‍👦".encode(
                "utf-8"
            ),
        ),
        ("invalid_utf8_offset0", ["--max-bytes", "0"], b"\xffabc"),
        ("invalid_utf8_after_cap", ["--max-bytes", "2"], b"abcd\x80"),
        ("exact_1mib", ["--max-bytes", "4096"], b"a" * ONE_MIB),
        ("oversized_1mib_plus1", ["--max-bytes", "4096"], b"a" * (ONE_MIB + 1)),
    ]
    checked = 0
    for name, cli_args, stdin_bytes in adversarial_single:
        res_a = _run_single_invocation([str(bin_a), *cli_args], stdin_bytes)[:3]
        res_b = _run_single_invocation([str(bin_b), *cli_args], stdin_bytes)[:3]
        if res_a != res_b:
            raise RuntimeError(
                f"equivalence mismatch on single case {name!r}: A={res_a!r} vs B={res_b!r}"
            )
        checked += 1

    oversized_hdr = struct.pack(">II", ONE_MIB + 1, 0)
    truncated_payload = struct.pack(">II", 16, 4) + b"short"
    invalid_batch = encode_batch_frame(b"ok", 2) + encode_batch_frame(b"bad\xff", 0)
    adversarial_batch = [
        ("empty_stream", b""),
        ("truncated_hdr_3b", b"\x00\x00\x00"),
        ("truncated_payload", truncated_payload),
        ("oversized_frame", oversized_hdr),
        ("late_invalid_utf8", invalid_batch),
        (
            "multi_frame_mixed",
            encode_batch_frame(b"", 0)
            + encode_batch_frame("\u0301a\n\u0327🦀".encode("utf-8"), 64)
            + encode_batch_frame(bytes(range(128)), 128),
        ),
    ]
    for flag in ("--batch", "--batch-size-bound"):
        for name, wire in adversarial_batch:
            res_a = _run_single_invocation([str(bin_a), flag], wire)[:3]
            res_b = _run_single_invocation([str(bin_b), flag], wire)[:3]
            if res_a != res_b:
                raise RuntimeError(
                    f"equivalence mismatch on {flag} case {name!r}: A={res_a!r} vs B={res_b!r}"
                )
            checked += 1

    for workload in workloads:
        modes = ("batch", "batch_size_bound") if workload.get("stress") else ("single_shot", "batch", "batch_size_bound")
        for mode in modes:
            pass_a = _execute_cli_pass(bin_a, workload, mode, verify_reports=True)
            pass_b = _execute_cli_pass(bin_b, workload, mode, verify_reports=True)
            if (
                pass_a["reports"] != pass_b["reports"]
                or pass_a["frames_sent"] != pass_b["frames_sent"]
                or pass_a["frames_skipped"] != pass_b["frames_skipped"]
            ):
                raise RuntimeError(
                    f"equivalence mismatch on workload {workload['name']!r} mode {mode!r}"
                )
            checked += 1

    return checked


def _summarize_arm(samples, workload, time_probe):
    wall_stats = summarize_samples([s["wall_ms"] for s in samples])
    cpu_vals = [s["child_cpu_ms"] for s in samples if s["child_cpu_ms"] is not None]
    user_vals = [s["child_user_ms"] for s in samples if s["child_user_ms"] is not None]
    sys_vals = [s["child_sys_ms"] for s in samples if s["child_sys_ms"] is not None]
    rss_vals = [s["wait4_max_rss_bytes"] for s in samples if s["wait4_max_rss_bytes"] is not None]
    field_count = len(workload["items"])
    median_s = wall_stats["median"] / 1000.0
    return {
        "wall_ms": wall_stats,
        "wall_ms_samples": [s["wall_ms"] for s in samples],
        "fields": field_count,
        "frames_sent": samples[-1]["frames_sent"],
        "frames_skipped": samples[-1]["frames_skipped"],
        "median_us_per_field": (wall_stats["median"] * 1000.0) / field_count,
        "median_input_throughput_mib_s": (
            (workload["total_input_bytes"] / ONE_MIB) / median_s if median_s > 0 else 0.0
        ),
        "child_cpu_ms": summarize_samples(cpu_vals) if cpu_vals else None,
        "child_user_ms": summarize_samples(user_vals) if user_vals else None,
        "child_sys_ms": summarize_samples(sys_vals) if sys_vals else None,
        "wait4_max_rss_bytes": max(rss_vals) if rss_vals else None,
        "wait4_median_rss_bytes": int(summarize_samples(rss_vals)["median"]) if rss_vals else None,
        "time_cmd_max_rss_bytes": time_probe["max_rss_bytes"],
        "time_cmd_peak_footprint_bytes": time_probe["peak_footprint_bytes"],
    }


def _probe_binary_text_bytes(binary_path):
    """Best-effort query of executable code (__text / .text) size in bytes via `size`."""
    try:
        with binary_path.open("rb") as stream:
            head = stream.read(4)
        if not head or head.startswith(b"#!"):
            return None
        size_cmd = shutil.which("size")
        if not size_cmd:
            return None
        if sys.platform == "darwin":
            proc = subprocess.run(
                [size_cmd, "-m", str(binary_path)],
                capture_output=True,
                text=True,
                timeout=10,
            )
            if proc.returncode != 0:
                return None
            match = re.search(r"Section __text:\s*(\d+)\b", proc.stdout)
            return int(match.group(1)) if match else None
        proc = subprocess.run(
            [size_cmd, str(binary_path)],
            capture_output=True,
            text=True,
            timeout=10,
        )
        if proc.returncode != 0:
            return None
        lines = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
        if len(lines) >= 2:
            fields = lines[1].split()
            if fields and fields[0].isdigit():
                return int(fields[0])
    except (OSError, subprocess.SubprocessError, ValueError):
        return None
    return None


def inspect_binary(binary_path):
    """Return path, SHA-256, file byte size, and best-effort code section size."""
    raw = binary_path.read_bytes()
    return {
        "binary": str(binary_path),
        "sha256": hashlib.sha256(raw).hexdigest(),
        "binary_bytes": len(raw),
        "text_section_bytes": _probe_binary_text_bytes(binary_path),
    }


def inspect_rlib(rlib_path):
    """Inspect a Rust `.rlib` (`!<arch>\\n` archive) using Python stdlib only."""
    raw = rlib_path.read_bytes()
    if not raw.startswith(b"!<arch>\n"):
        raise ValueError(f"not an ar/.rlib archive: {rlib_path}")
    pos = 8
    total = len(raw)
    gnu_names = None
    members = []
    while pos < total:
        if pos + 60 > total:
            raise ValueError(f"truncated ar member header at offset {pos} in {rlib_path}")
        hdr = raw[pos:pos + 60]
        if hdr[58:60] != b"`\n":
            raise ValueError(f"invalid ar header terminator at offset {pos} in {rlib_path}")
        raw_name = hdr[0:16].decode("latin1").rstrip(" ")
        size = int(hdr[48:58].decode("ascii").strip())
        body_start = pos + 60
        body_end = body_start + size
        if body_end > total:
            raise ValueError(f"truncated ar member body at offset {pos} in {rlib_path}")
        body = raw[body_start:body_end]
        pos = body_end + (size & 1)

        name = raw_name
        payload_size = size
        if raw_name.startswith("#1/"):
            ext_len = int(raw_name[3:])
            if ext_len > size:
                raise ValueError(f"invalid BSD extended name length in {rlib_path}")
            name = body[:ext_len].rstrip(b"\x00").decode("utf-8", errors="replace")
            payload_size = size - ext_len
        elif raw_name == "//":
            gnu_names = body
            continue
        elif raw_name in ("/", "/SYM64/", "__.SYMDEF", "__.SYMDEF SORTED"):
            continue
        elif raw_name.startswith("/") and raw_name[1:].isdigit() and gnu_names is not None:
            off = int(raw_name[1:])
            if b"\x00" in gnu_names:
                # Windows MSVC COFF archives terminate `//` longnames with NUL bytes.
                end = gnu_names.find(b"\x00", off)
                raw_long = gnu_names[off:end] if end != -1 else gnu_names[off:]
            else:
                # GNU ar archives terminate `//` longnames with `/\n`.
                end = gnu_names.find(b"/", off)
                if end != -1:
                    raw_long = gnu_names[off:end]
                else:
                    lines = gnu_names[off:].splitlines()
                    raw_long = lines[0] if lines else b""
            name = raw_long.decode("utf-8", errors="replace").rstrip("/")
        else:
            name = raw_name.rstrip("/")

        if name in ("__.SYMDEF", "__.SYMDEF SORTED", ""):
            continue
        members.append((name, payload_size))

    obj_members = [(n, sz) for n, sz in members if n.endswith((".o", ".obj"))]
    rmeta_bytes = sum(sz for n, sz in members if n.endswith(".rmeta"))
    return {
        "path": str(rlib_path),
        "sha256": hashlib.sha256(raw).hexdigest(),
        "rlib_bytes": total,
        "member_count": len(members),
        "cgu_object_count": len(obj_members),
        "cgu_object_bytes": sum(sz for _, sz in obj_members),
        "rmeta_bytes": rmeta_bytes,
    }


def load_compile_telemetry(path):
    """Load pre-measured compile metrics or a `dev/benchmark_platform.py` `summary.json`."""
    data = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(data, dict) and isinstance(data.get("results"), list) and "planned_cycles" in data:
        extracted = {"source": str(path), "kind": "benchmark_platform_summary"}
        for cache in ("cold", "warm"):
            rows = [r for r in data["results"] if r.get("cache") == cache and r.get("verified_repair")]
            if not rows:
                continue
            for key, label in (
                ("first_error_ns", f"platform_{cache}_first_error_ms"),
                ("verified_workflow_wall_ns", f"platform_{cache}_workflow_ms"),
                ("failure_wall_ns", f"platform_{cache}_failure_wall_ms"),
                ("repair_build_wall_ns", f"platform_{cache}_repair_build_ms"),
            ):
                vals = [float(r[key]) / 1e6 for r in rows if r.get(key) is not None]
                if vals:
                    extracted[label] = summarize_samples(vals)["median"]
        return extracted
    if not isinstance(data, dict):
        raise ValueError(f"compile telemetry JSON must be an object: {path}")
    return {"source": str(path), **data}


def _find_strfence_rlib(target_dir, profile):
    prof_dir = target_dir / profile
    direct = prof_dir / "libstrfence.rlib"
    if direct.is_file():
        return direct
    deps_dir = prof_dir / "deps"
    if deps_dir.is_dir():
        candidates = sorted(deps_dir.glob("libstrfence-*.rlib"))
        if candidates:
            return candidates[-1]
    raise RuntimeError(f"built libstrfence rlib not found under {prof_dir}")


def _stage_rust_sources(repo, dest, *, include_examples):
    """Stage minimal crate sources into `dest` so Cargo never writes Cargo.lock into `repo`."""
    if not (repo / "Cargo.toml").is_file():
        return repo
    dest.mkdir(parents=True, exist_ok=True)
    for rel in ("Cargo.toml", "Cargo.lock", "README.md", "build.rs", ".cargo/config.toml"):
        src_path = repo / rel
        if src_path.is_file():
            target = dest / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src_path, target)
    dirs = ["src"]
    if include_examples:
        dirs.append("examples")
    for dirname in dirs:
        src_dir = repo / dirname
        if src_dir.is_dir():
            for src_path in sorted(p for p in src_dir.rglob("*") if p.is_file()):
                target = dest / src_path.relative_to(repo)
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(src_path, target)
    return dest


def _compile_lib_once(repo_path, profile, *, jobs, offline):
    cargo = discover_cargo()
    with tempfile.TemporaryDirectory(prefix="strfence-compile-bench-") as tmp:
        tmp_root = Path(tmp).resolve()
        target_dir = tmp_root / "target"
        build_root = _stage_rust_sources(repo_path, tmp_root / "src", include_examples=False)
        env = _cargo_child_env(cargo)
        env["CARGO_BUILD_BUILD_DIR"] = str(target_dir)
        if offline:
            env["CARGO_NET_OFFLINE"] = "true"
        cmd = [
            cargo,
            "build",
            "--lib",
            "--manifest-path",
            str(build_root / "Cargo.toml"),
            "--target-dir",
            str(target_dir),
            "--jobs",
            str(jobs),
        ]
        if offline:
            cmd.append("--offline")
        if profile == "release":
            cmd.append("--release")
        start = time.perf_counter_ns()
        proc = subprocess.run(cmd, cwd=build_root, env=env, capture_output=True, text=True)
        elapsed_ms = (time.perf_counter_ns() - start) / 1e6
        if proc.returncode != 0:
            raise RuntimeError(
                f"cargo build --lib ({profile}, {repo_path}) failed (exit={proc.returncode}):\n{proc.stderr}"
            )
        rlib_info = inspect_rlib(_find_strfence_rlib(target_dir, profile))
        return elapsed_ms, rlib_info


def measure_cold_lib_compile_ab(repo_a, repo_b, *, pairs, jobs, offline):
    """Run counterbalanced cold `cargo build --lib` timing + `.rlib` inspection for debug and release."""
    if pairs < 1 or jobs < 1:
        raise ValueError("--compile-pairs and --compile-jobs must be positive")
    schedule = ab_schedule(pairs)
    profiles = {}
    for profile in ("debug", "release"):
        times_a = []
        times_b = []
        rlib_a = None
        rlib_b = None
        for first, second in schedule:
            pair_vals = {}
            for arm in (first, second):
                repo_path = repo_a if arm == "A" else repo_b
                elapsed_ms, rlib_info = _compile_lib_once(
                    repo_path, profile, jobs=jobs, offline=offline
                )
                pair_vals[arm] = elapsed_ms
                if arm == "A":
                    rlib_a = rlib_info
                else:
                    rlib_b = rlib_info
            times_a.append(pair_vals["A"])
            times_b.append(pair_vals["B"])
        stats_a = summarize_samples(times_a)
        stats_b = summarize_samples(times_b)
        deltas = [b - a for a, b in zip(times_a, times_b)]
        a_med = stats_a["median"]
        b_med = stats_b["median"]
        profiles[profile] = {
            "pairs": pairs,
            "schedule": [list(p) for p in schedule],
            "A_compile_ms": stats_a,
            "B_compile_ms": stats_b,
            "A_samples_ms": times_a,
            "B_samples_ms": times_b,
            "paired_deltas_ms": deltas,
            "paired_delta_ms": summarize_samples(deltas),
            "median_pct_change": ((b_med - a_med) / a_med * 100.0) if a_med > 0 else 0.0,
            "pairs_b_faster": sum(1 for d in deltas if d < 0.0),
            "A_rlib": rlib_a,
            "B_rlib": rlib_b,
        }
    return {"jobs": jobs, "profiles": profiles}


def _pct_delta(a_val, b_val):
    if a_val is None or b_val is None or a_val == 0:
        return None
    return ((b_val - a_val) / a_val) * 100.0


def build_compile_and_size_summary(
    arm_a_info,
    arm_b_info,
    *,
    rlib_a_path=None,
    rlib_b_path=None,
    telemetry_a_path=None,
    telemetry_b_path=None,
    live_compile=None,
):
    """Assemble code-size and optional compile-time Pareto comparison rows."""
    summary = {
        "binary_bytes": {
            "A": arm_a_info["binary_bytes"],
            "B": arm_b_info["binary_bytes"],
            "delta_bytes": arm_b_info["binary_bytes"] - arm_a_info["binary_bytes"],
            "pct_change": _pct_delta(arm_a_info["binary_bytes"], arm_b_info["binary_bytes"]),
        },
        "text_section_bytes": None,
        "rlib": None,
        "telemetry": None,
        "live_compile": live_compile,
    }
    if (
        arm_a_info.get("text_section_bytes") is not None
        and arm_b_info.get("text_section_bytes") is not None
    ):
        a_txt = arm_a_info["text_section_bytes"]
        b_txt = arm_b_info["text_section_bytes"]
        summary["text_section_bytes"] = {
            "A": a_txt,
            "B": b_txt,
            "delta_bytes": b_txt - a_txt,
            "pct_change": _pct_delta(a_txt, b_txt),
        }
    if rlib_a_path is not None and rlib_b_path is not None:
        info_a = inspect_rlib(rlib_a_path.resolve())
        info_b = inspect_rlib(rlib_b_path.resolve())
        summary["rlib"] = {
            "A": info_a,
            "B": info_b,
            "delta_rlib_bytes": info_b["rlib_bytes"] - info_a["rlib_bytes"],
            "pct_rlib_change": _pct_delta(info_a["rlib_bytes"], info_b["rlib_bytes"]),
            "delta_cgu_object_count": info_b["cgu_object_count"] - info_a["cgu_object_count"],
            "delta_cgu_object_bytes": info_b["cgu_object_bytes"] - info_a["cgu_object_bytes"],
            "delta_rmeta_bytes": info_b["rmeta_bytes"] - info_a["rmeta_bytes"],
        }
    if telemetry_a_path is not None and telemetry_b_path is not None:
        tel_a = load_compile_telemetry(telemetry_a_path.resolve())
        tel_b = load_compile_telemetry(telemetry_b_path.resolve())
        metrics = {}
        for key in sorted(set(tel_a) & set(tel_b)):
            if isinstance(tel_a[key], (int, float)) and isinstance(tel_b[key], (int, float)):
                if isinstance(tel_a[key], bool) or isinstance(tel_b[key], bool):
                    continue
                a_v = float(tel_a[key])
                b_v = float(tel_b[key])
                metrics[key] = {
                    "A": a_v,
                    "B": b_v,
                    "delta": b_v - a_v,
                    "pct_change": _pct_delta(a_v, b_v),
                }
        summary["telemetry"] = {"A": tel_a, "B": tel_b, "metrics": metrics}
    return summary


def render_compile_and_size_markdown(compile_and_size, label_a, label_b):
    """Render compile-time and binary/rlib size comparison Markdown rows."""
    if not compile_and_size:
        return []
    rows = []
    bin_info = compile_and_size.get("binary_bytes")
    if bin_info:
        pct = f"{bin_info['pct_change']:+.2f}%" if bin_info["pct_change"] is not None else "n/a"
        rows.append(
            f"| `binary_bytes` | {bin_info['A']} B | {bin_info['B']} B | "
            f"{bin_info['delta_bytes']:+d} B ({pct}) |"
        )
    txt_info = compile_and_size.get("text_section_bytes")
    if txt_info:
        pct = f"{txt_info['pct_change']:+.2f}%" if txt_info["pct_change"] is not None else "n/a"
        rows.append(
            f"| `text_section_bytes` | {txt_info['A']} B | {txt_info['B']} B | "
            f"{txt_info['delta_bytes']:+d} B ({pct}) |"
        )
    rlib = compile_and_size.get("rlib")
    if rlib:
        pct = f"{rlib['pct_rlib_change']:+.2f}%" if rlib["pct_rlib_change"] is not None else "n/a"
        rows.append(
            f"| `rlib_bytes` | {rlib['A']['rlib_bytes']} B | {rlib['B']['rlib_bytes']} B | "
            f"{rlib['delta_rlib_bytes']:+d} B ({pct}) |"
        )
        rows.append(
            f"| `rlib_cgu_objects` | {rlib['A']['cgu_object_count']} ({rlib['A']['cgu_object_bytes']} B) | "
            f"{rlib['B']['cgu_object_count']} ({rlib['B']['cgu_object_bytes']} B) | "
            f"{rlib['delta_cgu_object_count']:+d} objs ({rlib['delta_cgu_object_bytes']:+d} B) |"
        )
        rows.append(
            f"| `rlib_rmeta_bytes` | {rlib['A']['rmeta_bytes']} B | {rlib['B']['rmeta_bytes']} B | "
            f"{rlib['delta_rmeta_bytes']:+d} B |"
        )
    live = compile_and_size.get("live_compile")
    if live:
        for prof, pdata in live.get("profiles", {}).items():
            a_ms = pdata["A_compile_ms"]["median"]
            b_ms = pdata["B_compile_ms"]["median"]
            d_ms = pdata["paired_delta_ms"]["median"]
            pct = pdata["median_pct_change"]
            rows.append(
                f"| `cold_{prof}_lib_compile_ms` (jobs={live['jobs']}, {pdata['pairs_b_faster']}/{pdata['pairs']} B<A) "
                f"| {a_ms:.2f} ms | {b_ms:.2f} ms | {d_ms:+.2f} ms ({pct:+.1f}%) |"
            )
            ra = pdata["A_rlib"]
            rb = pdata["B_rlib"]
            d_b = rb["rlib_bytes"] - ra["rlib_bytes"]
            r_pct = _pct_delta(ra["rlib_bytes"], rb["rlib_bytes"])
            r_pct_s = f"{r_pct:+.1f}%" if r_pct is not None else "n/a"
            rows.append(
                f"| `{prof}_rlib_bytes` (CGUs {ra['cgu_object_count']}->{rb['cgu_object_count']}) "
                f"| {ra['rlib_bytes']} B | {rb['rlib_bytes']} B | {d_b:+d} B ({r_pct_s}) |"
            )
    tel = compile_and_size.get("telemetry")
    if tel:
        for key, m in tel.get("metrics", {}).items():
            pct = f"{m['pct_change']:+.2f}%" if m["pct_change"] is not None else "n/a"
            unit = " ms" if key.endswith("_ms") else (" B" if key.endswith("_bytes") else "")
            rows.append(
                f"| `{key}` | {m['A']:.2f}{unit} | {m['B']:.2f}{unit} | "
                f"{m['delta']:+.2f}{unit} ({pct}) |"
            )
    if not rows:
        return []
    return [
        "## Compile-Time & Code-Size Telemetry",
        "",
        f"| Metric | Arm A (`{label_a}`) | Arm B (`{label_b}`) | Delta (B - A) |",
        "| --- | ---: | ---: | ---: |",
        *rows,
        "",
    ]


def render_ab_markdown(report):
    """Render a counterbalanced A/B comparison Markdown summary table."""
    label_a = report["arms"]["A"]["label"]
    label_b = report["arms"]["B"]["label"]
    lines = [
        "# Strfence `diagnostic_preview` Counterbalanced A/B Comparison",
        "",
        f"- **Timestamp (UTC)**: `{report['timestamp_utc']}`",
        f"- **Host**: `{report['host'].get('system')}` `{report['host'].get('machine')}` "
        f"({report['host'].get('cpu_count')} CPUs, OS `{report['host'].get('os_version')}`)",
        f"- **Arm A (`{label_a}`)**: `{report['arms']['A']['binary']}` "
        f"(SHA-256 `{report['arms']['A']['sha256'][:16]}...`, `{report['arms']['A'].get('binary_bytes', 'n/a')}` B)",
        f"- **Arm B (`{label_b}`)**: `{report['arms']['B']['binary']}` "
        f"(SHA-256 `{report['arms']['B']['sha256'][:16]}...`, `{report['arms']['B'].get('binary_bytes', 'n/a')}` B)",
        f"- **Design**: `{report['config']['ab_pairs']}` interleaved pairs (`{''.join(a + b for a, b in report['schedule'])}`), "
        f"byte-for-byte equivalence checks passed: `{report['equivalence_checks_passed']}`",
        "",
    ]
    lines.extend(render_compile_and_size_markdown(report.get("compile_and_size"), label_a, label_b))
    lines.extend([
        "| Workload | Mode | Fields | A Wall (ms) | B Wall (ms) | Delta (B-A) | Speedup (A/B) | Pairs B<A | A MiB/s | B MiB/s | A CPU (ms) | B CPU (ms) | A RSS / FP | B RSS / FP |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: | ---: | ---: | --- | --- |",
    ])
    for row in report["comparisons"]:
        a = row["A"]
        b = row["B"]
        delta = row["paired_wall_delta_ms"]["median"]
        pct = row["median_wall_pct_change"]
        speedup = row["speedup_a_over_b"]
        a_cpu = f"{a['child_cpu_ms']['median']:.2f}" if a["child_cpu_ms"] else "n/a"
        b_cpu = f"{b['child_cpu_ms']['median']:.2f}" if b["child_cpu_ms"] else "n/a"
        a_mem = f"{_fmt_rss_kib(a['wait4_max_rss_bytes'])} / {_fmt_rss_kib(a['time_cmd_peak_footprint_bytes'])}"
        b_mem = f"{_fmt_rss_kib(b['wait4_max_rss_bytes'])} / {_fmt_rss_kib(b['time_cmd_peak_footprint_bytes'])}"
        lines.append(
            f"| `{row['workload']}` | `{row['mode']}` | {row['fields']} | "
            f"{a['wall_ms']['median']:.2f} | {b['wall_ms']['median']:.2f} | "
            f"{delta:+.2f} ms ({pct:+.1f}%) | {speedup:.2f}x | "
            f"{row['pairs_b_faster']}/{row['pairs']} | "
            f"{a['median_input_throughput_mib_s']:.1f} | {b['median_input_throughput_mib_s']:.1f} | "
            f"{a_cpu} | {b_cpu} | {a_mem} | {b_mem} |"
        )
    lines.append("")
    return "\n".join(lines)


def run_ab_comparison(args):
    if args.ab_pairs < 1 or args.cli_fields < 1:
        raise ValueError("--ab-pairs and --cli-fields must be positive")
    if args.stress_fields is not None and args.stress_fields < 1:
        raise ValueError("--stress-fields must be positive")

    bin_a = args.compare_preview_a.resolve()
    bin_b = args.compare_preview_b.resolve()
    for binary in (bin_a, bin_b):
        if not binary.is_file():
            raise RuntimeError(f"comparison binary missing: {binary}")

    repo = args.repo.resolve()
    output_dir = args.output.resolve()
    output_dir.mkdir(parents=True, exist_ok=False)

    workloads = build_cli_workloads(args.cli_fields, stress_fields=args.stress_fields)
    equiv_checks = verify_binary_equivalence(bin_a, bin_b, workloads)
    schedule = ab_schedule(args.ab_pairs)
    time_wrapper = None if args.no_time_probe else _detect_time_wrapper()
    requested_modes = tuple(m.strip() for m in args.compare_modes.split(",") if m.strip())

    comparisons = []
    for workload in workloads:
        modes = [
            m for m in requested_modes
            if not (workload.get("stress") and m == "single_shot")
        ]
        for mode in modes:
            # One warmup pass per arm immediately prior to paired timing.
            _execute_cli_pass(bin_a, workload, mode, verify_reports=False)
            _execute_cli_pass(bin_b, workload, mode, verify_reports=False)

            samples_a = []
            samples_b = []
            paired_deltas = []
            for first, second in schedule:
                pair_res = {}
                for arm in (first, second):
                    binary = bin_a if arm == "A" else bin_b
                    pair_res[arm] = _execute_cli_pass(binary, workload, mode, verify_reports=False)
                samples_a.append(pair_res["A"])
                samples_b.append(pair_res["B"])
                paired_deltas.append(pair_res["B"]["wall_ms"] - pair_res["A"]["wall_ms"])

            probe_a = _probe_time_rss(bin_a, workload, mode, time_wrapper)
            probe_b = _probe_time_rss(bin_b, workload, mode, time_wrapper)
            arm_a = _summarize_arm(samples_a, workload, probe_a)
            arm_b = _summarize_arm(samples_b, workload, probe_b)
            a_med = arm_a["wall_ms"]["median"]
            b_med = arm_b["wall_ms"]["median"]
            comparisons.append({
                "workload": workload["name"],
                "description": workload["description"],
                "policy": workload["policy"],
                "mode": mode,
                "fields": len(workload["items"]),
                "total_input_bytes": workload["total_input_bytes"],
                "payloads_sha256": workload["payloads_sha256"],
                "pairs": args.ab_pairs,
                "pairs_b_faster": sum(1 for d in paired_deltas if d < 0.0),
                "paired_wall_deltas_ms": paired_deltas,
                "paired_wall_delta_ms": summarize_samples(paired_deltas),
                "median_wall_pct_change": ((b_med - a_med) / a_med * 100.0) if a_med > 0 else 0.0,
                "speedup_a_over_b": (a_med / b_med) if b_med > 0 else 0.0,
                "A": arm_a,
                "B": arm_b,
            })

    arm_a_info = {"label": args.label_a, **inspect_binary(bin_a)}
    arm_b_info = {"label": args.label_b, **inspect_binary(bin_b)}
    live_compile = None
    if args.measure_compile_repo_a is not None and args.measure_compile_repo_b is not None:
        live_compile = measure_cold_lib_compile_ab(
            args.measure_compile_repo_a.resolve(),
            args.measure_compile_repo_b.resolve(),
            pairs=args.compile_pairs,
            jobs=args.compile_jobs,
            offline=not args.no_offline,
        )
    compile_and_size = build_compile_and_size_summary(
        arm_a_info,
        arm_b_info,
        rlib_a_path=args.rlib_a,
        rlib_b_path=args.rlib_b,
        telemetry_a_path=args.compile_telemetry_a,
        telemetry_b_path=args.compile_telemetry_b,
        live_compile=live_compile,
    )

    report = {
        "schema_version": SCHEMA_VERSION,
        "kind": "diagnostic_preview_ab_comparison",
        "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": collect_environment(repo),
        "config": {
            "cli_fields": args.cli_fields,
            "stress_fields": args.stress_fields,
            "ab_pairs": args.ab_pairs,
            "compare_modes": list(requested_modes),
            "time_probe": not args.no_time_probe,
        },
        "schedule": [list(pair) for pair in schedule],
        "equivalence_checks_passed": equiv_checks,
        "arms": {
            "A": arm_a_info,
            "B": arm_b_info,
        },
        "compile_and_size": compile_and_size,
        "comparisons": comparisons,
    }

    results_path = output_dir / "ab_comparison.json"
    summary_path = output_dir / "ab_summary.md"
    results_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    summary_path.write_text(render_ab_markdown(report), encoding="utf-8")
    return report, results_path, summary_path


def _run_clamp_bench_json(bench_bin, *, samples, sample_ms, clamp_filter=None):
    """Execute one `strfence_bench --json` pass and strictly validate zero allocations."""
    cmd = [
        str(bench_bin),
        "--json",
        "--samples",
        str(samples),
        "--sample-ms",
        str(sample_ms),
    ]
    if clamp_filter:
        cmd.extend(["--filter", clamp_filter])
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(
            f"strfence_bench ({bench_bin}) failed (exit={proc.returncode}): {proc.stderr}"
        )
    parsed = validate_clamp_results(json.loads(proc.stdout))
    return proc.stdout, parsed


def verify_clamp_equivalence(parsed_a, parsed_b):
    """Verify two `strfence_bench --json` payloads match across every case's contract metadata."""
    cases_a = parsed_a["cases"]
    cases_b = parsed_b["cases"]
    if len(cases_a) != len(cases_b):
        raise RuntimeError(
            f"clamp equivalence mismatch: case count A={len(cases_a)} vs B={len(cases_b)}"
        )
    checked_fields = (
        "name",
        "encoding",
        "input_bytes",
        "cap_mode",
        "max_bytes",
        "expect_error",
        "invalid_position",
        "invalid_kind",
        "error_valid_up_to",
        "error_len",
        "retained_bytes",
        "backed_off_bytes",
        "was_truncated",
    )
    for case_a, case_b in zip(cases_a, cases_b):
        for field in checked_fields:
            if case_a.get(field) != case_b.get(field):
                raise RuntimeError(
                    f"clamp equivalence mismatch on case {case_a.get('name')!r} field {field!r}: "
                    f"A={case_a.get(field)!r} vs B={case_b.get(field)!r}"
                )
    return len(cases_a)


def _geomean(values):
    if not values:
        return None
    if any(v <= 0.0 for v in values):
        return None
    return math.exp(sum(math.log(v) for v in values) / len(values))


def summarize_clamp_groups(comparisons):
    """Compute geometric-mean speedups across key `clamp_utf8` benchmark slices."""
    is_valid = lambda c: not c.get("expect_error", False)
    is_invalid = lambda c: bool(c.get("expect_error", False))
    group_predicates = (
        ("all_cases", lambda c: True),
        ("valid_all", is_valid),
        ("ascii_all", lambda c: is_valid(c) and c["encoding"] == "ascii"),
        (
            "ascii_clamped",
            lambda c: is_valid(c)
            and c["encoding"] == "ascii"
            and c["cap_mode"] in ("early", "zero"),
        ),
        (
            "ascii_full",
            lambda c: is_valid(c) and c["encoding"] == "ascii" and c["cap_mode"] == "full",
        ),
        (
            "non_ascii_clamped",
            lambda c: is_valid(c)
            and c["encoding"] != "ascii"
            and c["cap_mode"] in ("early", "zero"),
        ),
        (
            "non_ascii_full",
            lambda c: is_valid(c) and c["encoding"] != "ascii" and c["cap_mode"] == "full",
        ),
        (
            "rustc_diag_clamped",
            lambda c: is_valid(c)
            and c["encoding"] == "utf8_rustc_diag"
            and c["cap_mode"] in ("early", "zero"),
        ),
        (
            "rustc_diag_full",
            lambda c: is_valid(c)
            and c["encoding"] == "utf8_rustc_diag"
            and c["cap_mode"] == "full",
        ),
        ("short_256b", lambda c: is_valid(c) and c["input_bytes"] == 256),
        ("invalid_all", is_invalid),
        ("invalid_early", lambda c: is_invalid(c) and c.get("invalid_position") == "early"),
        ("invalid_mid", lambda c: is_invalid(c) and c.get("invalid_position") == "mid"),
        ("invalid_late", lambda c: is_invalid(c) and c.get("invalid_position") == "late"),
        (
            "invalid_split_boundary",
            lambda c: is_invalid(c) and c.get("invalid_position") == "split_boundary",
        ),
    )
    summaries = []
    for name, pred in group_predicates:
        matched = [c for c in comparisons if pred(c)]
        if not matched:
            continue
        speedups = [c["speedup_a_over_b"] for c in matched if c["speedup_a_over_b"] > 0.0]
        summaries.append({
            "group": name,
            "cases": len(matched),
            "geomean_speedup_a_over_b": _geomean(speedups),
            "min_speedup_a_over_b": min(speedups) if speedups else None,
            "max_speedup_a_over_b": max(speedups) if speedups else None,
            "cases_b_faster": sum(1 for c in matched if c["speedup_a_over_b"] > 1.0),
            "cases_resolved_faster": sum(1 for c in matched if c["resolved_direction"] == "faster"),
            "cases_resolved_slower": sum(1 for c in matched if c["resolved_direction"] == "slower"),
        })
    return summaries


def render_clamp_ab_markdown(report):
    """Render a counterbalanced `strfence::clamp_utf8` A/B Markdown summary report."""
    label_a = report["arms"]["A"]["label"]
    label_b = report["arms"]["B"]["label"]
    lines = [
        "# Strfence `clamp_utf8` Counterbalanced A/B Comparison",
        "",
        f"- **Timestamp (UTC)**: `{report['timestamp_utc']}`",
        f"- **Host**: `{report['host'].get('system')}` `{report['host'].get('machine')}` "
        f"({report['host'].get('cpu_count')} CPUs, OS `{report['host'].get('os_version')}`)",
        f"- **Arm A (`{label_a}`)**: `{report['arms']['A']['binary']}` "
        f"(SHA-256 `{report['arms']['A']['sha256'][:16]}...`, `{report['arms']['A'].get('binary_bytes', 'n/a')}` B)",
        f"- **Arm B (`{label_b}`)**: `{report['arms']['B']['binary']}` "
        f"(SHA-256 `{report['arms']['B']['sha256'][:16]}...`, `{report['arms']['B'].get('binary_bytes', 'n/a')}` B)",
        f"- **Design**: `{report['config']['ab_pairs']}` interleaved pairs "
        f"(`{''.join(a + b for a, b in report['schedule'])}`), "
        f"`clamp_samples={report['config']['clamp_samples']}`, "
        f"`clamp_sample_ms={report['config']['clamp_sample_ms']}`, "
        f"equivalence-checked cases: `{report['equivalence_checks_passed']}`, "
        f"total heap allocations (A/B): `0 / 0`",
        "",
    ]
    lines.extend(render_compile_and_size_markdown(report.get("compile_and_size"), label_a, label_b))
    lines.extend([
        "## Group Summary (Speedup = A / B; > 1.00x means B is faster)",
        "",
        "| Group | Cases | GeoMean Speedup | Min Speedup | Max Speedup | Cases B Faster | Resolved Faster / Slower |",
        "| --- | ---: | ---: | ---: | ---: | :---: | :---: |",
    ])
    for grp in report["group_summary"]:
        geo = f"{grp['geomean_speedup_a_over_b']:.2f}x" if grp["geomean_speedup_a_over_b"] else "n/a"
        lo = f"{grp['min_speedup_a_over_b']:.2f}x" if grp["min_speedup_a_over_b"] else "n/a"
        hi = f"{grp['max_speedup_a_over_b']:.2f}x" if grp["max_speedup_a_over_b"] else "n/a"
        lines.append(
            f"| `{grp['group']}` | {grp['cases']} | {geo} | {lo} | {hi} | "
            f"{grp['cases_b_faster']}/{grp['cases']} | "
            f"{grp['cases_resolved_faster']} / {grp['cases_resolved_slower']} |"
        )

    lines.extend([
        "",
        "## Per-Case Counterbalanced A/B Results",
        "",
        "| Case | Encoding | Input B | Cap | A Med ns | B Med ns | Delta % | Speedup (A/B) | Pairs B<A | Dir | A GiB/s | B GiB/s | Allocs A/B |",
        "| --- | --- | ---: | --- | ---: | ---: | ---: | ---: | :---: | --- | ---: | ---: | :---: |",
    ])
    for row in report["comparisons"]:
        a = row["A"]
        b = row["B"]
        a_mib = a.get("median_throughput_mib_s")
        b_mib = b.get("median_throughput_mib_s")
        a_gib_s = f"{a_mib / 1024.0:.2f}" if a_mib is not None else "n/a"
        b_gib_s = f"{b_mib / 1024.0:.2f}" if b_mib is not None else "n/a"
        lines.append(
            f"| `{row['name']}` | `{row['encoding']}` | {row['input_bytes']} | `{row['cap_mode']}` | "
            f"{a['median_ns']['median']:.1f} | {b['median_ns']['median']:.1f} | "
            f"{row['median_ns_pct_change']:+.1f}% | {row['speedup_a_over_b']:.2f}x | "
            f"{row['pairs_b_faster']}/{row['pairs']} | `{row['resolved_direction']}` | "
            f"{a_gib_s} | {b_gib_s} | {a['total_alloc_calls']}/{b['total_alloc_calls']} |"
        )
    lines.append("")
    return "\n".join(lines)


def run_clamp_ab_comparison(args):
    """Run counterbalanced `ABBABAAB` A/B microbenchmarks for two `strfence_bench` binaries."""
    if args.ab_pairs < 1 or args.clamp_samples < 1 or args.clamp_sample_ms < 1:
        raise ValueError("--ab-pairs, --clamp-samples, and --clamp-sample-ms must be positive")

    bin_a = args.compare_bench_a.resolve()
    bin_b = args.compare_bench_b.resolve()
    for binary in (bin_a, bin_b):
        if not binary.is_file():
            raise RuntimeError(f"comparison binary missing: {binary}")

    repo = args.repo.resolve()
    output_dir = args.output.resolve()
    output_dir.mkdir(parents=True, exist_ok=False)
    raw_dir = output_dir / "raw"
    raw_dir.mkdir()

    # Warmup + initial contract/zero-alloc equivalence gate.
    warm_ms = max(1, min(5, args.clamp_sample_ms))
    _, warm_a = _run_clamp_bench_json(
        bin_a, samples=1, sample_ms=warm_ms, clamp_filter=args.clamp_filter
    )
    _, warm_b = _run_clamp_bench_json(
        bin_b, samples=1, sample_ms=warm_ms, clamp_filter=args.clamp_filter
    )
    equiv_checks = verify_clamp_equivalence(warm_a, warm_b)

    schedule = ab_schedule(args.ab_pairs)
    case_meta = [
        {
            "name": c["name"],
            "encoding": c["encoding"],
            "input_bytes": c["input_bytes"],
            "cap_mode": c["cap_mode"],
            "max_bytes": c["max_bytes"],
            "expect_error": bool(c.get("expect_error", False)),
            "invalid_position": c.get("invalid_position"),
            "invalid_kind": c.get("invalid_kind"),
            "error_valid_up_to": c.get("error_valid_up_to"),
            "error_len": c.get("error_len"),
            "retained_bytes": c["retained_bytes"],
            "backed_off_bytes": c["backed_off_bytes"],
            "was_truncated": c["was_truncated"],
        }
        for c in warm_a["cases"]
    ]
    per_case_a = {c["name"]: [] for c in case_meta}
    per_case_b = {c["name"]: [] for c in case_meta}

    for pair_idx, (first, second) in enumerate(schedule, start=1):
        pair_parsed = {}
        for arm in (first, second):
            binary = bin_a if arm == "A" else bin_b
            raw_text, parsed = _run_clamp_bench_json(
                binary,
                samples=args.clamp_samples,
                sample_ms=args.clamp_sample_ms,
                clamp_filter=args.clamp_filter,
            )
            (raw_dir / f"pair_{pair_idx:02d}_{arm}.json").write_text(raw_text, encoding="utf-8")
            pair_parsed[arm] = parsed
        verify_clamp_equivalence(pair_parsed["A"], pair_parsed["B"])
        for c_a, c_b in zip(pair_parsed["A"]["cases"], pair_parsed["B"]["cases"]):
            per_case_a[c_a["name"]].append(c_a)
            per_case_b[c_b["name"]].append(c_b)

    comparisons = []
    for meta in case_meta:
        name = meta["name"]
        runs_a = per_case_a[name]
        runs_b = per_case_b[name]
        a_meds = [float(r["median_ns"]) for r in runs_a]
        b_meds = [float(r["median_ns"]) for r in runs_b]
        a_pooled = [float(v) for r in runs_a for v in r.get("samples_ns_per_op", [r["median_ns"]])]
        b_pooled = [float(v) for r in runs_b for v in r.get("samples_ns_per_op", [r["median_ns"]])]
        a_stats = summarize_samples(a_meds)
        b_stats = summarize_samples(b_meds)
        paired_deltas = [b_val - a_val for a_val, b_val in zip(a_meds, b_meds)]
        a_med = a_stats["median"]
        b_med = b_stats["median"]
        a_full_range = a_stats["max"] - a_stats["min"]
        pairs_b_faster = sum(1 for d in paired_deltas if d < 0.0)
        pairs_b_slower = sum(1 for d in paired_deltas if d > 0.0)
        if pairs_b_faster == args.ab_pairs and min(-d for d in paired_deltas) > a_full_range:
            resolved_dir = "faster"
        elif pairs_b_slower == args.ab_pairs and min(d for d in paired_deltas) > a_full_range:
            resolved_dir = "slower"
        else:
            resolved_dir = "unresolved"

        size_bytes = meta["input_bytes"]
        if meta["expect_error"]:
            a_mib_s = None
            b_mib_s = None
            a_gb_s = None
            b_gb_s = None
        else:
            a_mib_s = ((size_bytes / ONE_MIB) / (a_med / 1e9)) if a_med > 0 else 0.0
            b_mib_s = ((size_bytes / ONE_MIB) / (b_med / 1e9)) if b_med > 0 else 0.0
            a_gb_s = (size_bytes / a_med) if a_med > 0 else 0.0
            b_gb_s = (size_bytes / b_med) if b_med > 0 else 0.0

        comparisons.append({
            **meta,
            "pairs": args.ab_pairs,
            "pairs_b_faster": pairs_b_faster,
            "resolved_direction": resolved_dir,
            "a_full_range_ns": a_full_range,
            "paired_deltas_ns": paired_deltas,
            "paired_delta_ns": summarize_samples(paired_deltas),
            "median_ns_pct_change": ((b_med - a_med) / a_med * 100.0) if a_med > 0 else 0.0,
            "speedup_a_over_b": (a_med / b_med) if b_med > 0 else 0.0,
            "A": {
                "median_ns": a_stats,
                "pair_medians_ns": a_meds,
                "pooled_samples_ns": summarize_samples(a_pooled),
                "median_throughput_mib_s": a_mib_s,
                "median_throughput_gb_s": a_gb_s,
                "total_alloc_calls": sum(int(r["alloc_calls"]) for r in runs_a),
                "total_alloc_bytes": sum(int(r["alloc_bytes"]) for r in runs_a),
            },
            "B": {
                "median_ns": b_stats,
                "pair_medians_ns": b_meds,
                "pooled_samples_ns": summarize_samples(b_pooled),
                "median_throughput_mib_s": b_mib_s,
                "median_throughput_gb_s": b_gb_s,
                "total_alloc_calls": sum(int(r["alloc_calls"]) for r in runs_b),
                "total_alloc_bytes": sum(int(r["alloc_bytes"]) for r in runs_b),
            },
        })

    arm_a_info = {"label": args.label_a, **inspect_binary(bin_a)}
    arm_b_info = {"label": args.label_b, **inspect_binary(bin_b)}
    live_compile = None
    if args.measure_compile_repo_a is not None and args.measure_compile_repo_b is not None:
        live_compile = measure_cold_lib_compile_ab(
            args.measure_compile_repo_a.resolve(),
            args.measure_compile_repo_b.resolve(),
            pairs=args.compile_pairs,
            jobs=args.compile_jobs,
            offline=not args.no_offline,
        )
    compile_and_size = build_compile_and_size_summary(
        arm_a_info,
        arm_b_info,
        rlib_a_path=args.rlib_a,
        rlib_b_path=args.rlib_b,
        telemetry_a_path=args.compile_telemetry_a,
        telemetry_b_path=args.compile_telemetry_b,
        live_compile=live_compile,
    )

    report = {
        "schema_version": SCHEMA_VERSION,
        "kind": "clamp_utf8_ab_comparison",
        "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": collect_environment(repo),
        "config": {
            "ab_pairs": args.ab_pairs,
            "clamp_samples": args.clamp_samples,
            "clamp_sample_ms": args.clamp_sample_ms,
            "clamp_filter": args.clamp_filter,
        },
        "schedule": [list(pair) for pair in schedule],
        "equivalence_checks_passed": equiv_checks,
        "arms": {
            "A": arm_a_info,
            "B": arm_b_info,
        },
        "compile_and_size": compile_and_size,
        "group_summary": summarize_clamp_groups(comparisons),
        "comparisons": comparisons,
    }

    results_path = output_dir / "ab_comparison.json"
    summary_path = output_dir / "ab_summary.md"
    results_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    summary_path.write_text(render_clamp_ab_markdown(report), encoding="utf-8")
    return report, results_path, summary_path


def run_cli_workload(preview_bin, workload, runs, *, probe_time=True):
    """Benchmark `single_shot`, `batch`, and `batch_size_bound` on one workload."""
    if runs < 1:
        raise ValueError("runs must be at least 1")
    time_wrapper = _detect_time_wrapper() if probe_time else None
    mode_results = {}
    reference_reports = None
    modes = ("batch", "batch_size_bound") if workload.get("stress") else ("single_shot", "batch", "batch_size_bound")

    for mode in modes:
        # Warmup + full output verification pass.
        warm = _execute_cli_pass(preview_bin, workload, mode, verify_reports=True)
        if reference_reports is None:
            reference_reports = warm["reports"]
        elif workload["policy"] == "direct":
            if warm["reports"] != reference_reports:
                raise RuntimeError(f"{workload['name']}: {mode} reports diverged from {modes[0]}")
        else:
            if mode == "batch" and warm["reports"] != reference_reports:
                raise RuntimeError(f"{workload['name']}: batch reports diverged from single_shot")

        wall_ms_samples = []
        rss_samples = []
        frames_sent = warm["frames_sent"]
        frames_skipped = warm["frames_skipped"]
        for _ in range(runs):
            sample = _execute_cli_pass(preview_bin, workload, mode, verify_reports=False)
            wall_ms_samples.append(sample["wall_ms"])
            if sample["wait4_max_rss_bytes"] is not None:
                rss_samples.append(sample["wait4_max_rss_bytes"])
            frames_sent = sample["frames_sent"]
            frames_skipped = sample["frames_skipped"]

        stats = summarize_samples(wall_ms_samples)
        field_count = len(workload["items"])
        median_s = stats["median"] / 1000.0
        us_per_field = (stats["median"] * 1000.0) / field_count
        fields_per_sec = field_count / median_s if median_s > 0 else 0.0
        throughput_mib_s = (
            (workload["total_input_bytes"] / ONE_MIB) / median_s if median_s > 0 else 0.0
        )
        time_probe = _probe_time_rss(preview_bin, workload, mode, time_wrapper)

        mode_results[mode] = {
            "wall_ms": stats,
            "wall_ms_samples": wall_ms_samples,
            "fields": field_count,
            "frames_sent": frames_sent,
            "frames_skipped": frames_skipped,
            "median_us_per_field": us_per_field,
            "median_fields_per_sec": fields_per_sec,
            "median_input_throughput_mib_s": throughput_mib_s,
            "wait4_max_rss_bytes": max(rss_samples) if rss_samples else None,
            "wait4_median_rss_bytes": (
                int(summarize_samples(rss_samples)["median"]) if rss_samples else None
            ),
            "time_cmd_max_rss_bytes": time_probe["max_rss_bytes"],
            "time_cmd_peak_footprint_bytes": time_probe["peak_footprint_bytes"],
        }

    single_median = (
        mode_results["single_shot"]["wall_ms"]["median"] if "single_shot" in mode_results else None
    )
    batch_median = mode_results["batch"]["wall_ms"]["median"]
    for mode, data in mode_results.items():
        med = data["wall_ms"]["median"]
        data["speedup_vs_single_shot"] = (
            (single_median / med) if (single_median is not None and med > 0) else None
        )
        data["speedup_vs_batch"] = (batch_median / med) if med > 0 else None

    return {
        "name": workload["name"],
        "description": workload["description"],
        "policy": workload["policy"],
        "fields": len(workload["items"]),
        "total_input_bytes": workload["total_input_bytes"],
        "payloads_sha256": workload["payloads_sha256"],
        "modes": mode_results,
    }


def validate_clamp_results(raw):
    """Validate `strfence_bench --json` output and strictly enforce zero heap allocations."""
    if not isinstance(raw, dict) or raw.get("schema_version") != 1:
        raise ValueError("unexpected strfence_bench JSON schema_version")
    if "debug_assertions" in raw and not isinstance(raw["debug_assertions"], bool):
        raise ValueError("strfence_bench debug_assertions must be a boolean")
    if "build_profile" in raw and raw["build_profile"] not in ("debug", "release"):
        raise ValueError("strfence_bench build_profile must be 'debug' or 'release'")
    if raw.get("allocator_probe_detected") is not True:
        raise ValueError("strfence_bench allocator probe did not confirm hook detection")
    if raw.get("allocator_probe_calls", 0) < 1 or raw.get("allocator_probe_bytes", 0) < 64:
        raise ValueError("strfence_bench allocator probe did not observe test allocation")
    cases = raw.get("cases")
    if not isinstance(cases, list) or not cases:
        raise ValueError("strfence_bench returned no benchmark cases")
    for case in cases:
        if case.get("alloc_calls") != 0 or case.get("alloc_bytes") != 0:
            raise ValueError(
                f"non-zero heap allocation detected in {case.get('name')}: "
                f"calls={case.get('alloc_calls')}, bytes={case.get('alloc_bytes')}"
            )
    return raw


def _discover_rust_tool(name, env=None):
    source = os.environ if env is None else env
    path_var = source.get("PATH")
    override = source.get(name.upper())
    if override:
        resolved = shutil.which(override, path=path_var)
        return os.path.abspath(resolved) if resolved else override
    resolved = shutil.which(name, path=path_var)
    if resolved:
        return os.path.abspath(resolved)
    cargo_home = source.get("CARGO_HOME")
    if cargo_home:
        resolved = shutil.which(name, path=os.path.join(cargo_home, "bin"))
        if resolved:
            return os.path.abspath(resolved)
    return None


def _cargo_child_env(cargo_exe, base_env=None):
    env = dict(os.environ if base_env is None else base_env)
    bin_dir = os.path.dirname(os.path.abspath(cargo_exe))
    if os.path.isdir(bin_dir):
        current = env.get("PATH", "")
        parts = current.split(os.pathsep) if current else []
        if not parts or os.path.normcase(os.path.abspath(parts[0])) != os.path.normcase(bin_dir):
            env["PATH"] = bin_dir + (os.pathsep + current if current else "")
    return env


def discover_cargo(env=None):
    cargo = _discover_rust_tool("cargo", env=env)
    if not cargo:
        raise RuntimeError(
            "cargo executable not found (checked CARGO, PATH, and CARGO_HOME/bin); "
            "install Rust or set CARGO/CARGO_HOME/RUSTUP_HOME"
        )
    return cargo


def build_rust_examples(repo, target_dir, profile, offline):
    """Build `strfence_bench` and `diagnostic_preview` into an external `target_dir`."""
    cargo = discover_cargo()
    env = _cargo_child_env(cargo)
    env["CARGO_BUILD_BUILD_DIR"] = str(target_dir)
    if offline:
        env["CARGO_NET_OFFLINE"] = "true"
    with tempfile.TemporaryDirectory(prefix="strfence-bench-src-") as stage_tmp:
        build_root = _stage_rust_sources(repo, Path(stage_tmp).resolve() / "src", include_examples=True)
        cmd = [
            cargo,
            "build",
            "--manifest-path",
            str(build_root / "Cargo.toml"),
            "--target-dir",
            str(target_dir),
            "--example",
            "strfence_bench",
            "--example",
            "diagnostic_preview",
            "--message-format=json-render-diagnostics",
        ]
        if offline:
            cmd.append("--offline")
        if profile == "release":
            cmd.append("--release")
        result = subprocess.run(cmd, cwd=build_root, env=env, capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"cargo build failed (exit={result.returncode}):\n{result.stderr}")

    executables = {}
    for line in result.stdout.splitlines():
        if not line.startswith("{"):
            continue
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("reason") != "compiler-artifact":
            continue
        target = event.get("target") or {}
        name = target.get("name")
        if name in ("strfence_bench", "diagnostic_preview") and target.get("kind") == ["example"]:
            exe = event.get("executable")
            if exe:
                executables[name] = Path(exe)

    suffix = ".exe" if os.name == "nt" else ""
    examples_dir = target_dir / profile / "examples"
    bench_bin = executables.get("strfence_bench", examples_dir / f"strfence_bench{suffix}")
    preview_bin = executables.get("diagnostic_preview", examples_dir / f"diagnostic_preview{suffix}")
    for binary in (bench_bin, preview_bin):
        if not binary.is_file():
            raise RuntimeError(f"expected built binary missing: {binary}")
    return bench_bin, preview_bin


def collect_environment(repo):
    info = {
        "system": platform.system(),
        "platform": sys.platform,
        "machine": platform.machine(),
        "release": platform.release(),
        "os_version": platform.mac_ver()[0] if sys.platform == "darwin" else platform.version(),
        "cpu_count": os.cpu_count(),
        "python_version": platform.python_version(),
    }
    for tool, flag in (("rustc", "-vV"), ("cargo", "-Vv")):
        exe = _discover_rust_tool(tool)
        if exe:
            res = subprocess.run([exe, flag], env=_cargo_child_env(exe), capture_output=True, text=True)
            if res.returncode == 0 and res.stdout.strip():
                info[tool] = res.stdout.strip().splitlines()[0]
    git = shutil.which("git")
    if git and (repo / ".git").exists():
        head = subprocess.run([git, "rev-parse", "HEAD"], cwd=repo, capture_output=True, text=True)
        if head.returncode == 0:
            info["git_commit"] = head.stdout.strip()
        status = subprocess.run(
            [git, "status", "--porcelain"], cwd=repo, capture_output=True, text=True
        )
        if status.returncode == 0:
            info["git_dirty"] = bool(status.stdout.strip())
    return info


def _fmt_rss_kib(rss_bytes):
    if rss_bytes is None:
        return "n/a"
    return f"{rss_bytes / 1024.0:.0f} KiB"


def render_markdown_summary(report):
    """Render a reproducible Markdown summary report from structured JSON results."""
    lines = [
        "# Strfence Benchmark Summary",
        "",
        f"- **Timestamp (UTC)**: `{report['timestamp_utc']}`",
        f"- **Host**: `{report['host'].get('system')}` `{report['host'].get('machine')}` "
        f"({report['host'].get('cpu_count')} CPUs, OS `{report['host'].get('os_version')}`)",
        f"- **Rust**: `{report['host'].get('rustc', 'n/a')}` / `{report['host'].get('cargo', 'n/a')}`",
        f"- **Python**: `{report['host'].get('python_version')}`",
        f"- **Git commit**: `{report['host'].get('git_commit', 'n/a')}` "
        f"(dirty=`{report['host'].get('git_dirty', 'n/a')}`)",
        f"- **Config**: profile=`{report['config']['profile']}`, "
        f"clamp_samples=`{report['config']['clamp_samples']}`, "
        f"clamp_sample_ms=`{report['config']['clamp_sample_ms']}`, "
        f"cli_runs=`{report['config']['cli_runs']}`, "
        f"cli_fields=`{report['config']['cli_fields']}`, "
        f"stress_fields=`{report['config'].get('stress_fields')}`",
        "",
    ]

    clamp = report.get("clamp_utf8")
    if clamp is not None:
        profile_note = ""
        if "build_profile" in clamp:
            profile_note = (
                f" (build_profile=`{clamp['build_profile']}`, "
                f"debug_assertions=`{clamp.get('debug_assertions')}`)"
            )
        lines.extend([
            "## `strfence::clamp_utf8` Microbenchmark",
            "",
            f"- Allocator hook self-check detected: `{clamp['allocator_probe_detected']}` "
            f"(probe calls=`{clamp['allocator_probe_calls']}`, bytes=`{clamp['allocator_probe_bytes']}`){profile_note}",
            f"- Total heap allocations across all {len(clamp['cases'])} timed cases: "
            f"`{sum(c['alloc_calls'] for c in clamp['cases'])}` calls / "
            f"`{sum(c['alloc_bytes'] for c in clamp['cases'])}` bytes",
            "",
            "| Case | Encoding | Input B | Cap B | Backoff B | Median ns | p95 ns | Throughput (MiB/s) | Throughput (GB/s) | Allocs |",
            "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
        ])
        for c in clamp["cases"]:
            mib_val = c.get("median_throughput_mib_s")
            gb_val = c.get("median_throughput_gb_s")
            mib_s = f"{mib_val:.1f}" if mib_val is not None else "n/a"
            gb_s = f"{gb_val:.3f}" if gb_val is not None else "n/a"
            lines.append(
                f"| `{c['name']}` | `{c['encoding']}` | {c['input_bytes']} | {c['max_bytes']} | "
                f"{c['backed_off_bytes']} | {c['median_ns']:.1f} | {c['p95_ns']:.1f} | "
                f"{mib_s} | {gb_s} | "
                f"{c['alloc_calls']} |"
            )
        lines.append("")

    cli = report.get("diagnostic_preview")
    if cli is not None:
        lines.extend([
            "## `diagnostic_preview` CLI Benchmark (`single_shot` vs `--batch` vs `--batch-size-bound`)",
            "",
            "| Workload | Mode | Fields | Frames Sent | Skipped | Median Wall (ms) | p95 Wall (ms) | us/field | Input MiB/s | Speedup vs Single | `wait4` Peak RSS | `/usr/bin/time` RSS | Peak Footprint |",
            "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
        ])
        for w in cli["workloads"]:
            for mode_name in ("single_shot", "batch", "batch_size_bound"):
                if mode_name not in w["modes"]:
                    continue
                m = w["modes"][mode_name]
                speedup = (
                    f"{m['speedup_vs_single_shot']:.2f}x"
                    if m["speedup_vs_single_shot"] is not None
                    else "n/a"
                )
                lines.append(
                    f"| `{w['name']}` | `{mode_name}` | {m['fields']} | {m['frames_sent']} | "
                    f"{m['frames_skipped']} | {m['wall_ms']['median']:.2f} | "
                    f"{m['wall_ms']['p95']:.2f} | {m['median_us_per_field']:.1f} | "
                    f"{m['median_input_throughput_mib_s']:.1f} | {speedup} | "
                    f"{_fmt_rss_kib(m['wait4_max_rss_bytes'])} | "
                    f"{_fmt_rss_kib(m['time_cmd_max_rss_bytes'])} | "
                    f"{_fmt_rss_kib(m['time_cmd_peak_footprint_bytes'])} |"
                )
        lines.append("")

    return "\n".join(lines)


def build_parser():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--output",
        required=True,
        type=Path,
        help="new directory for JSON results, raw outputs, and Markdown summary",
    )
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="path to the Strfence repository checkout",
    )
    parser.add_argument(
        "--target-dir",
        type=Path,
        help="external Cargo target directory (defaults to a cleaned temporary directory)",
    )
    parser.add_argument("--profile", choices=("release", "debug"), default="release")
    parser.add_argument("--only", choices=("all", "clamp", "cli"), default="all")
    parser.add_argument("--clamp-samples", "--samples", dest="clamp_samples", type=int, default=9)
    parser.add_argument("--clamp-sample-ms", type=int, default=15)
    parser.add_argument("--clamp-filter", help="optional substring filter for strfence_bench cases")
    parser.add_argument("--cli-runs", type=int, default=5)
    parser.add_argument("--cli-fields", type=int, default=64)
    parser.add_argument("--bench-bin", type=Path, help="prebuilt strfence_bench executable")
    parser.add_argument("--preview-bin", type=Path, help="prebuilt diagnostic_preview executable")
    parser.add_argument(
        "--compare-bench-a",
        type=Path,
        help="baseline strfence_bench executable for counterbalanced clamp_utf8 A/B comparison",
    )
    parser.add_argument(
        "--compare-bench-b",
        type=Path,
        help="candidate strfence_bench executable for counterbalanced clamp_utf8 A/B comparison",
    )
    parser.add_argument(
        "--compare-preview-a",
        type=Path,
        help="baseline diagnostic_preview executable for counterbalanced A/B comparison",
    )
    parser.add_argument(
        "--compare-preview-b",
        type=Path,
        help="candidate diagnostic_preview executable for counterbalanced A/B comparison",
    )
    parser.add_argument("--label-a", default=None, help="display label for Arm A (compare mode only; default: baseline)")
    parser.add_argument("--label-b", default=None, help="display label for Arm B (compare mode only; default: candidate)")
    parser.add_argument(
        "--rlib-a",
        type=Path,
        help="optional Arm A libstrfence .rlib for code-size / CGU inspection in --compare",
    )
    parser.add_argument(
        "--rlib-b",
        type=Path,
        help="optional Arm B libstrfence .rlib for code-size / CGU inspection in --compare",
    )
    parser.add_argument(
        "--compile-telemetry-a",
        type=Path,
        help="optional Arm A compile telemetry JSON (or benchmark_platform.py summary.json)",
    )
    parser.add_argument(
        "--compile-telemetry-b",
        type=Path,
        help="optional Arm B compile telemetry JSON (or benchmark_platform.py summary.json)",
    )
    parser.add_argument(
        "--measure-compile-repo-a",
        type=Path,
        help="optional Arm A repo checkout for live counterbalanced cold cargo build --lib timing",
    )
    parser.add_argument(
        "--measure-compile-repo-b",
        type=Path,
        help="optional Arm B repo checkout for live counterbalanced cold cargo build --lib timing",
    )
    parser.add_argument(
        "--compile-pairs",
        type=int,
        default=None,
        help="counterbalanced ABBABAAB pairs for --measure-compile-repo-a/b (compare mode only; default: 3)",
    )
    parser.add_argument(
        "--compile-jobs",
        type=int,
        default=None,
        help="Cargo --jobs value for --measure-compile-repo-a/b (compare mode only; default: 1)",
    )
    parser.add_argument(
        "--ab-pairs",
        type=int,
        default=None,
        help="number of counterbalanced ABBABAAB pairs per workload/mode (compare mode only; default: 8)",
    )
    parser.add_argument(
        "--stress-fields",
        type=int,
        help="optional high-field stress workload size (e.g. 256) for CLI benchmarks and A/B comparisons",
    )
    parser.add_argument(
        "--compare-modes",
        default=None,
        help="comma-separated CLI modes for A/B comparison (compare mode only; stress workloads skip single_shot)",
    )
    parser.add_argument(
        "--no-offline",
        action="store_true",
        help="allow Cargo network access during builds (offline by default)",
    )
    parser.add_argument(
        "--no-time-probe",
        action="store_true",
        help="skip the extra /usr/bin/time RSS cross-check probe",
    )
    return parser


def run_benchmarks(args):
    if args.clamp_samples < 1 or args.clamp_sample_ms < 1:
        raise ValueError("--clamp-samples and --clamp-sample-ms must be positive")
    if args.cli_runs < 1 or args.cli_fields < 1:
        raise ValueError("--cli-runs and --cli-fields must be positive")
    if args.stress_fields is not None and args.stress_fields < 1:
        raise ValueError("--stress-fields must be positive")

    repo = args.repo.resolve()
    output_dir = args.output.resolve()
    output_dir.mkdir(parents=True, exist_ok=False)
    raw_dir = output_dir / "raw"
    raw_dir.mkdir()

    temp_target = None
    try:
        need_bench = args.only in ("all", "clamp") and args.bench_bin is None
        need_preview = args.only in ("all", "cli") and args.preview_bin is None
        bench_bin = args.bench_bin.resolve() if args.bench_bin else None
        preview_bin = args.preview_bin.resolve() if args.preview_bin else None

        if need_bench or need_preview:
            if args.target_dir is not None:
                target_dir = args.target_dir.resolve()
            else:
                temp_target = tempfile.TemporaryDirectory(prefix="strfence-bench-target-")
                target_dir = Path(temp_target.name).resolve()
            built_bench, built_preview = build_rust_examples(
                repo, target_dir, args.profile, offline=not args.no_offline
            )
            if bench_bin is None:
                bench_bin = built_bench
            if preview_bin is None:
                preview_bin = built_preview

        report = {
            "schema_version": SCHEMA_VERSION,
            "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "host": collect_environment(repo),
            "config": {
                "profile": args.profile,
                "only": args.only,
                "clamp_samples": args.clamp_samples,
                "clamp_sample_ms": args.clamp_sample_ms,
                "clamp_filter": args.clamp_filter,
                "cli_runs": args.cli_runs,
                "cli_fields": args.cli_fields,
                "stress_fields": args.stress_fields,
                "offline": not args.no_offline,
            },
            "clamp_utf8": None,
            "diagnostic_preview": None,
        }

        if args.only in ("all", "clamp"):
            cmd = [
                str(bench_bin),
                "--json",
                "--samples",
                str(args.clamp_samples),
                "--sample-ms",
                str(args.clamp_sample_ms),
            ]
            if args.clamp_filter:
                cmd.extend(["--filter", args.clamp_filter])
            proc = subprocess.run(cmd, capture_output=True, text=True)
            if proc.returncode != 0:
                raise RuntimeError(
                    f"strfence_bench failed (exit={proc.returncode}): {proc.stderr}"
                )
            (raw_dir / "clamp_utf8_raw.json").write_text(proc.stdout, encoding="utf-8")
            report["clamp_utf8"] = validate_clamp_results(json.loads(proc.stdout))

        if args.only in ("all", "cli"):
            workloads = build_cli_workloads(args.cli_fields, stress_fields=args.stress_fields)
            cli_results = [
                run_cli_workload(
                    preview_bin, w, args.cli_runs, probe_time=not args.no_time_probe
                )
                for w in workloads
            ]
            report["diagnostic_preview"] = {"workloads": cli_results}

        results_path = output_dir / "benchmark_results.json"
        summary_path = output_dir / "summary.md"
        results_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        summary_md = render_markdown_summary(report)
        summary_path.write_text(summary_md, encoding="utf-8")
        return report, results_path, summary_path
    finally:
        if temp_target is not None:
            temp_target.cleanup()


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if bool(args.compare_bench_a) != bool(args.compare_bench_b):
            raise ValueError("--compare-bench-a and --compare-bench-b must be provided together")
        if bool(args.compare_preview_a) != bool(args.compare_preview_b):
            raise ValueError("--compare-preview-a and --compare-preview-b must be provided together")
        if bool(args.rlib_a) != bool(args.rlib_b):
            raise ValueError("--rlib-a and --rlib-b must be provided together")
        if bool(args.compile_telemetry_a) != bool(args.compile_telemetry_b):
            raise ValueError("--compile-telemetry-a and --compile-telemetry-b must be provided together")
        if bool(args.measure_compile_repo_a) != bool(args.measure_compile_repo_b):
            raise ValueError(
                "--measure-compile-repo-a and --measure-compile-repo-b must be provided together"
            )
        if args.compare_bench_a is not None and args.compare_preview_a is not None:
            raise ValueError(
                "specify either --compare-bench-a/--compare-bench-b or "
                "--compare-preview-a/--compare-preview-b per run"
            )
        in_compare = args.compare_bench_a is not None or args.compare_preview_a is not None
        if not in_compare:
            compare_only_used = [
                flag
                for flag, val in (
                    ("--rlib-a/--rlib-b", args.rlib_a),
                    ("--compile-telemetry-a/--compile-telemetry-b", args.compile_telemetry_a),
                    ("--measure-compile-repo-a/--measure-compile-repo-b", args.measure_compile_repo_a),
                    ("--ab-pairs", args.ab_pairs),
                    ("--compare-modes", args.compare_modes),
                    ("--label-a", args.label_a),
                    ("--label-b", args.label_b),
                    ("--compile-pairs", args.compile_pairs),
                    ("--compile-jobs", args.compile_jobs),
                )
                if val is not None
            ]
            if compare_only_used:
                raise ValueError(
                    "compare-only option(s) require --compare-bench-a/b or --compare-preview-a/b: "
                    + ", ".join(compare_only_used)
                )
        else:
            if args.compare_bench_a is not None:
                preview_only_used = [
                    flag
                    for flag, val in (
                        ("--compare-modes", args.compare_modes),
                        ("--stress-fields", args.stress_fields),
                    )
                    if val is not None
                ]
                if preview_only_used:
                    raise ValueError(
                        "preview-compare-only option(s) cannot be used with --compare-bench-a/b: "
                        + ", ".join(preview_only_used)
                    )
            if args.label_a is None:
                args.label_a = "baseline"
            if args.label_b is None:
                args.label_b = "candidate"
            if args.ab_pairs is None:
                args.ab_pairs = 8
            if args.compile_pairs is None:
                args.compile_pairs = 3
            if args.compile_jobs is None:
                args.compile_jobs = 1
            if args.compare_modes is None:
                args.compare_modes = "batch,batch_size_bound,single_shot"
        if not in_compare and args.only == "clamp" and args.stress_fields is not None:
            raise ValueError("--stress-fields requires CLI workloads (omit --only clamp)")
        if args.compare_bench_a is not None:
            _, results_path, summary_path = run_clamp_ab_comparison(args)
        elif args.compare_preview_a is not None:
            _, results_path, summary_path = run_ab_comparison(args)
        else:
            _, results_path, summary_path = run_benchmarks(args)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Benchmark failed: {error}", file=sys.stderr)
        return 1
    print(f"Wrote {results_path}")
    print(f"Wrote {summary_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
