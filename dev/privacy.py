"""Check local sources, a Git tree or release archives without logging private text."""

import argparse
from functools import lru_cache
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import unicodedata
import zipfile
import zlib


# Retain the salted term list and synthetic probes without embedding private
# identifiers in the source, test fixtures or diagnostics.
SALT = b"strfence-oss-hygiene-v1\x00"
SENTINEL_DIGEST = "4010cec396628a748b8181244801dbf0"
SENTINEL_PREFIX_DIGEST = "3ebc7d61cdd7f286fe5a6e2cc10d5c62"
BLOCKED = frozenset({
    "077ef07dbae657c99244ac289ca3f802",
    "0d8b6483ec55372c3924fe43d4ec1367",
    "150b45ec2715b0d0f88bcb9040974349",
    "1782937b6e69768f3da068dbebdbfe65",
    "1fa9166fc16f1843f488e7389e126efb",
    "276fd9908fc6ae574f30a8a3e4f058fe",
    "32de288936b8126e092b4b009b64e732",
    "39dcca7eb0ffbd56db7241874578ab20",
    "44499bbd57662617ac9730359363da42",
    "4eb32ce91ed496c6d5715a90c0cdabd5",
    "4eb52826b72da6f6d32ce5eae12cdc92",
    "5580486d294d8fddc7e4368adfb963f9",
    "56ffb84bed758c9cf7f94ba822b9803d",
    "5893830100fe70dbeebe520e26b67266",
    "5a597fa0e2d96d9994f9f0aea0351ef3",
    "61edeb2c5e57e7be852ba2669ef66b3d",
    "686637c3924025b3b6d1889e84e665c3",
    "701a8868610d005b7e84279c9d75f7fd",
    "72bc5116449f1be38fdcb4b362cd3c6e",
    "7d087d535f4503a77452bc192a02f854",
    "7e70eea0b6fdc17084a45ae290488916",
    "81871f2638895e4bb623cadc035ffc7f",
    "8833bdcb4a0f0150c1a3226487851627",
    "915f780bba5dd739bc71248475137524",
    "9c22c3a687dc735a8b7c759681503caa",
    "9ff4820e899cb40226fa9e22c0d4410d",
    "a7c941f3f0385d1b16a4ae0fd9cbc233",
    "d09120455b2a96f04d6175e74e16ec87",
    "d58f8f8a741a658304e47577b7a592f7",
    "d7d31aaf67182f78f82dd49b7f38cb8e",
    "dadf52f94994e84411583c7c4ec1aa3e",
    "dee7a6b2e14b063b58e908809b3fa840",
    "e27ab6c16eb47fdd39b61d17e8888674",
    "e81bf00221f51e1f0942e1d3d533d6d9",
    "fe6b2d9defb6ae3e0d86f5f4351ed843",
    SENTINEL_DIGEST,
    SENTINEL_PREFIX_DIGEST,
})

PERSONAL = re.compile(
    r"\b[A-Za-z0-9._%+-]+@(?:gmail|yahoo|hotmail|outlook|icloud|protonmail|proton)\b"
    r"|[/\\](?:users|home)[/\\]+[\w.-]+",
    re.IGNORECASE,
)
REVIEW = re.compile(
    r"github\.com[/:]curtynap/(?!strfence(?:\.git)?(?:$|[^\w.-]))[\w.-]+"
    r"|\b(?:internal|private)[ _-]+(?:project|codename|repo(?:sitory)?)[ _:=/-]+[\w.-]+",
    re.IGNORECASE,
)
CAMEL = re.compile(r"[A-Z]+(?=[A-Z][a-z]|[^A-Za-z]|$)|[A-Z]?[a-z]+|[0-9]+")
IDE = (".idea/", ".vscode/")


@lru_cache(maxsize=32768)
def blocked(candidate):
    return hashlib.sha256(SALT + candidate.encode()).hexdigest()[:32] in BLOCKED


def spellings(line):
    """Keep complete identifiers, prefixes, word pairs and adjacent path segments."""
    low = line.lower()
    yield from re.findall(r"[a-z0-9_]+", low)
    for compound in re.findall(r"[a-z0-9]+(?:-[a-z0-9]+)*-?", low):
        if "-" in compound:
            yield compound.rstrip("-")
            for part in compound.split("-")[:-1]:
                yield part + "-"
    for path in re.findall(r"/?[a-z0-9_.-]+(?:/[a-z0-9_.-]+)*", low.replace("\\", "/")):
        if "/" not in path:
            continue
        segments = path.lstrip("/").split("/")
        for first, second in zip(segments, segments[1:]):
            yield first + "/" + second
            if path.startswith("/"):
                yield "/" + first + "/" + second

    # Test compounds even when the separator or case differs from the original.
    words = re.findall(r"[a-z0-9_-]+", low)
    for first, second, third in zip(words, words[1:], words[2:]):
        yield f"{first} {second} {third}"
    for parts, separators in (
        (words, ("_", "-", " ")),
        (re.findall(r"[a-z0-9]+", low), ("", "_", "-", " ")),
        ([s.lower() for s in CAMEL.findall(line)], ("", "_", "-", " ")),
    ):
        yield from parts
        for first, second in zip(parts, parts[1:]):
            for separator in separators:
                yield first + separator + second


def rules(text, local_ide=False):
    text = unicodedata.normalize("NFKC", text)
    if any(map(blocked, spellings(text))):
        yield "error", "internal identifier"
    if PERSONAL.search(text):
        yield "warning" if local_ide else "error", "personal contact or home path"
    if REVIEW.search(text):
        yield "warning", "possible unrelated project"


def git(root, *args):
    return subprocess.run(
        ["git", *args], cwd=root, capture_output=True, check=True, timeout=30
    ).stdout


def worktree(root):
    """Include ignored IDE settings for review, without following any symlinks."""
    root = root.resolve()
    tracked = set()
    if (root / ".git").exists():
        def paths(*args):
            return {os.fsdecode(p) for p in git(root, "ls-files", "-z", *args).split(b"\0") if p}

        tracked = paths("--cached")
        names = tracked | paths("--others", "--exclude-standard") | paths("--others", "--", *IDE)
    else:
        # A source snapshot can also be checked without Git metadata.
        names = set()
        def fail(error):
            raise error

        for folder, dirs, files in os.walk(root, onerror=fail):
            dirs[:] = [d for d in dirs if d not in {".git", "target", "__pycache__", ".ruff_cache"}]
            for name in dirs + files:
                path = Path(folder) / name
                if path.is_symlink() or (name in files and path.suffix not in {".pyc", ".pyo"}):
                    names.add(path.relative_to(root).as_posix())

    for name in sorted(names):
        path = root / name
        if path.parent.resolve() != path.parent:
            raise ValueError("unexpected symlink in source path")
        if path.is_symlink():
            data = os.fsencode(os.readlink(path))
        elif path.is_file():
            data = path.read_bytes()
        elif not path.exists() and name in tracked:
            continue  # Deleted in the working copy. The Git tree check still reads the blob.
        else:
            raise ValueError("unsupported source entry")
        yield name, data, name.startswith(IDE) and name not in tracked


def revision(root, rev):
    # Inspect actual blobs, including paths a Git archive might exclude.
    tree = git(root, "rev-parse", "--verify", "--end-of-options", rev + "^{tree}").strip()
    for record in git(root, "ls-tree", "-rz", tree.decode("ascii")).split(b"\0"):
        if not record:
            continue
        header, name = record.split(b"\t", 1)
        _, kind, oid = header.split()
        if kind != b"blob":
            raise ValueError("non-blob Git entry")
        yield os.fsdecode(name), git(root, "cat-file", "blob", oid.decode("ascii")), False


def archive(path):
    # Never extract members to disk or dereference link targets.
    if zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as source:
            for item in source.infolist():
                yield item.filename, source.read(item), False
    else:
        with tarfile.open(path) as source:
            for item in source:
                if item.isfile():
                    with source.extractfile(item) as f:
                        data = f.read()
                elif item.isdir() or item.islnk() or item.issym():
                    data = os.fsencode(item.linkname)
                else:
                    raise ValueError("unsupported archive member")
                yield item.name, data, False


def scan(label, entries):
    failed = False
    count = 0
    for count, (name, data, local) in enumerate(entries, 1):
        matches = list(rules(name, local))
        location = f"redacted entry #{count}" if matches else ascii(name)
        for severity, reason in matches:
            print(f"{severity}: {label} {location} (path): {reason}", file=sys.stderr)
            failed |= severity == "error"
        encoding = "utf-16" if data.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8"
        for number, line in enumerate(data.decode(encoding, errors="replace").splitlines(), 1):
            for severity, reason in rules(line, local):
                print(f"{severity}: {label} {location}:{number}: {reason}", file=sys.stderr)
                failed |= severity == "error"
    print(f"Privacy check of {label}: {count} entries")
    return failed


def main(argv=None, root=Path(__file__).resolve().parent.parent):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worktree", action="store_true", help="check local files (default)")
    parser.add_argument("--rev", help="check the full source tree at a Git revision")
    parser.add_argument("--archive", type=Path, action="append", default=[], help="check a .crate, tar or zip")
    args = parser.parse_args(argv)
    checks = []
    if args.worktree or (args.rev is None and not args.archive):
        checks.append(("working copy", worktree(root)))
    if args.rev is not None:
        checks.append(("Git tree", revision(root, args.rev)))
    for index, path in enumerate(args.archive, 1):
        checks.append((f"archive #{index}", archive(path)))

    failed = False
    for label, entries in checks:
        try:
            failed |= scan(label, entries)
        except (OSError, ValueError, EOFError, RuntimeError, tarfile.TarError,
                zipfile.BadZipFile, zlib.error, subprocess.SubprocessError) as exc:
            # Exception messages may include private paths, member names or Git arguments.
            print(f"error: cannot check {label} ({type(exc).__name__})", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
