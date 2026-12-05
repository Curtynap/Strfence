"""Run repository Python tests and require at least one executed test.

CI mode (--ci-jobs) requires Python 3.11+ with stdlib ``tomllib`` so every
discovered test executes without skips.
"""

import argparse
import importlib.util
import io
from pathlib import Path
import sys
import time
import unittest


MIN_CI_PYTHON = (3, 11)


def _format_version(version_info):
    return ".".join(str(part) for part in version_info[:3])


def ci_python_error(version_info=None, executable=None, *, has_tomllib=None, pattern="test_*.py", ci_jobs=None):
    """Return an actionable diagnostic when the interpreter cannot satisfy CI requirements."""
    info = sys.version_info if version_info is None else version_info
    if has_tomllib is None:
        has_tomllib = importlib.util.find_spec("tomllib") is not None
    if tuple(info[:2]) >= MIN_CI_PYTHON and has_tomllib:
        return None
    required = ".".join(str(part) for part in MIN_CI_PYTHON)
    detected = _format_version(info)
    interp = sys.executable if executable is None else executable
    if tuple(info[:2]) < MIN_CI_PYTHON:
        detail = f"detected Python {detected} at {interp}"
    else:
        detail = f"Python {detected} at {interp} lacks stdlib 'tomllib'"
    cmd = ["python3", "-EB", "dev/run_tests.py"]
    if ci_jobs is not None:
        cmd.extend(["--ci-jobs", str(ci_jobs)])
    if pattern != "test_*.py":
        cmd.extend(["--pattern", repr(pattern)])
    return (
        f"CI test verification requires Python {required}+ with stdlib 'tomllib' ({detail}).\n"
        "Complete zero-skip CI verification (including dev/test_cargo_compatibility.py) requires Python 3.11+.\n"
        f"Re-run with Python {required} or newer, for example:\n"
        f"  {' '.join(cmd)}"
    )


class TestResult(unittest.TextTestResult):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.passed = []

    def addSuccess(self, test):
        self.passed.append(test.id())
        super().addSuccess(test)


def test_ids(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from test_ids(item)
        else:
            yield item.id()


# Slow modules whose fixture-free test cases can be scheduled individually in
# longest-processing-time-first (LPT) order to balance multi-worker CI runs.
_SPLITTABLE_HEAVY_MODULES = frozenset({
    "test_benchmark_strfence",
    "test_verification_entrypoints",
    "test_preview_captures",
    "test_showcase",
    "test_cargo_diagnostic",
    "test_capture_clippy",
})
_LPT_PRIORITY_PREFIXES = (
    "test_benchmark_strfence.BenchmarkEndToEndMockTests.test_ab_schedule",
    "test_benchmark_strfence.BenchmarkEndToEndMockTests.test_end_to_end_cli",
    "test_showcase.ShowcaseUnitTests.test_end_to_end_showcase",
    "test_qualify_grouped_previews.",
    "test_verification_entrypoints.VerificationEntrypointTests.test_preview_smoke",
    "test_verification_entrypoints.VerificationEntrypointTests.test_ci_",
    "test_verification_entrypoints.VerificationEntrypointTests.test_lockfile_trial",
    "test_benchmark_strfence.",
    "test_capture_clippy.CaptureTests.test_ci_lints",
    "test_cargo_diagnostic.CargoDiagnosticTest.test_workspace_dependency",
    "test_preview_captures.PreviewCapturesTests.test_capture_limits",
    "test_verification_entrypoints.",
    "test_preview_captures.",
    "test_showcase.",
    "test_cargo_diagnostic.",
    "test_capture_clippy.",
    "test_verify_benchmark_archive.",
)


def _iter_tests(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from _iter_tests(item)
        else:
            yield item


def _is_plain_suite(suite):
    if type(suite) is not unittest.TestSuite:
        return False
    for item in suite:
        if isinstance(item, unittest.TestSuite) and not _is_plain_suite(item):
            return False
    return True


def _has_fixture_hooks(tests):
    """Return True if any test's module or class defines module/class setup or teardown."""
    checked_modules = set()
    checked_classes = set()
    base_setup_class = unittest.TestCase.setUpClass.__func__
    base_teardown_class = unittest.TestCase.tearDownClass.__func__
    for test in tests:
        cls = type(test)
        if cls not in checked_classes:
            checked_classes.add(cls)
            if (getattr(cls.setUpClass, "__func__", None) is not base_setup_class
                    or getattr(cls.tearDownClass, "__func__", None) is not base_teardown_class):
                return True
        mod_name = cls.__module__
        if mod_name not in checked_modules:
            checked_modules.add(mod_name)
            mod = sys.modules.get(mod_name)
            if mod is None or hasattr(mod, "setUpModule") or hasattr(mod, "tearDownModule"):
                return True
    return False


def _plan_work_units(groups, jobs):
    """Split only fixture-free heavy modules when running in parallel; preserve fixture groups."""
    if jobs <= 1:
        return groups
    units = []
    for group in groups:
        if _is_plain_suite(group):
            tests = list(_iter_tests(group))
            if len(tests) > 1:
                mod_name = tests[0].id().split(".", 1)[0]
                if mod_name in _SPLITTABLE_HEAVY_MODULES and not _has_fixture_hooks(tests):
                    units.extend(unittest.TestSuite([test]) for test in tests)
                    continue
        units.append(group)
    return units


def _schedule_key(planned):
    best_rank = len(_LPT_PRIORITY_PREFIXES)
    for name in planned:
        for rank, prefix in enumerate(_LPT_PRIORITY_PREFIXES):
            if name.startswith(prefix):
                if rank < best_rank:
                    best_rank = rank
                break
    return (best_rank, -len(planned))


# Explicit allowlist of OS-impossible skips permitted only under --ci-platform-strict.
# Linux always enforces zero skips; unexpected skips fail closed on every platform.
_PLATFORM_STRICT_SKIP_ALLOWLIST = {
    "darwin": frozenset(),
    "win32": frozenset({
        "test_capture_clippy.CaptureTests.test_warning_with_a_success_terminal_retains_evidence_and_preserves_cargo_failure",
        "test_capture_clippy.CaptureTests.test_ci_distinguishes_empty_success_from_cargo_failure_and_stale_capture",
        "test_capture_clippy.CaptureTests.test_stderr_capture_failure_prevents_a_complete_artifact",
        "test_capture_clippy.CaptureTests.test_cargo_exit_wins_over_a_success_record_and_stale_status_file",
        "test_capture_clippy.CaptureTests.test_ci_lints_test_targets_with_nondefault_features_and_denies_the_warning",
        "test_capture_clippy.CaptureTests.test_unbuffered_cli_reports_a_full_ordinary_output_pipe",
        "test_preview_captures.PreviewCapturesTests.test_batch_reports_a_saved_field_that_cannot_be_read",
        "test_preview_captures.PreviewCapturesTests.test_batch_routes_by_complete_field_size_and_keeps_the_full_field",
        "test_preview_captures.PreviewCapturesTests.test_failed_frames_do_not_emit_partial_reports_or_replay_the_field",
        "test_preview_captures.PreviewCapturesTests.test_fixture_rejects_overlap_and_releases_a_killed_worker",
        "test_preview_captures.PreviewCapturesTests.test_batch_detects_trailing_worker_output",
        "test_preview_captures.PreviewCapturesTests.test_trailing_worker_output_does_not_skip_the_next_large_field",
        "test_preview_captures.PreviewCapturesTests.test_unrepresentable_or_invalid_caps_use_the_single_field_command",
        "test_preview_captures.PreviewCapturesTests.test_capture_limits_follow_the_input_in_both_render_modes",
        "test_preview_captures.PreviewCapturesTests.test_closed_stdout_pipe_reports_each_failure_and_keeps_all_selections",
        "test_verification_entrypoints.VerificationEntrypointTests.test_preview_smoke_detects_a_backdated_source_change_with_shared_intermediates",
    }),
}


def platform_allowed_skips(platform_strict=False, platform_name=None):
    """Return the frozenset of test IDs permitted to skip in CI mode."""
    if not platform_strict:
        return frozenset()
    key = sys.platform if platform_name is None else platform_name
    return _PLATFORM_STRICT_SKIP_ALLOWLIST.get(key, frozenset())


def run_group(group, allowed_skips=frozenset()):
    import gc
    import traceback

    stream = io.StringIO()
    unraisable = []
    previous_hook = sys.unraisablehook

    def capture_unraisable(args):
        unraisable.append(args)

    sys.unraisablehook = capture_unraisable
    try:
        result = unittest.TextTestRunner(stream=stream, resultclass=TestResult, verbosity=2).run(group)
        gc.collect()
    finally:
        sys.unraisablehook = previous_hook
    for item in unraisable:
        exc_name = getattr(item.exc_type, "__name__", repr(item.exc_type))
        stream.write(f"\nUnraisable exception in {item.object!r}: {exc_name}: {item.exc_value}\n")
        if item.exc_type is not None:
            traceback.print_exception(item.exc_type, item.exc_value, item.exc_traceback, file=stream)
    skipped_ids = [test.id() for test, _reason in result.skipped]
    unexpected_skips = [tid for tid in skipped_ids if tid not in allowed_skips]
    if unexpected_skips:
        stream.write(f"\nUnexpected skipped tests: {unexpected_skips}\n")
    clean = (
        result.wasSuccessful()
        and not unexpected_skips
        and not result.expectedFailures
        and not unraisable
    )
    return clean, result.testsRun, result.passed, skipped_ids, "" if clean else stream.getvalue()


def run_ci(suite, jobs, *, platform_strict=False):
    """Keep fixture groups intact and schedule slow units first for balanced parallel CI."""
    from concurrent.futures import ProcessPoolExecutor, as_completed

    start = time.monotonic()
    allowed_skips = platform_allowed_skips(platform_strict)
    groups = _plan_work_units(list(suite), jobs)
    expected = [list(test_ids(group)) for group in groups]
    names = [name for group in expected for name in group]
    if not names:
        print("No tests discovered for CI.", file=sys.stderr)
        return False
    if len(names) != len(set(names)):
        print("Duplicate CI test inventory.", file=sys.stderr)
        return False
    confirmed = {}
    count = 0
    total_passed = 0
    total_skipped = 0
    order = sorted(range(len(groups)), key=lambda i: _schedule_key(expected[i]))

    def record_outcome(index, planned, clean, ran, passed, skipped, log):
        nonlocal count, total_passed, total_skipped
        count += ran
        expected_set = set(planned)
        passed_set = set(passed)
        skipped_set = set(skipped)
        inventory_ok = (
            ran == len(planned)
            and len(passed) == len(passed_set)
            and len(skipped) == len(skipped_set)
            and passed_set.isdisjoint(skipped_set)
            and (passed_set | skipped_set) == expected_set
            and skipped_set.issubset(allowed_skips)
        )
        if not clean or not inventory_ok:
            print(log, file=sys.stderr)
            print(f"Incomplete or failing CI group for {planned[:1]}.", file=sys.stderr, flush=True)
        else:
            confirmed[index] = skipped_set
            total_passed += len(passed)
            total_skipped += len(skipped)

    if jobs == 1 or len(groups) == 1:
        for index in order:
            planned = expected[index]
            try:
                clean, ran, passed, skipped, log = run_group(groups[index], allowed_skips)
            except (Exception, SystemExit) as error:
                print(f"Test worker failed for {planned[:1]}: {error!r}", file=sys.stderr, flush=True)
                continue
            record_outcome(index, planned, clean, ran, passed, skipped, log)
    else:
        with ProcessPoolExecutor(max_workers=min(len(groups), jobs)) as workers:
            futures = {workers.submit(run_group, groups[i], allowed_skips): i for i in order}
            for future in as_completed(futures):
                index = futures[future]
                planned = expected[index]
                try:
                    clean, ran, passed, skipped, log = future.result()
                except (Exception, SystemExit) as error:
                    print(f"Test worker failed for {planned[:1]}: {error!r}", file=sys.stderr, flush=True)
                    continue
                record_outcome(index, planned, clean, ran, passed, skipped, log)
    # Report failures immediately, but keep the success inventory reproducible.
    for index in sorted(confirmed):
        skipped_set = confirmed[index]
        for name in expected[index]:
            tag = "SKIP (allowed)" if name in skipped_set else "PASS"
            print(f"{tag} {name}", file=sys.stderr)
    skip_note = f" ({total_skipped} platform-allowlisted skips)" if total_skipped else ""
    print(f"Ran {count} of {len(names)} tests{skip_note} in {time.monotonic() - start:.3f}s", file=sys.stderr)
    return len(confirmed) == len(groups) and total_passed > 0


class CILoader(unittest.TestLoader):
    """Remember standard cases before a module's load_tests hook can filter them."""

    def __init__(self):
        super().__init__()
        self.declared = set()

    def loadTestsFromTestCase(self, testCaseClass):
        group = super().loadTestsFromTestCase(testCaseClass)
        self.declared.update(test_ids(group))
        return group


def discover_and_run(pattern, jobs, completed, platform_strict=False):
    from fnmatch import fnmatch

    folder = Path(__file__).resolve().parent
    loader = CILoader()
    suite = loader.discover(str(folder), pattern=pattern)
    if loader.errors:
        print(*loader.errors, sep="\n", file=sys.stderr)
        return
    names = set(test_ids(suite))
    modules = {path.stem for path in folder.glob("*.py") if fnmatch(path.name, pattern)}
    empty = modules - {name.split(".", 1)[0] for name in names}
    missing = loader.declared - names
    if empty or missing:
        print(f"Missing CI tests. Empty modules {sorted(empty)}, omitted cases {sorted(missing)}.", file=sys.stderr)
        return
    completed.value = run_ci(suite, jobs, platform_strict=platform_strict)


def supervised_ci(pattern, jobs, *, platform_strict=False):
    """An exit during import or load_tests can be zero before any worker starts."""
    import multiprocessing

    # One writer. The parent only reads after join, even if discovery exited abruptly.
    completed = multiprocessing.RawValue("b", False)
    child = multiprocessing.Process(target=discover_and_run, args=(pattern, jobs, completed, platform_strict))
    child.start()
    try:
        child.join()
        exitcode = child.exitcode
    finally:
        child.close()
    if exitcode != 0 or not completed.value:
        print("FAILED: CI test run did not complete successfully.", file=sys.stderr)
        return 1
    print("OK", file=sys.stderr)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pattern", default="test_*.py", help="Test filename pattern within dev/.")
    parser.add_argument("--ci-jobs", type=int, help="Run discovery groups in parallel and require every test to pass.")
    parser.add_argument(
        "--ci-platform-strict",
        action="store_true",
        help="With --ci-jobs, permit only the explicit allowlist of OS-impossible skips while failing closed on all other skips.",
    )
    args = parser.parse_args()
    if not __debug__:
        parser.exit(1, "Cannot verify tests with Python assertions disabled.\n")
    if args.ci_platform_strict and args.ci_jobs is None:
        parser.error("--ci-platform-strict requires --ci-jobs")
    if args.ci_jobs is not None:
        if args.ci_jobs < 1:
            parser.error("--ci-jobs must be positive")
        python_error = ci_python_error(pattern=args.pattern, ci_jobs=args.ci_jobs)
        if python_error is not None:
            parser.exit(1, python_error + "\n")
        return supervised_ci(args.pattern, args.ci_jobs, platform_strict=args.ci_platform_strict)
    suite = unittest.defaultTestLoader.discover(str(Path(__file__).resolve().parent), pattern=args.pattern)
    if not suite.countTestCases():
        parser.exit(1, f"No tests discovered for {args.pattern!r}.\n")
    result = unittest.TextTestRunner(resultclass=TestResult).run(suite)
    if result.skipped:
        python_error = ci_python_error(pattern=args.pattern)
        if python_error is not None:
            print(f"Note: {len(result.skipped)} test(s) were skipped. {python_error}", file=sys.stderr)
    if not result.wasSuccessful():
        return 1
    if not result.passed:
        print(f"No test ran to a passing outcome for {args.pattern!r}.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
