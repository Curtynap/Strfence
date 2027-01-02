"""Keep the wheel verifier strict and the Python package metadata honest."""
from pathlib import Path
import re
import unittest
import zipfile

from verify_wheel import REQUIRED_LICENSES, REQUIRED_PACKAGE_FILES, WheelError, inspect_wheel

REPO = Path(__file__).resolve().parent.parent
BINDINGS = REPO / "bindings" / "python"


def build_wheel(path, *, files=None, metadata=None, record=None, extension="strfence/_strfence.cpython-314-test.so"):
    """Write a synthetic wheel; arguments override individual pieces to simulate defects."""
    dist_info = "strfence-0.0.4.dist-info"
    contents = {
        "strfence/__init__.py": b'__version__ = "0.0.4"\n',
        "strfence/__init__.pyi": b"__version__: str\n",
        "strfence/py.typed": b"",
        extension: b"\x7fELF-not-really",
        f"{dist_info}/METADATA": (
            "Metadata-Version: 2.4\nName: strfence\nVersion: 0.0.4\nRequires-Python: >=3.9\n"
        ).encode(),
        f"{dist_info}/licenses/LICENSE-MIT": b"MIT\n",
        f"{dist_info}/licenses/LICENSE-APACHE": b"Apache\n",
    }
    if record is None:
        record = "".join(f"{name},,\n" for name in contents)
    contents[f"{dist_info}/RECORD"] = record.encode()
    for name, data in (files or {}).items():
        if data is None:
            contents.pop(name, None)
        else:
            contents[name] = data
    if metadata is not None:
        contents[f"{dist_info}/METADATA"] = metadata
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in contents.items():
            archive.writestr(name, data)
    return Path(path)


class WheelInspectionTests(unittest.TestCase):
    def setUp(self):
        import tempfile

        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)

    def test_complete_wheel_passes_for_every_platform_extension_name(self):
        for extension in (
            "strfence/_strfence.cpython-314-x86_64-linux-gnu.so",
            "strfence/_strfence.cpython-314t-darwin.so",
            "strfence/_strfence.cp39-win_amd64.pyd",
            "strfence/_strfence.pyd",
        ):
            with self.subTest(extension=extension):
                wheel = build_wheel(self.root / "ok.whl", extension=extension)
                summary = inspect_wheel(wheel)
                self.assertEqual(summary["extension"], extension)
                self.assertEqual(summary["licenses"], sorted(REQUIRED_LICENSES))
                self.assertEqual(summary["dist_info"], "strfence-0.0.4.dist-info")

    def test_missing_package_files_fail_closed(self):
        for name in REQUIRED_PACKAGE_FILES:
            with self.subTest(missing=name):
                wheel = build_wheel(self.root / "missing.whl", files={name: None})
                with self.assertRaises(WheelError) as ctx:
                    inspect_wheel(wheel)
                self.assertIn(name, str(ctx.exception))

    def test_record_must_list_marker_stub_and_extension(self):
        wheel = build_wheel(self.root / "record.whl", record="strfence/__init__.py,,\n")
        with self.assertRaises(WheelError) as ctx:
            inspect_wheel(wheel)
        self.assertIn("RECORD", str(ctx.exception))

        # RECORD lists the package files but not the native extension.
        record = "".join(f"{name},,\n" for name in REQUIRED_PACKAGE_FILES)
        wheel = build_wheel(self.root / "record2.whl", record=record)
        with self.assertRaises(WheelError) as ctx:
            inspect_wheel(wheel)
        self.assertIn("extension", str(ctx.exception))

    def test_non_empty_marker_wrong_metadata_and_missing_licenses_are_rejected(self):
        with self.assertRaises(WheelError):
            inspect_wheel(build_wheel(self.root / "marker.whl", files={"strfence/py.typed": b"typed\n"}))
        with self.assertRaises(WheelError) as ctx:
            inspect_wheel(
                build_wheel(
                    self.root / "name.whl",
                    metadata=b"Metadata-Version: 2.4\nName: strfence-py\nRequires-Python: >=3.9\n",
                )
            )
        self.assertIn("Name: strfence", str(ctx.exception))
        with self.assertRaises(WheelError):
            inspect_wheel(
                build_wheel(
                    self.root / "py.whl",
                    metadata=b"Metadata-Version: 2.4\nName: strfence\nRequires-Python: >=3.12\n",
                )
            )
        with self.assertRaises(WheelError) as ctx:
            inspect_wheel(
                build_wheel(self.root / "lic.whl", files={"strfence-0.0.4.dist-info/licenses/LICENSE-APACHE": None})
            )
        self.assertIn("LICENSE-APACHE", str(ctx.exception))
        with self.assertRaises(WheelError):
            inspect_wheel(
                build_wheel(
                    self.root / "old.whl",
                    metadata=b"Metadata-Version: 2.1\nName: strfence\nRequires-Python: >=3.9\n",
                )
            )

    def test_missing_or_duplicate_extension_and_stray_top_level_modules_fail(self):
        with self.assertRaises(WheelError) as ctx:
            inspect_wheel(build_wheel(self.root / "noext.whl", extension="strfence/other.so"))
        self.assertIn("exactly one", str(ctx.exception))
        wheel = build_wheel(self.root / "dup.whl")
        with zipfile.ZipFile(wheel, "a") as archive:
            archive.writestr("strfence/_strfence.extra.pyd", b"x")
        with self.assertRaises(WheelError):
            inspect_wheel(wheel)
        # A top-level `_strfence` package (the broken sdist layout) must never pass.
        wheel = build_wheel(self.root / "stray.whl")
        with zipfile.ZipFile(wheel, "a") as archive:
            archive.writestr("_strfence/__init__.py", b"")
        with self.assertRaises(WheelError) as ctx:
            inspect_wheel(wheel)
        self.assertIn("top-level", str(ctx.exception))

    def test_non_wheel_inputs_are_rejected(self):
        with self.assertRaises(WheelError):
            inspect_wheel(self.root / "absent.whl")
        (self.root / "sdist.tar.gz").write_bytes(b"")
        with self.assertRaises(WheelError):
            inspect_wheel(self.root / "sdist.tar.gz")


class PackageMetadataTests(unittest.TestCase):
    def test_license_copies_match_the_repository_licenses_byte_for_byte(self):
        for name in REQUIRED_LICENSES:
            with self.subTest(license=name):
                self.assertEqual((BINDINGS / name).read_bytes(), (REPO / name).read_bytes())

    def test_pyproject_declares_the_license_files_and_pinned_build_backend(self):
        pyproject = (BINDINGS / "pyproject.toml").read_text(encoding="utf-8")
        self.assertIn('license-files = ["LICENSE-MIT", "LICENSE-APACHE"]', pyproject)
        self.assertIn('requires = ["maturin>=1.7,<2.0"]', pyproject)
        self.assertIn('module-name = "strfence._strfence"', pyproject)
        self.assertIn('python-source = "python"', pyproject)
        self.assertIn('requires-python = ">=3.9"', pyproject)
        # Every supported CPython minor version is declared as a classifier.
        for minor in range(9, 15):
            self.assertIn(f"Programming Language :: Python :: 3.{minor}", pyproject)

    def test_lockfile_is_committed_and_not_ignored(self):
        self.assertTrue((BINDINGS / "Cargo.lock").is_file())
        ignored = (BINDINGS / ".gitignore").read_text(encoding="utf-8").splitlines()
        self.assertNotIn("/Cargo.lock", ignored)
        lock = (BINDINGS / "Cargo.lock").read_text(encoding="utf-8")
        self.assertIn('name = "pyo3"', lock)
        self.assertIn('checksum = "', lock)
        pyproject_manifest = (BINDINGS / "Cargo.toml").read_text(encoding="utf-8")
        pinned = [
            line.split('"')[1]
            for line in pyproject_manifest.splitlines()
            if line.strip().startswith(('pyo3 = "', 'pyo3-build-config = "'))
        ]
        self.assertEqual(len(pinned), 2)
        self.assertEqual(pinned[0], pinned[1])

    def test_ci_builds_installs_and_tests_checkout_and_sdist_wheels_with_locked_deps(self):
        workflow = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        match = re.search(
            r"(?ms)^  bindings-python:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)", workflow
        )
        self.assertIsNotNone(match, "missing bindings-python job")
        job = match.group(1)
        self.assertIn("needs: privacy", job)
        self.assertIn("cargo +stable fetch --locked --manifest-path bindings/python/Cargo.toml", job)
        self.assertIn("cargo +stable test --locked --offline --no-default-features", job)
        # The crate declares rust-version = "1.85"; one entry must prove that toolchain still
        # builds and tests it, otherwise only stable ever compiles the Python crate.
        self.assertIn(
            "cargo +1.85.0 test --locked --offline --no-default-features "
            "--manifest-path bindings/python/Cargo.toml",
            job,
        )
        self.assertIn("rustup toolchain install 1.85.0 --profile minimal", job)
        self.assertIn("python -m pip wheel --no-deps --wheel-dir", job)
        self.assertIn("dev/verify_wheel.py", job)
        self.assertIn("maturin sdist", job)
        # Every required Python version is exercised on Linux, plus free-threaded builds.
        for version in ("3.9", "3.10", "3.11", "3.12", "3.13", "3.14", "3.14t"):
            self.assertIn(f'"{version}"', job)
        self.assertIn("fail-fast: false", job)
        self.assertNotIn("EXT_SUFFIX", job, "CI must install real wheels instead of staging a shared library")

    def test_ci_checks_that_a_pypy_build_stops_with_the_one_documented_message(self):
        workflow = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        match = re.search(
            r"(?ms)^  bindings-python-pypy:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)", workflow
        )
        self.assertIsNotNone(match, "missing bindings-python-pypy job")
        job = match.group(1)
        self.assertIn("needs: privacy", job)
        self.assertIn("python-version: pypy-3.11", job)
        self.assertIn("cargo +stable build --locked --offline --manifest-path bindings/python/Cargo.toml", job)
        # The job asserts the exact sentence build.rs prints, so the two cannot drift apart.
        build_script = (BINDINGS / "build.rs").read_text(encoding="utf-8")
        refusal = re.search(r'const PYPY_REFUSAL: &str = "([^"]+)"', build_script)
        self.assertIsNotNone(refusal, "build.rs no longer declares the PyPy refusal")
        self.assertIn('message="' + refusal.group(1) + '"', job)
        self.assertIn('cargo::error={PYPY_REFUSAL}', build_script)
        # The refusal has to stop cargo before the crate compiles: a crate-level
        # cfg(PyPy) compile_error! let the E0599 missing-method errors through.
        self.assertNotIn("cfg(PyPy)", (BINDINGS / "src/lib.rs").read_text(encoding="utf-8"))
        readme = (BINDINGS / "README.md").read_text(encoding="utf-8")
        self.assertIn("PyPy is unsupported", readme)


if __name__ == "__main__":
    unittest.main()
