"""Compare diagnostic policies for a local GitHub Actions step-summary file."""

import argparse
from contextlib import contextmanager
from functools import partial
import json
from pathlib import Path
import re
import struct
import subprocess
import sys
from typing import NamedTuple
from urllib.parse import quote

from cargo_diagnostic import first_rendered_error


STEP_LIMIT = 1024 * 1024
FIXED_TEXT_CAP = 4 * 1024
HEADER = b"# Cargo diagnostic previews\n\n"
NO_DIAGNOSTIC = b"Cargo produced no selectable compiler diagnostic.\n\n"
READ_ORIGINAL = b"Read the complete diagnostic in the original log.\n\n"

# Either message fills the same reserved space before any capture is opened.
assert len(NO_DIAGNOSTIC) == len(READ_ORIGINAL)


class Case(NamedTuple):
    slot: str
    reference: bytes
    capture: Path

    def read_diagnostic(self):
        with self.capture.open("rb") as lines:
            return first_rendered_error(lines)


def load_cases(originals):
    cases = []
    for folder in sorted(originals.iterdir()):
        if not re.fullmatch(r"slot-[0-9]+", folder.name):
            continue
        original = folder / "ordinary.log"
        if not original.is_file():
            raise ValueError(f"Missing original log for {folder.name}")
        target = quote(original.relative_to(originals.parent).as_posix(), safe="/")
        # The output directory is a sibling of originals for stable relative links.
        title = folder.name.split("-", 1)[1]
        reference = f"## Case {title}\n\n[Original log](../{target})\n\n".encode("utf-8")
        cases.append(Case(title, reference, folder / "native.stdout"))
    if not cases:
        raise ValueError("No slot directories found")
    return cases


def render(preview, diagnostic, cap, *, cwd=None):
    if type(cap) is not int or cap < 0:
        raise ValueError(f"invalid preview byte cap {cap!r}")
    result = subprocess.run(
        [preview, "--max-bytes", str(cap)],
        input=diagnostic,
        cwd=cwd,
        capture_output=True,
        check=True,
    )
    return markdown_report(result.stdout)


def markdown_report(output):
    # Indented Markdown keeps program output literal, including backticks and HTML.
    return b"".join(b"    " + line + b"\n" for line in output.splitlines()) + b"\n"


@contextmanager
def batch_renderer(preview, *, size_bound=False, stderr=None, cwd=None):
    option = "--batch-size-bound" if size_bound else "--batch"
    with subprocess.Popen([preview, option], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=stderr, cwd=cwd) as worker:
        request = 0

        def render_field(diagnostic, cap):
            nonlocal request
            request += 1
            if len(diagnostic) > 1024 * 1024:
                raise ValueError(f"preview request {request}: diagnostic exceeds the 1048576-byte input limit")
            if type(cap) is not int or not 0 <= cap <= 0xFFFFFFFF:
                raise ValueError(f"preview request {request}: invalid preview byte cap {cap!r}")
            worker.stdin.write(struct.pack(">II", len(diagnostic), cap))
            worker.stdin.write(diagnostic)
            worker.stdin.flush()
            header = worker.stdout.read(4)
            if len(header) != 4:
                raise ValueError(f"preview request {request}: incomplete batch response header")
            length, = struct.unpack(">I", header)
            if length == 0:
                raise ValueError(f"preview request {request}: empty batch response")
            # A Rust debug escape is at most ten bytes per scalar, plus up to
            # 128 bytes for the report labels and numbers.
            if length > 10 * min(len(diagnostic), cap) + 128:
                raise ValueError(f"preview request {request}: response exceeds the escaped-field bound")
            report = worker.stdout.read(length)
            if len(report) != length:
                raise ValueError(f"preview request {request}: incomplete batch response body")
            return markdown_report(report)

        try:
            yield render_field
            try:
                worker.stdin.close()
            except BrokenPipeError:
                pass
            if worker.stdout.read(1):
                raise ValueError("unexpected trailing output from batch preview")
            status = worker.wait()
            if status:
                raise subprocess.CalledProcessError(status, worker.args)
        finally:
            if worker.poll() is None:
                worker.kill()
            try:
                worker.stdin.close()
            except BrokenPipeError:
                pass


def run_trial(cases, preview, existing, *, batch=False, size_bound=False, stderr=None, cwd=None):
    if batch or size_bound:
        with batch_renderer(preview, size_bound=size_bound, stderr=stderr, cwd=cwd) as render_field:
            return assemble_summary(cases, render_field, existing, size_bound=size_bound)
    render_field = partial(render, preview) if cwd is None else partial(render, preview, cwd=cwd)
    return assemble_summary(cases, render_field, existing)


def assemble_summary(cases, render_field, existing, *, size_bound=False):
    if type(existing) is bytes:
        prefix = existing
    else:
        # A caller-supplied mutable prefix must be captured before the first renderer call.
        prefix = bytes(existing)
    existing_bytes = len(prefix)
    header_parts = [prefix, b"\n\n" + HEADER] if prefix else [HEADER]
    header_size = sum(map(len, header_parts))
    bounded_sections = [case.reference + NO_DIAGNOSTIC for case in cases]
    # Reserve every original-log reference before spending space on a diagnostic.
    bounded_size = header_size + sum(map(len, bounded_sections))
    fixed_size = header_size
    fixed_parts = header_parts.copy()
    fixed_truncated = []
    selector_fallback = []
    included = []
    budget_fallback = []
    for index, case in enumerate(cases):
        diagnostic = case.read_diagnostic()
        fallback = bounded_sections[index]
        if diagnostic is None:
            selector_fallback.append(case.slot)
            fixed = fallback
        else:
            report = render_field(diagnostic, FIXED_TEXT_CAP)
            fixed = case.reference + report
            truncated = len(diagnostic) > FIXED_TEXT_CAP
            # Replacing the fallback releases its text, while every link stays reserved.
            report_budget = STEP_LIMIT - bounded_size + len(NO_DIAGNOSTIC)
            if truncated:
                fixed_truncated.append(case.slot)
                # The first request validated all bytes. Only the size-bound renderer
                # promises its full report is at least as long as the field. Markdown
                # indentation cannot shorten it. At equality, render and measure.
                if size_bound and len(diagnostic) > report_budget:
                    report = None
                else:
                    report = render_field(diagnostic, len(diagnostic))
            if bounded_size <= STEP_LIMIT and report is not None and len(report) <= report_budget:
                bounded_sections[index] = case.reference + report if truncated else fixed
                bounded_size += len(report) - len(NO_DIAGNOSTIC)
                included.append(case.slot)
            else:
                bounded_sections[index] = case.reference + READ_ORIGINAL
                budget_fallback.append(case.slot)
        fixed_size += len(fixed)
        if fixed_size <= STEP_LIMIT:
            fixed_parts.append(fixed)
        else:
            fixed_parts.clear()

    fixed_file = b"".join(fixed_parts) if fixed_size <= STEP_LIMIT else None
    if bounded_size > STEP_LIMIT:
        bounded_file = None
    elif fixed_file is not None and not fixed_truncated and not budget_fallback:
        # Both policies selected the same sections. The resulting bytes are immutable.
        bounded_file = fixed_file
    else:
        bounded_file = b"".join([*header_parts, *bounded_sections])
    stats = {
        "destination_limit_bytes": STEP_LIMIT,
        "existing_bytes": existing_bytes,
        "cases": len(cases),
        "selector_fallback_slots": selector_fallback,
        "fixed": {
            "encoded_file_bytes": fixed_size,
            "fits": fixed_file is not None,
            "truncated_slots": fixed_truncated,
        },
        "destination_aware": {
            "encoded_file_bytes": len(bounded_file) if bounded_file is not None else None,
            "fits": bounded_file is not None,
            "complete_slots": included,
            "budget_fallback_slots": budget_fallback,
        },
    }
    return stats, fixed_file, bounded_file


def argument_parser(prog=None):
    parser = argparse.ArgumentParser(description=__doc__, prog=prog)
    parser.add_argument("--preview", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--batch-preview", action="store_true",
                      help="reuse a diagnostic_preview process that supports --batch")
    mode.add_argument("--batch-size-bound", action="store_true",
                      help="use a renderer advertising --batch-size-bound to skip full reports that cannot fit")
    parser.add_argument("--originals", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--existing-summary", type=Path)
    return parser


class UsageError(ValueError):
    """Options cannot describe a supported export."""


def export_summary(preview, originals, output, existing_summary=None, *, batch=False, size_bound=False,
                   stderr=None, cwd=None):
    """Validate one independent export, write its files and return the serialized results."""
    originals = originals.resolve()
    if output.is_symlink():
        raise UsageError("--output must be a new directory alongside --originals")
    output = output.resolve()
    if output.parent != originals.parent or output == originals or output.exists():
        raise UsageError("--output must be a new directory alongside --originals")
    cases = load_cases(originals)
    existing = b""
    if existing_summary is not None:
        if existing_summary.exists() and not existing_summary.is_file():
            raise UsageError("existing summary must be a regular file")
        with existing_summary.open("rb") as prefix:
            existing = prefix.read(STEP_LIMIT + 1)
        if len(existing) > STEP_LIMIT:
            raise UsageError("existing summary already exceeds the step byte limit")
        try:
            existing.decode("utf-8")
        except UnicodeDecodeError:
            raise UsageError("existing summary must be UTF-8") from None
    results, fixed, bounded = run_trial(cases, preview.resolve(), existing, batch=batch,
                                       size_bound=size_bound, stderr=stderr, cwd=cwd)
    output.mkdir()
    for name, payload in (("fixed.md", fixed), ("destination-aware.md", bounded)):
        if payload is not None:
            (output / name).write_bytes(payload)
    serialized = json.dumps(results, indent=2) + "\n"
    (output / "results.json").write_text(serialized, encoding="utf-8")
    return serialized


def main():
    parser = argument_parser()
    args = parser.parse_args()
    try:
        result = export_summary(args.preview, args.originals, args.output, args.existing_summary,
                                batch=args.batch_preview, size_bound=args.batch_size_bound)
    except UsageError as error:
        parser.error(str(error))
    sys.stdout.write(result)


if __name__ == "__main__":
    main()
