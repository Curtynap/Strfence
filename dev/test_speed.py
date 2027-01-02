"""Check how speed.py counts, compares and leaves out functions, without Valgrind or a build."""
from pathlib import Path
import re
import subprocess
import unittest
from unittest import mock

import speed
import speed_python

REPO = Path(__file__).resolve().parent.parent
CASES = (REPO / "dev/speed/src/cases.rs").read_text(encoding="utf-8")


def counter(per_call, start=1_000_000, noise=(0,)):
    """Stand in for a program under Valgrind, with some extra instructions in every run."""
    runs = []

    def run(command, **_):
        if command[-1] == "list":
            return subprocess.CompletedProcess(command, 0, "one\nwrong\ntwo\n", "")
        case, calls = command[-2], int(command[-1])
        if case == "wrong":
            raise subprocess.CalledProcessError(101, command)
        runs.append((case, calls))
        count = start + per_call * calls + noise[runs.count((case, calls)) % len(noise)]
        return subprocess.CompletedProcess(command, 0, "", f"==7== I refs:        {count:,}\n")

    return runs, mock.patch.object(speed.subprocess, "run", run)


class CountTests(unittest.TestCase):
    def test_counts_of_valgrind_and_of_macos_are_read(self):
        macos = ("        0.01 real         0.00 user         0.00 sys\n"
                 "                  70  voluntary context switches\n"
                 "                   3  involuntary context switches\n"
                 "            16195113  instructions retired\n"
                 "             5281437  cycles elapsed\n")
        for text, count in ((macos, 16_165_113), ("==7== I refs:        1,234,567\n", 1_234_567),
                            ("==7== I   refs:      98,765\n", 98_765)):
            with self.subTest(text=text):
                self.assertEqual(speed.parse_count(text), count)
        with self.assertRaises(ValueError):
            speed.parse_count("==7== Command: speed run refs 100\n")

    def test_exact_counts_need_one_run_of_n_and_one_of_2n_calls(self):
        runs, patched = counter(250)
        with patched, mock.patch.multiple(speed, ENOUGH=0, ROUNDS=1):
            self.assertEqual(speed.measure("speed"), {"one": 250, "wrong": None, "two": 250})
        self.assertEqual(sorted(runs), [("one", 100), ("one", 200), ("two", 100), ("two", 200)])

    def test_noise_needs_enough_calls_and_the_lowest_of_many_rounds(self):
        runs, patched = counter(250, noise=(90_000, 5_000, 400_000, 0, 30_000))
        with patched, mock.patch.multiple(speed, ENOUGH=10_000_000, ROUNDS=5):
            self.assertEqual(speed.measure("speed"), {"one": 250, "wrong": None, "two": 250})
        for first in range(len(runs) - 16, len(runs), 4):
            self.assertEqual(sorted(case for case, _ in runs[first:first + 4]), ["one", "one", "two", "two"])
        self.assertGreaterEqual(250 * min(calls for _, calls in runs[-16:]), 10_000_000)

    def test_freed_memory_is_reused_for_counts_but_not_for_times(self):
        with mock.patch.object(speed.subprocess, "run") as run:
            speed.build(Path("dev/speed"), Path("target"))
        self.assertIn("--features=reuse", run.call_args[0][0])
        manifest = (REPO / "dev/speed/Cargo.toml").read_text(encoding="utf-8")
        self.assertNotRegex(manifest, r"(?m)^default\b")


class ComparisonTests(unittest.TestCase):
    def test_slower_means_over_ten_percent_and_over_twenty_instructions(self):
        for base, now, slower in ((1000, 1100, False), (1000, 1101, True), (100, 120, False),
                                  (100, 121, True), (10, 30, False), (10, 31, True),
                                  (50_000, 54_000, False), (1000, 400, False)):
            with self.subTest(base=base, now=now):
                self.assertIs(speed.is_slower(base, now), slower)

    def test_the_table_marks_slower_cases_and_names_those_the_base_cannot_run(self):
        now = {"same": 99.6, "slower": 2500.0, "faster": 900.0, "missing": 50.0, "wrong": 1234.0}
        text, slower = speed.table(now, {"same": 100.0, "slower": 2000.0, "faster": 1000.0, "wrong": None})
        self.assertEqual(slower, ["slower"])
        self.assertEqual(text.splitlines()[2:], [
            "| `same` | 100 | 100 | -0.4 % |",
            "| `slower` | 2,000 | 2,500 | **+25.0 %** |",
            "| `faster` | 1,000 | 900 | -10.0 % |",
            "| `missing` | | 50 | new |",
            "| `wrong` | | 1,234 | new |",
        ])
        self.assertEqual(speed.table({"only": 1234.5})[0].splitlines()[2:], ["| `only` | 1,234 |"])


class OlderLibraryTests(unittest.TestCase):
    def test_only_the_function_with_an_error_is_left_out(self):
        lines = CASES.splitlines()
        first = lines.index('        ("StreamChunker", |t, _| {') + 1
        last = lines.index("        }),", first) + 1
        for line in (first, last - 2, last):
            with self.subTest(line=line):
                errors = f"src/cases.rs:{line}:36: error[E0433]: cannot find `stream` in `strfence`\n"
                reduced = speed.leave_out(CASES, errors).splitlines()
                self.assertEqual(reduced[first - 1:last], [""] * (last - first + 1))
                self.assertEqual(reduced[:first - 1] + reduced[last:], lines[:first - 1] + lines[last:])

    def test_an_error_elsewhere_leaves_the_table_as_it_is(self):
        errors = "src/main.rs:90:1: error: x\nsrc\\cases.rs:60:9: warning: y\nsrc/cases.rs:1:1: error: z\n"
        self.assertEqual(speed.leave_out(CASES, errors), CASES)

    def test_the_library_is_only_used_where_it_can_be_left_out(self):
        count = CASES.count("\n")
        rest = speed.leave_out(CASES, "".join(f"src/cases.rs:{n}:1: error: x\n" for n in range(1, count)))
        self.assertEqual(rest.count("\n"), count)
        self.assertNotRegex(rest, r"\bstrfence::|\bstrfence_(?!ffi as)")


class PythonPackageTests(unittest.TestCase):
    def test_every_call_gets_a_new_string_and_the_lowest_round_counts(self):
        seen = []
        ticks = iter([0, 8000, 0, 4000, 0, 6000, 0, 4400, 0, 9000])
        self.assertEqual(speed_python.cost(lambda: next(ticks), seen.append, "né ", 20), 1)
        self.assertEqual({len(text) for text in seen}, {20})
        self.assertEqual(len({id(text) for text in seen}), 5 * 4000)

    def test_plain_python_cuts_at_bytes_and_closes_a_code_block(self):
        self.assertEqual(speed_python.cut("a" + "é" * 200), "a" + "é" * 127)
        self.assertEqual(speed_python.cut_and_close("```\n" + "a" * 300)[-5:], "a\n```")
        self.assertEqual(speed_python.cut_and_close("```\na\n```\nb"), "```\na\n```\nb")


class WorkflowTests(unittest.TestCase):
    def test_the_speed_workflow_is_safe_for_pull_requests_from_forks(self):
        workflow, ci = ((REPO / ".github/workflows" / name).read_text(encoding="utf-8")
                        for name in ("speed.yml", "ci.yml"))
        actions = re.compile(r"uses: (\S+@\S+)")
        self.assertLessEqual(set(actions.findall(workflow)), set(actions.findall(ci)))
        self.assertIn("\npermissions:\n  contents: read\n", workflow)
        self.assertNotRegex(workflow, r"pull_request_target|secrets|: write")
        self.assertEqual(workflow.count("actions/checkout@"), workflow.count("persist-credentials: false"))
        self.assertEqual(workflow.count("runs-on:"), workflow.count("timeout-minutes:"))


if __name__ == "__main__":
    unittest.main()
