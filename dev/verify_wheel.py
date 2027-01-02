"""Verify a built ``strfence`` wheel end to end.

Inspects the wheel archive (PEP 561 ``py.typed`` marker, type stub, extension
module, metadata, license files), installs it into a fresh temporary virtual
environment, and runs the binding ``unittest`` suite from outside the checkout
so ``import strfence`` resolves to the installed package rather than any staged
copy. Nothing is written into the repository.

Usage (from the repository root):

    python3 -EB dev/verify_wheel.py --wheel dist/strfence-*-cp314-*.whl --tests bindings/python/tests
    python3 -EB dev/verify_wheel.py --wheel dist/strfence-*-cp39-*.whl --tests bindings/python/tests --python python3.9
"""

import argparse
import re
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

PACKAGE_NAME = "strfence"
REQUIRED_PACKAGE_FILES = (
    f"{PACKAGE_NAME}/__init__.py",
    f"{PACKAGE_NAME}/__init__.pyi",
    f"{PACKAGE_NAME}/py.typed",
)
REQUIRED_LICENSES = ("LICENSE-MIT", "LICENSE-APACHE")
REQUIRED_METADATA = (f"Name: {PACKAGE_NAME}", "Requires-Python: >=3.9")
EXTENSION_SUFFIXES = (".so", ".pyd")
MIN_METADATA_VERSION = "2.4"


class WheelError(Exception):
    """A packaging contract violation; the message never includes file payload."""


def _record_paths(record_text):
    paths = set()
    for line in record_text.splitlines():
        entry = line.split(",", 1)[0].strip()
        if entry:
            paths.add(entry)
    return paths


def inspect_wheel(wheel):
    """Return a summary dict for ``wheel`` or raise :class:`WheelError`."""
    wheel = Path(wheel)
    if not wheel.is_file():
        raise WheelError(f"wheel not found: {wheel.name}")
    if not wheel.name.endswith(".whl"):
        raise WheelError(f"not a wheel file: {wheel.name}")
    with zipfile.ZipFile(wheel) as archive:
        names = set(archive.namelist())
        missing = sorted(set(REQUIRED_PACKAGE_FILES) - names)
        if missing:
            raise WheelError(f"wheel is missing required package files: {missing}")
        py_typed = archive.read(f"{PACKAGE_NAME}/py.typed")
        if py_typed != b"":
            raise WheelError("py.typed must be an empty marker file")
        extensions = sorted(
            name
            for name in names
            if name.startswith(f"{PACKAGE_NAME}/_strfence.")
            and name.endswith(EXTENSION_SUFFIXES)
        )
        if len(extensions) != 1:
            raise WheelError(
                "wheel must contain exactly one native extension module "
                f"({PACKAGE_NAME}/_strfence.*.so|pyd); found {len(extensions)}"
            )
        dist_info_dirs = sorted({name.split("/", 1)[0] for name in names if name.endswith(".dist-info/METADATA")})
        if len(dist_info_dirs) != 1:
            raise WheelError("wheel must contain exactly one .dist-info directory")
        dist_info = dist_info_dirs[0]
        metadata = archive.read(f"{dist_info}/METADATA").decode("utf-8")
        for required in REQUIRED_METADATA:
            if not re.search(rf"^{re.escape(required)}\s*$", metadata, re.MULTILINE):
                raise WheelError(f"wheel metadata is missing '{required}'")
        version_line = metadata.splitlines()[0] if metadata else ""
        if not version_line.startswith("Metadata-Version:"):
            raise WheelError("wheel metadata must start with 'Metadata-Version:'")
        try:
            major, minor = version_line.split(":", 1)[1].strip().split(".", 1)
            metadata_version = (int(major), int(minor))
        except ValueError:
            metadata_version = (0, 0)
        minimum = tuple(int(part) for part in MIN_METADATA_VERSION.split("."))
        if metadata_version < minimum:
            raise WheelError(
                f"wheel Metadata-Version must be at least {MIN_METADATA_VERSION}"
            )
        if f"{dist_info}/RECORD" not in names:
            raise WheelError("wheel is missing RECORD")
        recorded = _record_paths(archive.read(f"{dist_info}/RECORD").decode("utf-8"))
        unrecorded = sorted(set(REQUIRED_PACKAGE_FILES) - recorded)
        if unrecorded:
            raise WheelError(f"RECORD does not list required files: {unrecorded}")
        if extensions[0] not in recorded:
            raise WheelError("RECORD does not list the native extension module")
        licenses = {Path(name).name for name in names if name.startswith(f"{dist_info}/licenses/")}
        missing_licenses = sorted(set(REQUIRED_LICENSES) - licenses)
        if missing_licenses:
            raise WheelError(f"wheel is missing license files: {missing_licenses}")
        stray = sorted(
            name
            for name in names
            if name.endswith(".py") and not name.startswith(f"{PACKAGE_NAME}/") and not name.startswith(dist_info)
        )
        if stray:
            raise WheelError(f"wheel contains top-level Python modules outside '{PACKAGE_NAME}/': {stray}")
        return {
            "extension": extensions[0],
            "dist_info": dist_info,
            "licenses": sorted(licenses),
        }


def _extract_wheel(wheel, target):
    """Install ``wheel`` by extracting it into ``target`` (no pip required).

    The strfence wheel has no entry points, scripts, or data files, so extraction
    is equivalent to what an installer does for this archive.
    """
    target = Path(target)
    target.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(wheel) as archive:
        for member in archive.infolist():
            resolved = (target / member.filename).resolve()
            if not resolved.is_relative_to(target.resolve()):
                raise WheelError(f"wheel member escapes the install directory: {member.filename}")
        archive.extractall(target)


def _run(command, cwd):
    completed = subprocess.run(command, cwd=cwd, capture_output=True, text=True)
    if completed.returncode:
        sys.stderr.write(completed.stdout)
        sys.stderr.write(completed.stderr)
        raise WheelError(
            f"command failed ({completed.returncode}): {' '.join(map(str, command[:4]))} ..."
        )
    return completed


# Runs code with the installed package on sys.path without touching PYTHONPATH or
# the current directory, so the import can only resolve to the temporary install.
_BOOTSTRAP = (
    "import runpy, site, sys\n"
    "site.addsitedir(sys.argv[1])\n"
    "sys.argv = sys.argv[2:]\n"
    "runpy.run_module('unittest', run_name='__main__')\n"
)


def install_and_test(wheel, tests_dir, python=None, verbose=True, installer="pip"):
    """Install ``wheel`` into a throwaway directory and run the unittest suite from a neutral cwd.

    ``installer="pip"`` performs a real ``pip install --target``; ``"unzip"`` (or the
    automatic fallback when pip is unavailable) extracts the wheel instead.
    """
    wheel = Path(wheel).resolve()
    tests_dir = Path(tests_dir).resolve()
    if not tests_dir.is_dir():
        raise WheelError(f"tests directory not found: {tests_dir.name}")
    python = str(python or sys.executable)
    with tempfile.TemporaryDirectory(prefix="strfence-wheel-") as tmp:
        root = Path(tmp)
        site_dir = root / "site"
        if installer == "pip":
            try:
                _run([python, "-I", "-B", "-c", "import pip"], cwd=root)
            except WheelError:
                sys.stderr.write("pip unavailable; falling back to wheel extraction\n")
                installer = "unzip"
        if installer == "pip":
            _run(
                [
                    python, "-m", "pip", "install", "--no-index", "--no-deps",
                    "--disable-pip-version-check", "--target", str(site_dir), str(wheel),
                ],
                cwd=root,
            )
        else:
            _extract_wheel(wheel, site_dir)
        probe = (
            "import pathlib, site, sys, strfence\n"
            "pkg = pathlib.Path(strfence.__file__).resolve().parent\n"
            "assert pkg.name == 'strfence', pkg\n"
            "assert (pkg / 'py.typed').is_file(), 'py.typed missing'\n"
            "stubs = ['__init__', *strfence._SUBMODULES]\n"
            "missing = [name for name in stubs if not (pkg / f'{name}.pyi').is_file()]\n"
            "assert not missing, f'stubs missing: {missing}'\n"
            "assert strfence.__version__, 'version missing'\n"
            "print(strfence.__file__)\n"
        )
        installed = _run(
            [
                python, "-X", "dev", "-I", "-B", "-c",
                "import site, sys; site.addsitedir(sys.argv[1])\n" + probe,
                str(site_dir),
            ],
            cwd=root,
        )
        location = Path(installed.stdout.strip()).resolve()
        if not location.is_relative_to(site_dir.resolve()):
            raise WheelError("import did not resolve to the freshly installed wheel")
        command = [
            python, "-X", "dev", "-I", "-B", "-c", _BOOTSTRAP, str(site_dir),
            "unittest", "discover", "-s", str(tests_dir),
        ]
        if verbose:
            command.append("-v")
        _run(command, cwd=root)
        return f"{location} [installer: {installer}]"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--wheel", required=True, type=Path, help="path to the .whl file to verify")
    parser.add_argument("--tests", type=Path, help="unittest directory to run against the installed package")
    parser.add_argument("--python", help="interpreter used to install and import the wheel (default: this one)")
    parser.add_argument("--inspect-only", action="store_true", help="only inspect the archive; do not install")
    parser.add_argument("--quiet", action="store_true", help="do not pass -v to unittest")
    parser.add_argument(
        "--installer",
        choices=("pip", "unzip"),
        default="pip",
        help="install with pip (default; falls back to extraction without ensurepip) or by extraction",
    )
    args = parser.parse_args(argv)
    try:
        summary = inspect_wheel(args.wheel)
        if not args.inspect_only:
            if args.tests is None:
                raise WheelError("--tests is required unless --inspect-only is given")
            summary["installed"] = install_and_test(
                args.wheel, args.tests, python=args.python, verbose=not args.quiet, installer=args.installer
            )
    except WheelError as err:
        print(f"Wheel verification failed: {err}", file=sys.stderr)
        return 1
    print(f"Wheel verified: {summary['extension']} ({summary['dist_info']}; licenses: {', '.join(summary['licenses'])})")
    if "installed" in summary:
        print(f"Installed package verified at: {summary['installed']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
