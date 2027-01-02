"""Count the instructions of each case in dev/speed, and compare them with another revision.

Other work on the machine hardly changes this count, so it shows slowdowns that a clock
misses. Linux needs Valgrind. macOS counts with its own /usr/bin/time.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


REPO = Path(__file__).resolve().parent.parent
if sys.platform == "darwin":
    # The system adds a little to every run, so take long runs and the lowest of many.
    COUNTER, ENOUGH, ROUNDS = ["/usr/bin/time", "-l"], 80_000_000, 10
else:
    COUNTER, ENOUGH, ROUNDS = ["valgrind", "--tool=cachegrind", "--cache-sim=no",
                               "--cachegrind-out-file=/dev/null"], 0, 1
# One function in the table of cases, up to the next one or the end of its group.
FUNCTION = re.compile(r'^ {8}\("[^"]+", .*?(?=^ {8}\("|^ {4}\])', re.MULTILINE | re.DOTALL)


def parse_count(text):
    found = re.search(r"\bI\s+refs:\s+([\d,]+)|(\d+)\s+instructions retired", text)
    if not found:
        raise ValueError(f"no instruction count in {text!r}")
    count = int((found[1] or found[2]).replace(",", ""))
    # On macOS, each switch to another program adds about 10,000 instructions.
    switches = re.search(r"(\d+)\s+involuntary context switches", text)
    return count - 10_000 * int(switches[1]) if switches else count


def per_call(program, case):
    """Count N calls and 2N calls, over and over. Yield the cost of one call by the lowest counts.

    The difference leaves out the start of the program. For a wrong result, nothing comes.
    """
    def count(calls):
        command = [*COUNTER, program, "run", case, str(calls)]
        return parse_count(subprocess.run(command, capture_output=True, text=True, check=True).stderr)

    calls = 100
    try:
        while True:
            once, twice = count(calls), count(2 * calls)
            if twice - once >= ENOUGH:
                break
            calls = int(calls * min(10, 1.2 * ENOUGH / max(twice - once, 1)))
    except subprocess.CalledProcessError:
        return
    while True:
        yield (twice - once) / calls
        once, twice = min(once, count(calls)), min(twice, count(2 * calls))


def measure(program):
    """Return the instructions per call of each case, or None for a wrong result."""
    listed = subprocess.run([program, "list"], capture_output=True, text=True, check=True)
    cases = listed.stdout.split()
    counts = [per_call(program, case) for case in cases]
    with ThreadPoolExecutor(4) as pool:
        # A slow moment of the machine can outlast all runs of a case, but not all rounds.
        for _ in range(ROUNDS):
            lowest = list(pool.map(lambda count: next(count, None), counts))
    return dict(zip(cases, lowest))


def build(crate, target, *options):
    """Return the program, or None and the errors."""
    result = subprocess.run(
        ["cargo", "build", "--release", "--offline", "--features=reuse", *options,
         "--message-format=short", "--manifest-path", str(crate / "Cargo.toml"),
         "--target-dir", str(target)],
        capture_output=True, text=True)
    return None if result.returncode else str(target / "release/speed"), result.stderr


def leave_out(source, errors):
    """Blank each function that has an error. The others keep their line numbers."""
    bad = {int(line) for line in re.findall(r"cases\.rs:(\d+):\d+: error", errors)}

    def blank(function):
        first = source.count("\n", 0, function.start()) + 1
        size = function[0].count("\n")
        return "\n" * size if bad.intersection(range(first, first + size)) else function[0]

    return FUNCTION.sub(blank, source)


def measure_base(revision):
    """Measure the cases of this checkout with the library of another revision."""
    with tempfile.TemporaryDirectory(prefix="strfence-speed-") as scratch:
        tree, target = Path(scratch) / "tree", Path(scratch) / "target"
        worktree = ["git", "-C", str(REPO), "worktree"]
        subprocess.run([*worktree, "add", "--quiet", "--detach", str(tree), revision], check=True)
        try:
            crate = tree / "dev/speed"
            shutil.copytree(REPO / "dev/speed/src", crate / "src", dirs_exist_ok=True)
            shutil.copy(REPO / "dev/speed/Cargo.toml", crate)
            cases = crate / "src/cases.rs"
            while True:
                program, errors = build(crate, target)
                if program:
                    return measure(program)
                source = cases.read_text(encoding="utf-8")
                if leave_out(source, errors) == source:
                    sys.exit(f"Cannot build {revision}:\n{errors}")
                cases.write_text(leave_out(source, errors), encoding="utf-8")
        finally:
            subprocess.run([*worktree, "remove", "--force", str(tree)], check=True)


def is_slower(base, now):
    return now > base * 1.1 and now > base + 20


def table(now, base=None):
    """Return the Markdown table, and the cases that got slower."""
    if base is None:
        rows = [f"| `{case}` | {count:,.0f} |" for case, count in now.items()]
        return "\n".join(["| Case | Instructions |", "| --- | ---: |", *rows]), []
    rows, slower = ["| Case | Base | Now | Change |", "| --- | ---: | ---: | ---: |"], []
    for case, count in now.items():
        before = base.get(case)
        if before is None:
            rows.append(f"| `{case}` | | {count:,.0f} | new |")
            continue
        change = f"{(count / before - 1) * 100:+.1f} %"
        if is_slower(before, count):
            slower.append(case)
            change = f"**{change}**"
        rows.append(f"| `{case}` | {before:,.0f} | {count:,.0f} | {change} |")
    return "\n".join(rows), slower


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", metavar="REVISION",
                        help="Also measure this revision, and fail if a case needs over 10 %% "
                             "and over 20 instructions more than it did there.")
    args = parser.parse_args()
    if not shutil.which(COUNTER[0]):
        parser.error(f"{COUNTER[0]} is missing")
    program, errors = build(REPO / "dev/speed", REPO / "target/speed-count", "--locked")
    if not program:
        sys.exit(errors)
    now = measure(program)
    wrong = [case for case, count in now.items() if count is None]
    if wrong:
        sys.exit(f"Wrong result. Run {program} run {wrong[0]} 1")
    text, slower = table(now, measure_base(args.base) if args.base else None)
    print(text)
    if slower:
        print(f"\nSlower than {args.base}: {', '.join(slower)}")
    return 1 if slower else 0


if __name__ == "__main__":
    raise SystemExit(main())
