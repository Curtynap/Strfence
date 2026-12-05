"""Select and render saved Cargo captures in input order."""
import argparse
import os
from pathlib import Path
import subprocess
import sys

from cargo_diagnostic import write_selected


DEFAULT_PREVIEW_BYTES = 4096


def framed_cap(value):
    """Return a u32 cap, or leave validation of this exact argument to single-field mode."""
    if value is None:
        return DEFAULT_PREVIEW_BYTES
    digits = value.removeprefix("+")
    if not digits.isascii() or not digits.isdecimal():
        return None
    digits = digits.lstrip("0") or "0"
    if len(digits) <= 10:
        cap = int(digits)
        if cap <= 0xffffffff:
            return cap
    return None


def write_report(report):
    """Deliver each byte once, without leaving failed writes in Python's stdout buffer."""
    fd = sys.stdout.fileno()
    remaining = memoryview(report)
    try:
        while remaining:
            written = os.write(fd, remaining)
            if not written:
                raise OSError("failed to write whole buffer")
            remaining = remaining[written:]
    except OSError as error:
        if os.name == "posix" and error.errno is not None:
            raise OSError(f"{error.strerror} (os error {error.errno})") from error
        raise


def _wrap_launch_error(executable, error):
    if not error.filename and str(executable) not in str(error):
        message = f"{executable}: {error}"
        try:
            return type(error)(message)
        except TypeError:
            return OSError(message)
    return None


def _run_renderer(command, *, stdin):
    try:
        return subprocess.run(command, stdin=stdin).returncode
    except OSError as error:
        wrapped = _wrap_launch_error(command[0], error)
        if wrapped is not None:
            raise wrapped from error
        raise


def _spawn_batch_worker(executable):
    try:
        return subprocess.Popen([executable, "--batch"], stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE)
    except OSError as error:
        wrapped = _wrap_launch_error(executable, error)
        if wrapped is not None:
            raise wrapped from error
        raise


class BatchPreview:
    """Keep one framed renderer for small fields and discard it on a failed request."""

    def __init__(self, command, cap):
        self.command = command
        self.cap = cap
        self.worker = None

    def __enter__(self):
        return self

    def __exit__(self, exc_type, _exc, _tb):
        self.close(abort=exc_type is not None)

    def close(self, *, abort=False):
        worker, self.worker = self.worker, None
        if worker is None:
            return 0
        with worker:
            try:
                if abort:
                    worker.kill()
                try:
                    worker.stdin.close()
                except BrokenPipeError:
                    pass
                if not abort and worker.stdout.read(1):
                    print("unexpected trailing output from batch preview", file=sys.stderr)
                    return 1
                return worker.wait()
            finally:
                if worker.poll() is None:
                    worker.kill()

    def render(self, saved, *, max_bytes=None):
        command, cap = self.command, self.cap
        if max_bytes is not None:
            command = [command[0], "--max-bytes", max_bytes]
            cap = framed_cap(max_bytes)
        # Limit both the request copy here and the Rust worker's retained buffers.
        field = saved.read(DEFAULT_PREVIEW_BYTES + 1) if cap is not None else None
        if field is None or len(field) > DEFAULT_PREVIEW_BYTES:
            # The single-field renderer owns native usize limits and argument errors.
            previous_status = self.close()
            if field is not None:
                saved.seek(0)
                # A buffered seek can move only the stream cursor. The child inherits the OS offset.
                os.lseek(saved.fileno(), 0, os.SEEK_SET)
            status = _run_renderer(command, stdin=saved)
            return previous_status or status
        if self.worker is None:
            self.worker = _spawn_batch_worker(self.command[0])
        try:
            self.worker.stdin.write(len(field).to_bytes(4, "big") + cap.to_bytes(4, "big") + field)
            self.worker.stdin.flush()
            header = self.worker.stdout.read(4)
            if not header and self.close():
                return 1  # The renderer reported this field's error on its own stderr.
            if len(header) != 4:
                raise OSError("incomplete batch preview response header")
            length = int.from_bytes(header, "big")
            # Rust debug escapes use at most ten bytes per input scalar, plus the report labels.
            if not 0 < length <= 10 * min(len(field), cap) + 128:
                raise OSError("invalid batch preview response length")
            report = self.worker.stdout.read(length)
            if len(report) != length:
                raise OSError("incomplete batch preview response body")
        except BrokenPipeError:
            if self.close():
                return 1
            raise
        except BaseException:
            self.close(abort=True)
            raise
        write_report(report)
        return 0


def preview_parser(*, build=False):
    description = "Build the checkout's preview renderer and display saved Cargo captures." if build else __doc__
    parser = argparse.ArgumentParser(description=description)
    if not build:
        parser.add_argument("--renderer", required=True, type=Path, help="prepared diagnostic_preview executable")
    parser.add_argument("--output-dir", required=True, type=Path, help="new directory for numbered .diagnostic files")
    parser.add_argument("--max-bytes", metavar="BYTES", help="default byte cap for selected fields")
    parser.add_argument("--capture-max-bytes", action="append", nargs=2, default=[],
                        metavar=("CAPTURE", "BYTES"), help="override the byte cap for every occurrence of CAPTURE")
    parser.add_argument("--batch-preview", action="store_true",
                        help="reuse a diagnostic_preview supporting --batch for complete fields up to 4096 bytes")
    parser.add_argument("--triage-stderr", action="append", nargs=2, type=Path, default=[],
                        metavar=("CAPTURE", "STDERR"), help="use this fallback for every occurrence of CAPTURE")
    parser.add_argument("captures", nargs="+", type=Path)
    return parser


class _WindowsCaptureBindings(dict):
    """Look up a CLI binding by the enrolled spelling, including case."""

    def get(self, path, default=None):
        return super().get(str(path), default)


def _windows_capture_bindings(captures, options):
    # WindowsPath equality folds case even in a case-sensitive directory.
    spellings = {key: {} for key, _ in options}
    for capture in captures:
        names = spellings.get(capture)
        if names is not None:
            names[str(capture)] = capture

    if all(len(spellings[key]) == 1 and str(key) in spellings[key] for key, _ in options):
        return dict(options) if len(spellings) == len(options) else None

    result = _WindowsCaptureBindings()
    for key, value in options:
        matched = False
        for name, capture in spellings[key].items():
            if name != str(key):
                try:
                    if not os.path.samefile(key, capture):
                        continue
                except OSError:
                    continue  # A different spelling needs a verified file identity.
            if name in result:
                return None
            result[name] = value
            matched = True
        if not matched:
            return None
    return result


def _capture_bindings(parser, flag, captures, capture_set, options):
    if options and os.name == "nt":
        result = _windows_capture_bindings(captures, options)
    else:
        result = dict(options)
        if len(result) != len(options) or not result.keys() <= capture_set:
            result = None
    if result is None:
        parser.error(f"each {flag} must identify a distinct input capture")
    return result


def main(*, built_renderer=None):
    parser = preview_parser(build=built_renderer is not None)
    args = parser.parse_args()
    if built_renderer is not None:
        args.renderer = built_renderer
    capture_set = set(args.captures)
    fallbacks = _capture_bindings(parser, "--triage-stderr", args.captures, capture_set, args.triage_stderr)
    limits = _capture_bindings(parser, "--capture-max-bytes", args.captures, capture_set,
                               [(Path(capture), limit) for capture, limit in args.capture_max_bytes])
    try:
        root = args.output_dir.resolve()
        for source in (*args.captures, *fallbacks.values(), args.renderer):
            path = source.resolve()
            if root == path or root in path.parents:
                parser.error("output directory must be separate from capture, stderr and renderer paths")
        args.output_dir.mkdir(mode=0o700)
    except (OSError, RuntimeError) as error:
        print(error, file=sys.stderr)
        return 1

    command = [args.renderer.absolute()]
    if args.max_bytes is not None:
        command.extend(("--max-bytes", args.max_bytes))
    cap = framed_cap(args.max_bytes) if args.batch_preview else None
    batch = BatchPreview(command, cap) if args.batch_preview and (cap is not None or limits) else None
    try:
        status = render_captures(args, fallbacks, command, batch, limits)
    finally:
        renderer_status = batch.close() if batch is not None else 0
    return int(bool(status or renderer_status))


def render_captures(args, fallbacks, command, batch, limits=None):
    status = 0
    for number, capture in enumerate(args.captures, 1):
        destination = args.output_dir / f"{number:04d}.diagnostic"
        try:
            fd = os.open(destination, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            try:
                saved = os.fdopen(fd, "wb")
            except BaseException:
                os.close(fd)
                destination.unlink(missing_ok=True)
                raise
            try:
                with saved:
                    selected = write_selected(capture, fallbacks.get(capture), saved)
            except OSError:
                destination.unlink(missing_ok=True)
                raise
            if not selected:
                status = 1
                continue
            with destination.open("rb") as saved:
                limit = limits.get(capture) if limits else None
                if batch is not None:
                    code = batch.render(saved) if limit is None else batch.render(saved, max_bytes=limit)
                else:
                    single = command if limit is None else [command[0], "--max-bytes", limit]
                    code = _run_renderer(single, stdin=saved)
                if code:
                    status = 1
        except OSError as error:
            print(error, file=sys.stderr)
            status = 1
    return status


if __name__ == "__main__":
    raise SystemExit(main())
