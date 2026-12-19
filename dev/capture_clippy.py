"""Tee Cargo's JSON stdout to a new file and render ordinary diagnostics live.

Run Clippy with --message-format=json and leave its stderr attached to the
ordinary log. Enable pipefail to surface failures in either command. Read
Bash PIPESTATUS immediately after the pipeline for the individual statuses.
For CI, use --check-only without an output path. This enforces --deny-warnings
and discards both streams. Redirect the Cargo process's stderr separately.
"""

import json
import os
import re
import sys

UNCONFIRMED_BUILD = 3
DENIED_WARNINGS = 4

_PUNCTUATION = re.compile(r'\s*([{},:])\s*')
_DUPLICATE_FIELDS = object()
# Retaining pairs for every nested object saves decoding work but costs
# extra memory on large diagnostics. Limit that representation per line.
_PAIR_LIMIT = 4096


def _checked_object(pairs):
    """Keep normal last-value rendering and remember ambiguous policy fields."""
    record = dict(pairs)
    if len(record) != len(pairs):
        record[_DUPLICATE_FIELDS] = pairs
    return record


def _ambiguous_diagnostic(record):
    pairs = record.get(_DUPLICATE_FIELDS)
    if pairs:
        reasons = [value for key, value in pairs if key == "reason"]
        if "compiler-message" in reasons and len(reasons) != 1:
            return True
    if record.get("reason") != "compiler-message":
        return False
    if pairs and sum(key == "message" for key, _ in pairs) != 1:
        return True
    message = record.get("message")
    if not isinstance(message, dict):
        return True
    level = message.get("level")
    if not isinstance(level, str) or not level.strip():
        return True
    fields = message.get(_DUPLICATE_FIELDS)
    return fields is not None and sum(key == "level" for key, _ in fields) != 1


def _damaged_diagnostic(line):
    """Recognize direct Cargo fields in a broken line without treating macro text as a warning."""
    text = line.decode("utf-8-sig", errors="replace")
    decode = json.JSONDecoder().raw_decode
    token = _PUNCTUATION.match(text)
    while token and token[1] == "{":
        diagnostic = payload = False
        while token and token[1] in ("{", ","):
            try:
                key, end = decode(text, token.end())
                colon = _PUNCTUATION.match(text, end)
                if not colon or colon[1] != ":":
                    return False
                if key in ("package_id", "message"):
                    payload = True
                    if diagnostic:
                        return True
                # Decode each value as a whole so nested objects and quoted
                # diagnostic examples cannot supply top-level evidence.
                value, end = decode(text, colon.end())
            except (ValueError, RecursionError):
                return False
            if key == "reason" and value == "compiler-message":
                diagnostic = True
                if payload:
                    return True
            token = _PUNCTUATION.match(text, end)
        if not token or token[1] != "}":
            return False
        # Two records may have been joined by a missing newline.
        token = _PUNCTUATION.match(text, token.end())
    return False


def _reject_non_json_number(token):
    raise ValueError(f"Invalid JSON number {token}")


def write_all(stream, data):
    """A binary stream may accept only part of a record, including on a blocking pipe."""
    while True:
        written = stream.write(data)
        if written is None:
            raise BlockingIOError("capture stream would block")
        if type(written) is not int:
            if isinstance(written, bool) or not isinstance(written, int):
                raise OSError("capture stream did not return a byte count")
            written = int.__index__(written)
        if written == len(data):
            return
        if not 0 < written < len(data):
            raise OSError("capture stream reported an invalid write count")
        data = memoryview(data)[written:]


def capture(lines, native, ordinary, *, check_build_finished=False):
    """Preserve the original unchecked and terminal-only library results."""
    status = capture_status(lines, native, ordinary, check_build_finished=check_build_finished)
    if check_build_finished:
        return status == 0


def capture_status(lines, native, ordinary, *, check_build_finished=False, deny_warnings=False):
    """Drain both streams before reporting a missing terminal or a warning-policy failure."""
    check_build_finished = check_build_finished or deny_warnings
    hook = _checked_object if deny_warnings else None
    decode = json.JSONDecoder(object_pairs_hook=tuple if deny_warnings else None).decode
    decode_large = json.JSONDecoder(object_pairs_hook=hook).decode if deny_warnings else decode
    record = None
    terminals = 0
    saw_error = False
    saw_warning = False
    ambiguous = False
    for line in lines:
        write_all(native, line)
        try:
            # Cargo emits UTF-8 objects. Two leading ASCII characters exclude
            # a BOM and UTF-16/32; json.loads retains detection for other input.
            if line.startswith(b'{"'):
                parse = decode if len(line) <= _PAIR_LIMIT else decode_large
                record = parse(line.decode("utf-8", errors="surrogatepass"))
            else:
                record = json.loads(line, object_pairs_hook=hook)
        except (UnicodeDecodeError, ValueError):
            record = None
            if deny_warnings and _damaged_diagnostic(line):
                ambiguous = True
        # JSON arrays stay lists. Only objects decoded as tuples need
        # conversion, and only these two scopes drive policy or rendering.
        if isinstance(record, tuple):
            record = _checked_object(record)
            if record.get("reason") == "compiler-message" and isinstance(record.get("message"), tuple):
                record["message"] = _checked_object(record["message"])
        if isinstance(record, dict):
            if deny_warnings and _ambiguous_diagnostic(record):
                ambiguous = True
            reason = record.get("reason")
            if reason in ("compiler-artifact", "build-script-executed"):
                continue
            if reason == "build-finished":
                terminals += 1
                continue
            if reason == "compiler-message":
                message = record.get("message")
                if isinstance(message, dict):
                    if check_build_finished and message.get("level") == "error":
                        saw_error = True
                    if deny_warnings and message.get("level") == "warning":
                        saw_warning = True
                    rendered = message.get("rendered")
                    if isinstance(rendered, str) and rendered:
                        line = rendered.encode("utf-8")
        write_all(ordinary, line)
        ordinary.flush()

    if check_build_finished:
        if not (terminals == 1 and not saw_error and not ambiguous
                and isinstance(record, dict) and record.get("reason") == "build-finished"
                and record.get("success") is True and line.endswith(b"\n")):
            return UNCONFIRMED_BUILD
        # CI requires a complete UTF-8 Cargo record. Recheck only this final line
        # because a dict discards duplicate status keys.
        try:
            fields = json.loads(line.decode("utf-8"), object_pairs_hook=list, parse_constant=_reject_non_json_number)
        except ValueError:
            return UNCONFIRMED_BUILD
        keys = [key for key, _ in fields]
        if keys.count("reason") != 1 or keys.count("success") != 1:
            return UNCONFIRMED_BUILD
        if saw_warning:
            return DENIED_WARNINGS
    return 0


def main():
    if sys.argv[1:] == ["--check-only"]:
        # CI needs the strict result without persisting either output stream.
        with open(os.devnull, "wb") as sink:
            return capture_status(sys.stdin.buffer, sink, sink, deny_warnings=True)
    check_finished = False
    deny_warnings = False
    if len(sys.argv) == 2 and not sys.argv[1].startswith("-"):
        output = sys.argv[1]
    elif (len(sys.argv) == 3 and sys.argv[1] in ("--check-build-finished", "--deny-warnings")
          and not sys.argv[2].startswith("-")):
        output = sys.argv[2]
        check_finished = True
        deny_warnings = sys.argv[1] == "--deny-warnings"
    else:
        import argparse

        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("output", help="new file for the complete native stream")
        parser.add_argument("--check-build-finished", action="store_true",
                            help="exit 3 unless the capture has no compiler error and ends with its sole successful UTF-8 Cargo build-finished line")
        parser.add_argument("--deny-warnings", action="store_true",
                            help="also check build completion and exit 4 for a confirmed build with compiler warnings")
        args = parser.parse_args()
        output, check_finished = args.output, args.check_build_finished
        deny_warnings = args.deny_warnings

    with open(output, "xb", buffering=65536) as native:
        return capture_status(sys.stdin.buffer, native, sys.stdout.buffer,
                              check_build_finished=check_finished, deny_warnings=deny_warnings)


if __name__ == "__main__":
    sys.exit(main())
