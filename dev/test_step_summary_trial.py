import importlib.util
import io
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import MagicMock, patch


spec = importlib.util.spec_from_file_location("step_summary_trial", Path(__file__).with_name("step-summary-trial.py"))
trial = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trial)


class SummaryBudgetTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def case(self, slot, text):
        path = self.root / slot
        record = {"reason": "compiler-message", "message": {"level": "error", "rendered": text}}
        path.write_bytes(b"" if text is None else json.dumps(record).encode() + b"\n")
        return trial.Case(slot, slot.encode() + b"\n", path)

    def test_fallback_width_can_be_reserved_before_reading_captures(self):
        self.assertEqual(len(trial.NO_DIAGNOSTIC), len(trial.READ_ORIGINAL))

    def test_mutable_prefix_is_captured_before_rendering(self):
        prefix = bytearray(b"old")
        case = self.case("01", "diagnostic")

        def render(data, cap):
            prefix[:] = b"much-longer"
            return data

        stats, fixed, bounded = trial.assemble_summary([case], render, prefix)
        expected = b"old\n\n" + trial.HEADER + case.reference + b"diagnostic"
        self.assertEqual((fixed, bounded), (expected, expected))
        self.assertEqual(stats["existing_bytes"], 3)

        # Memoryview prefixes are also snapshotted cleanly before rendering.
        backing = bytearray(b"mem")
        view = memoryview(backing)
        stats_mv, fixed_mv, bounded_mv = trial.assemble_summary([case], lambda data, cap: data, view)
        self.assertEqual(stats_mv["existing_bytes"], 3)
        self.assertEqual(fixed_mv, b"mem\n\n" + trial.HEADER + case.reference + b"diagnostic")
        self.assertEqual(bounded_mv, fixed_mv)
        view.release()

    def test_equal_lengths_can_contain_different_fixed_and_full_reports(self):
        case = self.case("01", "x" * (trial.FIXED_TEXT_CAP + 1))
        render = MagicMock(side_effect=[b"short", b"whole"])
        stats, fixed, bounded = trial.assemble_summary([case], render, b"")
        self.assertEqual(fixed, trial.HEADER + case.reference + b"short")
        self.assertEqual(bounded, trial.HEADER + case.reference + b"whole")
        self.assertEqual(stats["fixed"]["truncated_slots"], ["01"])
        self.assertEqual(stats["destination_aware"]["complete_slots"], ["01"])

    def test_oversized_middle_section_leaves_room_for_later_exact_fit(self):
        cases = [self.case("01", "a" * 100), self.case("02", "x" * (trial.FIXED_TEXT_CAP + 9)),
                 self.case("03", None), self.case("04", "b" * 80)]
        expected = (trial.HEADER + cases[0].reference + b"a" * 100 + cases[1].reference + trial.READ_ORIGINAL
                    + cases[2].reference + trial.NO_DIAGNOSTIC + cases[3].reference + b"b" * 80)
        with patch.object(trial, "STEP_LIMIT", len(expected)), patch.object(
            trial, "render", side_effect=lambda preview, diagnostic, cap: diagnostic[:cap]
        ):
            stats, fixed, bounded = trial.run_trial(cases, None, b"")

        self.assertEqual(bounded, expected)
        self.assertIsNone(fixed)
        self.assertEqual(stats["fixed"]["encoded_file_bytes"],
                         len(expected) - len(trial.READ_ORIGINAL) + trial.FIXED_TEXT_CAP)
        self.assertEqual(stats["selector_fallback_slots"], ["03"])
        self.assertEqual(stats["fixed"]["truncated_slots"], ["02"])
        self.assertEqual(stats["destination_aware"]["complete_slots"], ["01", "04"])
        self.assertEqual(stats["destination_aware"]["budget_fallback_slots"], ["02"])

    def test_reserves_all_fallbacks_even_when_an_upgrade_would_be_shorter(self):
        case = self.case("01", "x")
        limit = len(trial.HEADER + case.reference + trial.READ_ORIGINAL) - 1
        with patch.object(trial, "STEP_LIMIT", limit), patch.object(trial, "render", return_value=b"x"):
            stats, fixed, bounded = trial.run_trial([case], None, b"")
        self.assertIsNone(bounded)
        self.assertEqual(stats["destination_aware"]["budget_fallback_slots"], ["01"])
        self.assertEqual(fixed, trial.HEADER + case.reference + b"x")

    def test_size_bound_skips_only_the_oversized_complete_report(self):
        # The later small report can still upgrade its reserved fallback.
        cases = [self.case("01", "x" * (trial.FIXED_TEXT_CAP + 1)), self.case("02", "ok")]
        limit = len(trial.HEADER) + sum(len(c.reference + trial.READ_ORIGINAL) for c in cases)
        with patch.object(trial, "STEP_LIMIT", limit):
            for size_bound, expected_caps in ((False, [4096, 4097, 4096]), (True, [4096, 4096])):
                with self.subTest(size_bound=size_bound):
                    render = MagicMock(side_effect=lambda data, cap: data[:cap])
                    stats, fixed, bounded = trial.assemble_summary(cases, render, b"", size_bound=size_bound)
                    self.assertEqual([call.args[1] for call in render.call_args_list], expected_caps)
                    self.assertEqual(stats["destination_aware"]["complete_slots"], ["02"])
                    self.assertEqual(bounded, trial.HEADER + cases[0].reference + trial.READ_ORIGINAL
                                     + cases[1].reference + b"ok")
                    self.assertIsNone(fixed)

    def test_bound_equality_requires_the_exact_rendered_size(self):
        data = "é" * (trial.FIXED_TEXT_CAP // 2 + 1)
        case = self.case("01", data)
        length = len(data.encode())
        limit = len(trial.HEADER + case.reference) + length
        with patch.object(trial, "STEP_LIMIT", limit):
            for suffix in (b"", b"!"):
                with self.subTest(suffix=suffix):
                    render = MagicMock(side_effect=lambda data, cap: data[:cap] + suffix)
                    stats, _, bounded = trial.assemble_summary([case], render, b"", size_bound=True)
                    self.assertEqual([call.args[1] for call in render.call_args_list], [trial.FIXED_TEXT_CAP, length])
                    self.assertEqual(stats["destination_aware"]["complete_slots"], [] if suffix else ["01"])
                    self.assertEqual(bounded, trial.HEADER + case.reference
                                     + (trial.READ_ORIGINAL if suffix else data.encode()))

    def test_custom_full_report_may_be_short_or_fail_at_a_tight_budget(self):
        case = self.case("01", "x" * (trial.FIXED_TEXT_CAP + 1))
        limit = len(trial.HEADER + case.reference + trial.READ_ORIGINAL)
        with patch.object(trial, "STEP_LIMIT", limit):
            render = MagicMock(side_effect=[b"fixed", b"full"])
            _, _, bounded = trial.assemble_summary([case], render, b"")
            self.assertEqual(bounded, trial.HEADER + case.reference + b"full")
            with self.assertRaisesRegex(ValueError, "failed full render"):
                trial.assemble_summary([case], MagicMock(side_effect=[b"fixed", ValueError("failed full render")]), b"")

    def test_no_room_still_validates_each_field(self):
        case = MagicMock()
        case.reference, case.slot = b"ref", "01"
        case.read_diagnostic.return_value = b"x" * trial.FIXED_TEXT_CAP + b"\xff"
        def validate(data, cap):
            return data.decode("utf-8")[:cap].encode()
        render = MagicMock(side_effect=validate)
        with patch.object(trial, "STEP_LIMIT", 0), self.assertRaises(UnicodeDecodeError):
            trial.assemble_summary([case], render, b"", size_bound=True)
        render.assert_called_once_with(case.read_diagnostic.return_value, trial.FIXED_TEXT_CAP)

    def test_batch_errors_terminate_worker_without_replaying_the_field(self):
        for wire, reason in [(b"", "header"), (b"\0" * 4, "empty"),
                             (b"\xff" * 4, "bound"), (b"\0\0\0\x05ab", "body")]:
            with self.subTest(reason=reason):
                worker = MagicMock()
                worker.stdin = io.BytesIO()
                worker.stdout = io.BytesIO(wire)
                worker.poll.return_value = None
                with patch.object(trial.subprocess, "Popen") as start:
                    start.return_value.__enter__.return_value = worker
                    with self.assertRaisesRegex(ValueError, "request 1:.*" + reason):
                        with trial.batch_renderer(Path("preview")) as render:
                            render(b"x", 1)
                start.assert_called_once()
                worker.kill.assert_called_once()

    def test_batch_rejects_unsolicited_output_at_shutdown(self):
        worker = MagicMock()
        worker.stdin = io.BytesIO()
        worker.stdout = io.BytesIO(b"extra")
        worker.poll.return_value = None
        with patch.object(trial.subprocess, "Popen") as start:
            start.return_value.__enter__.return_value = worker
            with self.assertRaisesRegex(ValueError, "unexpected trailing output"):
                with trial.batch_renderer(Path("preview")):
                    pass
        self.assertTrue(worker.stdin.closed)
        worker.kill.assert_called_once()

    def test_size_bound_worker_rejects_an_unsolicited_second_frame(self):
        case = self.case("01", "x" * (trial.FIXED_TEXT_CAP + 1))
        worker = MagicMock()
        worker.stdin = io.BytesIO()
        worker.stdout = io.BytesIO(b"\x00\x00\x00\x01x" * 2)
        worker.poll.return_value = None
        with patch.object(trial, "STEP_LIMIT", 0), patch.object(trial.subprocess, "Popen") as start:
            start.return_value.__enter__.return_value = worker
            with self.assertRaisesRegex(ValueError, "unexpected trailing output"):
                trial.run_trial([case], Path("preview"), b"", size_bound=True)
            self.assertEqual(start.call_args.args[0], [Path("preview"), "--batch-size-bound"])
        worker.kill.assert_called_once()


class StepSummaryExportTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.originals = self.root / "originals"

    def slot(self, number, native):
        folder = self.originals / f"slot-{number:02d}"
        folder.mkdir(parents=True)
        (folder / "ordinary.log").write_bytes(b"original")
        (folder / "native.stdout").write_bytes(native)

    def test_existing_summary_preserves_a_scalar_across_a_read_boundary(self):
        self.slot(1, b"")
        prefix = self.root / "existing.md"
        data = b"x" * (64 * 1024 - 1) + "🙂".encode("utf-8")
        prefix.write_bytes(data)
        output = self.root / "result"
        trial.export_summary(self.root / "unused", self.originals, output, prefix)
        expected = (data + b"\n\n# Cargo diagnostic previews\n\n## Case 01\n\n"
                    b"[Original log](../originals/slot-01/ordinary.log)\n\n"
                    b"Cargo produced no selectable compiler diagnostic.\n\n")
        for name in ("fixed.md", "destination-aware.md"):
            self.assertEqual((output / name).read_bytes(), expected)

    def test_size_and_invalid_tail_rejections_precede_rendering(self):
        self.slot(1, b"")
        prefix = self.root / "existing.md"
        incomplete = b"x" * (trial.STEP_LIMIT - 2) + b"\xf0\x9f"
        with patch.object(trial, "run_trial") as render:
            for name, data, message in (
                ("incomplete", incomplete, "existing summary must be UTF-8"),
                ("oversized", incomplete + b"!", "existing summary already exceeds the step byte limit"),
            ):
                with self.subTest(name=name):
                    prefix.write_bytes(data)
                    output = self.root / name
                    with self.assertRaises(trial.UsageError) as error:
                        trial.export_summary(self.root / "unused", self.originals, output, prefix)
                    self.assertEqual(str(error.exception), message)
                    self.assertFalse(output.exists())
        render.assert_not_called()

    def test_export_summary_rejects_existing_output_symlinks_nonregular_prefix_and_bad_caps(self):
        self.slot(1, b"")
        existing_out = self.root / "already-exists"
        existing_out.mkdir()
        bad_outputs = [self.originals, existing_out]
        broken_link = self.root / "broken-out"
        try:
            broken_link.symlink_to(self.root / "missing-target")
        except OSError as exc:
            # Unprivileged Windows runners without Developer Mode raise WinError 1314.
            if os.name != "nt" or getattr(exc, "winerror", None) != 1314:
                raise
        else:
            bad_outputs.append(broken_link)
        with patch.object(trial, "run_trial") as render:
            for bad_output in bad_outputs:
                with self.subTest(output=bad_output), self.assertRaises(trial.UsageError):
                    trial.export_summary(self.root / "unused", self.originals, bad_output)
            dir_prefix = self.root / "prefix-dir"
            dir_prefix.mkdir()
            with self.assertRaises(trial.UsageError):
                trial.export_summary(self.root / "unused", self.originals, self.root / "out1", dir_prefix)
            if os.name == "posix":
                fifo_prefix = self.root / "prefix-fifo"
                os.mkfifo(fifo_prefix)
                with self.assertRaises(trial.UsageError):
                    trial.export_summary(self.root / "unused", self.originals, self.root / "out2", fifo_prefix)
        render.assert_not_called()

        for bad_cap in (-1, True, False, 1 << 32):
            with self.subTest(cap=bad_cap):
                if bad_cap != (1 << 32):
                    with self.assertRaises(ValueError):
                        trial.render(Path("unused"), b"x", bad_cap)
                worker = MagicMock()
                worker.stdin = io.BytesIO()
                worker.stdout = io.BytesIO()
                worker.poll.return_value = None
                with patch.object(trial.subprocess, "Popen") as start:
                    start.return_value.__enter__.return_value = worker
                    with self.assertRaisesRegex(ValueError, "invalid preview byte cap"):
                        with trial.batch_renderer(Path("preview")) as render_field:
                            render_field(b"x", bad_cap)
                worker.kill.assert_called_once()

        # BrokenPipeError on stdin.close() during abort must not mask the original exception.
        worker = MagicMock()
        worker.stdin = MagicMock()
        worker.stdin.close.side_effect = BrokenPipeError("pipe closed")
        worker.stdout = io.BytesIO(b"")
        worker.poll.return_value = None
        with patch.object(trial.subprocess, "Popen") as start:
            start.return_value.__enter__.return_value = worker
            with self.assertRaisesRegex(ValueError, "incomplete batch response header"):
                with trial.batch_renderer(Path("preview")) as render_field:
                    render_field(b"x", 1)
        worker.kill.assert_called_once()
