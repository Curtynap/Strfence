"""Select a compiler error or build a triage view from saved Cargo captures."""

import io
import json
import re
import sys
from pathlib import Path, PurePosixPath, PureWindowsPath


LOCKFILE_ERRORS = (
    re.compile(rb"error: cannot update the lock file (.+) because --locked was passed to prevent this"),
    re.compile(rb"error: the lock file (.+) needs to be updated but --locked was passed to prevent this"),
)
LOCKFILE_SUFFIX = re.compile(rb"(?:^|[/\\])Cargo\.lock$")
NO_LOCAL_PACKAGE = re.compile(
    rb"error: no matching package named `(?P<package>[^`\n]+)` found\n"
    rb"location searched: (?P<directory>[^\n]+)\nrequired by package `(?P<consumer>[^`\n]+)`(?:\n|$)"
)
MISSING_LOCAL_MANIFEST = re.compile(
    rb"error: failed to get `(?P<package>[^`\n]+)` as a dependency of package `(?P<consumer>[^`\n]+)`\n"
    rb"Caused by:\n  failed to load source for dependency `(?P=package)`\n"
    rb"Caused by:\n  Unable to update (?P<directory>[^\n]+)\n"
    rb"Caused by:\n  failed to read `(?P=directory)[/\\]Cargo\.toml`\n"
    rb"Caused by:\n  (?:No such file or directory \(os error 2\)|"
    rb"The system cannot find the (?:file|path) specified\. \(os error [23]\))$"
)
WS_MEMBER_RE = re.compile(rb"error: failed to load manifest for workspace member `(/[^`]+)`")
WS_MANIFEST_RE = re.compile(rb"referenced by workspace at `(/[^`]+)`")
WS_MISSING_RE = re.compile(rb"  failed to read `(/[^`]+)`")
WS_DEP_RE = re.compile(rb"  failed to load manifest for dependency `([A-Za-z0-9_-]+)`")


WORKSPACE_ERROR = b"error: failed to load manifest for workspace member "
WORKSPACE_BLOCK_BYTES = 16 * 1024
_CHUNK_BYTES = 32 * 1024


def first_rendered_error(lines):
    """Return the first rendered compiler error as UTF-8 bytes, if present."""
    decode = json.JSONDecoder().decode
    for line_number, line in enumerate(lines, 1):
        if not line.startswith(b"{"):
            continue
        try:
            record = decode(line.decode("utf-8"))
        except RecursionError as error:
            raise ValueError(f"Cargo JSON nesting exceeds the parser limit on line {line_number}") from error
        except (json.JSONDecodeError, UnicodeDecodeError) as error:
            raise ValueError(f"invalid Cargo JSON on line {line_number}") from error

        if record.get("reason") != "compiler-message":
            continue
        diagnostic = record.get("message")
        if not isinstance(diagnostic, dict) or diagnostic.get("level") != "error":
            continue
        rendered = diagnostic.get("rendered")
        if isinstance(rendered, str) and rendered:
            return rendered.encode("utf-8")
    return None


def _buffered_error_blocks(stream):
    """Scan a BufferedReader in 32 KiB chunks while keeping bounded peak allocations."""
    read_chunk = io.BufferedReader.read
    chunk_limit = WORKSPACE_BLOCK_BYTES + 1
    buf = b""
    pos = 0
    eof = False
    block = []
    workspace_remaining = None

    def fill():
        nonlocal buf, pos, eof
        if eof:
            return False
        data = read_chunk(stream, _CHUNK_BYTES)
        if not data:
            eof = True
            return False
        if pos < len(buf):
            buf = buf[pos:] + data
        else:
            buf = data
        pos = 0
        return True

    while True:
        # Fast-skip non-error lines when no block is active (or when current block is full/discarded).
        # Precondition: pos is at the start of a physical line.
        if not block or (workspace_remaining is not None and workspace_remaining < 0) or (workspace_remaining is None and len(block) >= 9):
            while len(buf) - pos < 7 and fill():
                pass
            if pos >= len(buf):
                if block:
                    yield block
                return
            if not buf.startswith(b"error: ", pos):
                while True:
                    idx = buf.find(b"\nerror: ", pos)
                    if idx != -1:
                        pos = idx + 1
                        break
                    # Keep at most 7 trailing bytes in case b"\nerror: " spans the chunk boundary.
                    if len(buf) - pos > 7:
                        pos = len(buf) - 7
                    if not fill():
                        if block:
                            yield block
                        return

        # Read the current physical line from buf/stream, draining oversized discarded lines.
        nl = buf.find(b"\n", pos)
        if nl != -1:
            raw = buf[pos:nl + 1]
            pos = nl + 1
        else:
            # Ensure we have at least chunk_limit bytes (or hit newline/EOF) to classify the line.
            raw = None
            while True:
                nl = buf.find(b"\n", pos)
                if nl != -1:
                    raw = buf[pos:nl + 1]
                    pos = nl + 1
                    break
                if len(buf) - pos >= chunk_limit:
                    break
                if not fill():
                    raw = buf[pos:]
                    pos = len(buf)
                    break
            if raw is None:
                # Physical line exceeds WORKSPACE_BLOCK_BYTES without a newline yet.
                prefix = buf[pos:pos + chunk_limit]
                if prefix.startswith(b"error: "):
                    keep_line = not prefix.startswith(WORKSPACE_ERROR)
                else:
                    keep_line = workspace_remaining is None and 0 < len(block) < 9
                if keep_line:
                    parts = [buf[pos:]]
                    pos = len(buf)
                    while fill():
                        nl = buf.find(b"\n", pos)
                        if nl != -1:
                            parts.append(buf[pos:nl + 1])
                            pos = nl + 1
                            break
                        parts.append(buf)
                        pos = len(buf)
                    raw = b"".join(parts)
                else:
                    raw = prefix
                    pos = len(buf)
                    while fill():
                        nl = buf.find(b"\n", pos)
                        if nl != -1:
                            pos = nl + 1
                            break
                        pos = len(buf)

        if not raw:
            break

        if raw.startswith(b"error: "):
            if block:
                yield block
            block = []
            workspace_remaining = WORKSPACE_BLOCK_BYTES if raw.startswith(WORKSPACE_ERROR) else None
        elif not block:
            continue

        if workspace_remaining is not None:
            if workspace_remaining < 0:
                continue
            workspace_remaining -= len(raw)
            if workspace_remaining < 0:
                # Keep an unrecognized workspace error so its valid prefix cannot be selected.
                block = [WORKSPACE_ERROR]
                continue
        elif len(block) >= 9:
            continue
        line = raw.rstrip(b"\r\n")
        if line:
            block.append(line)

    if block:
        yield block


def cargo_error_blocks(lines):
    """Preserve complete bounded workspace errors and the nine-line legacy prefix."""
    if type(lines) is io.BufferedReader:
        yield from _buffered_error_blocks(lines)
        return

    block = []
    workspace_remaining = None
    for raw in lines:
        if raw.startswith(b"error: "):
            if block:
                yield block
            block = []
            workspace_remaining = WORKSPACE_BLOCK_BYTES if raw.startswith(WORKSPACE_ERROR) else None
        elif not block:
            continue

        if workspace_remaining is not None:
            if workspace_remaining < 0:
                continue
            workspace_remaining -= len(raw)
            if workspace_remaining < 0:
                # Keep an unrecognized workspace error so its valid prefix cannot be selected.
                block = [WORKSPACE_ERROR]
                continue
        elif len(block) >= 9:
            continue
        line = raw.rstrip(b"\r\n")
        if line:
            block.append(line)
    if block:
        yield block


def quoted(value):
    return json.dumps(value.decode("utf-8", errors="backslashreplace"), ensure_ascii=True)


def workspace_dependency_view(block):
    if (len(block) < 8 or len(block) % 2 or any(line != b"Caused by:" for line in block[2::2])
            or block[-1] != b"  No such file or directory (os error 2)"):
        return None

    m_member = WS_MEMBER_RE.fullmatch(block[0])
    m_workspace = WS_MANIFEST_RE.fullmatch(block[1])
    m_missing = WS_MISSING_RE.fullmatch(block[-3])
    if not (m_member and m_workspace and m_missing):
        return None
    member_name, workspace_name, missing_name = m_member[1], m_workspace[1], m_missing[1]
    references = []
    for line in block[3:-4:2]:
        m_dep = WS_DEP_RE.fullmatch(line)
        if not m_dep:
            return None
        references.append(m_dep[1])
    try:
        paths = [name.decode("utf-8") for name in (member_name, workspace_name, missing_name)]
    except UnicodeDecodeError:
        return None
    if any(not path.isprintable() or str(PurePosixPath(path)) != path for path in paths):
        return None
    member, workspace, missing = map(PurePosixPath, paths)
    if (any(path.root != "/" or ".." in path.parts for path in (member, workspace, missing))
            or workspace.name != "Cargo.toml" or missing.name != "Cargo.toml"
            or workspace.parent not in member.parents or workspace.parent not in missing.parent.parents
            or missing.parent == member):
        return None
    chain = " -> ".join(quoted(name) for name in references)
    return (
        "Cargo could not read a local dependency manifest.\n"
        f"Workspace manifest: {quoted(workspace_name)}\n"
        f"Workspace member: {quoted(member_name)}\n"
        f"Dependency references reported by Cargo: {chain}\n"
        f"Missing manifest: {quoted(missing_name)}\n"
        "Check the declared dependency paths and package aliases along this chain. "
        "Restore the missing manifest if that path is intended, or correct the dependency path, "
        "then rerun the original Cargo command.\n"
    ).encode("utf-8")


def resolution_view(block):
    if block[0].startswith(WORKSPACE_ERROR):
        return workspace_dependency_view(block)
    for error in LOCKFILE_ERRORS:
        match = error.fullmatch(block[0])
        if match and LOCKFILE_SUFFIX.search(match[1]):
            return (
                "Cargo dependency resolution blocked by --locked\n"
                f"Reported lockfile: {quoted(match[1])}\n\n"
                "Reconcile and verify: compare the affected Cargo.toml files and this Cargo.lock with the intended "
                "dependency change, regenerate and review this lockfile only if intentional or correct an unexpected "
                "change in the manifest, then rerun the original Cargo command with --locked to verify.\n"
            ).encode("utf-8")

    evidence = b"\n".join(block)
    match = NO_LOCAL_PACKAGE.match(evidence) or MISSING_LOCAL_MANIFEST.fullmatch(evidence)
    if match is None:
        return None
    directory = match["directory"].decode("utf-8", errors="backslashreplace")
    if not (PurePosixPath(directory).is_absolute() or PureWindowsPath(directory).is_absolute()):
        return None
    return (
        f"Unresolved local Cargo dependency {quoted(match['package'])}\n"
        f"Required by {quoted(match['consumer'])}\n"
        f"Local directory searched: {quoted(match['directory'])}\n"
        "Check the path and package name in the consuming Cargo.toml, including any package alias. "
        "Confirm the local Cargo.toml declares the requested package. Point the dependency at the intended crate "
        "or restore that crate and its Cargo.toml at the configured path, then rerun the original Cargo command.\n"
    ).encode("utf-8")


def select_diagnostic(capture, triage_stderr=None):
    """Read saved capture paths and return a displayable diagnostic, or None."""
    with capture.open("rb") as lines:
        view = first_rendered_error(lines)
    if view is not None or triage_stderr is None:
        return view
    unrecognized = False
    workspace_match = False
    with triage_stderr.open("rb") as lines:
        for block in cargo_error_blocks(lines):
            candidate = resolution_view(block)
            if candidate is None:
                unrecognized = True
            else:
                if view is not None and view != candidate:
                    return None
                view = candidate
                workspace_match = block[0].startswith(WORKSPACE_ERROR)
    if workspace_match and unrecognized:
        return None
    return view


def write_selected(capture, triage_stderr, output):
    """Write the complete selected diagnostic and report whether selection succeeded."""
    try:
        view = select_diagnostic(capture, triage_stderr)
        if view is None:
            raise ValueError("no rendered compiler error found")
    except (OSError, ValueError) as error:
        print(f"{capture}: {error}. Inspect the saved Cargo captures.", file=sys.stderr)
        return False
    # This script also runs as a single copied file in isolated Python.
    while True:
        written = output.write(view)
        if type(written) is int and written == len(view):
            return True
        if written is None:
            raise BlockingIOError("selected diagnostic output would block")
        if type(written) is not int:
            if isinstance(written, bool) or not isinstance(written, int):
                raise OSError("selected diagnostic output did not return a byte count")
            written = int.__index__(written)
        if written == len(view):
            return True
        if not 0 < written < len(view):
            raise OSError("selected diagnostic output reported an invalid write count")
        view = memoryview(view)[written:]


def main():
    if len(sys.argv) == 2 and not sys.argv[1].startswith("-"):
        capture = Path(sys.argv[1])
        triage_stderr = None
    else:
        import argparse

        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("capture", type=Path, help="stdout captured from cargo check --message-format=json")
        parser.add_argument("--triage-stderr", type=Path, metavar="PATH", help="identify dependency resolution failures in saved stderr")
        args = parser.parse_args()
        capture, triage_stderr = args.capture, args.triage_stderr

    return 0 if write_selected(capture, triage_stderr, sys.stdout.buffer) else 1


if __name__ == "__main__":
    raise SystemExit(main())
