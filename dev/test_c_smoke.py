"""Keep the C smoke driver portable, the header's in-place storage macros MSVC-safe, and the CI C-FFI steps honest."""
from pathlib import Path
import re
import tempfile
import unittest
from unittest import mock

import c_smoke

REPO = Path(__file__).resolve().parent.parent


class SmokeDriverTests(unittest.TestCase):
    def test_static_library_and_executable_names_follow_the_platform(self):
        self.assertEqual(c_smoke.static_library("darwin").name, "libstrfence_ffi.a")
        self.assertEqual(c_smoke.static_library("linux").name, "libstrfence_ffi.a")
        self.assertEqual(c_smoke.static_library("win32").name, "strfence_ffi.lib")
        self.assertEqual(c_smoke.smoke_executable("c_smoke", "cygwin").name, "c_smoke.exe")
        self.assertEqual(c_smoke.smoke_executable("c_smoke", "linux").name, "c_smoke")

    def test_posix_command_is_strict_c11_with_warnings_as_errors(self):
        command = c_smoke.posix_command("src.c", "lib.a", "include", "out/c_smoke")
        self.assertEqual(command[0], "cc")
        for flag in ("-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-Iinclude", "-lpthread", "-ldl", "-lm", "-oout/c_smoke"):
            self.assertIn(flag, command)
        self.assertLess(command.index("src.c"), command.index("lib.a"), "sources precede the static library")
        self.assertNotIn("-cmp -s", " ".join(command))

    def test_posix_command_accepts_another_compiler_and_sanitizer_flags(self):
        command = c_smoke.posix_command(
            "src.c", "lib.a", "include", "out/c_smoke",
            compiler="clang", extra_flags=["-fsanitize=undefined", "-fno-sanitize-recover=all"],
        )
        self.assertEqual(command[:2], ["clang", "-std=c11"])
        self.assertEqual(
            command[6:10],
            ["-fsanitize=undefined", "-fno-sanitize-recover=all", "-Iinclude", "src.c"],
            "extra flags sit between the warning flags and the include path",
        )
        self.assertEqual(command[-1], "-oout/c_smoke")

    def test_native_static_libs_parsing_accepts_gnu_and_msvc_spellings(self):
        gnu = "note: native-static-libs: -lbcrypt -lws2_32 -luserenv -lntdll\nnote: other"
        self.assertEqual(
            c_smoke.parse_native_static_libs(gnu),
            ["bcrypt.lib", "ws2_32.lib", "userenv.lib", "ntdll.lib"],
        )
        msvc = "   = note: native-static-libs: kernel32.lib ws2_32.lib advapi32.lib bcrypt.lib userenv.lib NTDLL.LIB ws2_32.lib"
        self.assertEqual(
            c_smoke.parse_native_static_libs(msvc),
            ["kernel32.lib", "ws2_32.lib", "advapi32.lib", "bcrypt.lib", "userenv.lib", "NTDLL.LIB"],
        )
        noisy = "note: link args: -L/usr/lib -framework Security -Wl,-rpath,/x\nnote: native-static-libs: -lm"
        self.assertEqual(c_smoke.parse_native_static_libs(noisy), ["m.lib"])
        self.assertEqual(c_smoke.parse_native_static_libs("no notes here"), [])

    def test_msvc_batch_enters_developer_environment_and_fails_closed(self):
        script = c_smoke.msvc_batch(
            "tests/c_smoke.c", "strfence_ffi.lib", "include", "out/c_smoke.exe",
            r"C:\VS\VC\Auxiliary\Build\vcvars64.bat", ["ws2_32.lib", "bcrypt.lib"],
        )
        self.assertIn('call "C:\\VS\\VC\\Auxiliary\\Build\\vcvars64.bat"', script)
        self.assertIn("if errorlevel 1 exit /b 1", script)
        self.assertIn("/std:c11 /W4 /WX /MD", script)
        self.assertIn('"tests/c_smoke.c" "strfence_ffi.lib" ws2_32.lib bcrypt.lib', script)
        self.assertIn('/Fe:"out/c_smoke.exe"', script)
        self.assertTrue(script.endswith("if errorlevel 1 exit /b 1"))

    def test_vswhere_path_and_installation_lookup(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertIsNone(c_smoke.vswhere_path(str(root)))
            vswhere = root / c_smoke.VSWHERE_RELATIVE
            vswhere.parent.mkdir(parents=True)
            vswhere.write_bytes(b"")
            self.assertEqual(c_smoke.vswhere_path(str(root)), vswhere)

        completed = mock.Mock(returncode=0, stdout="C:\\Program Files\\Microsoft Visual Studio\\2022\\Enterprise\n")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=completed) as run:
            self.assertEqual(
                str(c_smoke.vs_installation_path("vswhere.exe")),
                r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise",
            )
        self.assertEqual(run.call_args.args[0][1], "-latest")
        failed = mock.Mock(returncode=1, stdout="")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=failed):
            self.assertIsNone(c_smoke.vs_installation_path("vswhere.exe"))

    def test_run_batch_writes_the_script_and_reports_the_cmd_exit_status(self):
        with tempfile.TemporaryDirectory() as tmp:
            workdir = Path(tmp) / "out"
            completed = mock.Mock(returncode=3)
            with mock.patch.object(c_smoke.subprocess, "run", return_value=completed) as run:
                self.assertEqual(c_smoke.run_batch("@echo off\nexit /b 3\n", workdir), 3)
            batch = workdir / "build_smoke.bat"
            self.assertEqual(batch.read_text(encoding="ascii"), "@echo off\nexit /b 3\n")
            self.assertEqual(run.call_args.args[0], ["cmd", "/c", str(batch)])
            self.assertEqual(run.call_args.kwargs["cwd"], workdir)

    def test_native_static_libs_output_runs_cargo_rustc_with_the_print_flag(self):
        completed = mock.Mock(returncode=0, stdout="", stderr="note: native-static-libs: -lm\n")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=completed) as run:
            self.assertEqual(
                c_smoke.cargo_native_static_libs_output("bindings/c/Cargo.toml", "1.85.0"), completed.stderr
            )
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ["cargo", "rustc", "--release", "--offline"])
        self.assertEqual(command[-3:], ["--", "--print", "native-static-libs"])
        self.assertIn("--manifest-path", command)
        self.assertIn("bindings/c/Cargo.toml", command)
        self.assertEqual(run.call_args.kwargs["env"]["RUSTUP_TOOLCHAIN"], "1.85.0")
        failed = mock.Mock(returncode=101, stdout="", stderr="error")
        with mock.patch.object(c_smoke.subprocess, "run", return_value=failed):
            with self.assertRaises(RuntimeError):
                c_smoke.cargo_native_static_libs_output("bindings/c/Cargo.toml")


class HeaderContractTests(unittest.TestCase):
    """MSVC's preprocessor only accepts a number token inside `__declspec(align(...))`, so the
    storage macros must reach it through plain integer literals, never cast expressions."""

    HEADER = (REPO / "bindings/c/include/strfence.h").read_text(encoding="utf-8")

    def test_storage_macros_pass_plain_literals_to_the_alignment_specifier(self):
        joined = self.HEADER.replace("\\\n", " ")
        defines = {}
        for name, body in re.findall(r"^#define\s+(\w+)(?:\([^)]*\))?\s*(.*)$", joined, re.MULTILINE):
            defines[name] = body.strip()
        for kind in ("UTF8_VALIDATOR", "STREAM_CLAMPER", "STREAM_CHUNKER", "WRITER"):
            size = defines[f"STRFENCE_{kind}_SIZE_LITERAL"]
            alignment = defines[f"STRFENCE_{kind}_ALIGN_LITERAL"]
            with self.subTest(kind=kind):
                self.assertRegex(size, r"^\d+$", "size literal must be a plain decimal integer")
                self.assertRegex(alignment, r"^\d+$", "align literal must be a plain decimal integer")
                storage = defines[f"STRFENCE_{kind}_STORAGE"].split()
                self.assertEqual(
                    storage,
                    ["STRFENCE_ALIGNED_STORAGE(name,", f"STRFENCE_{kind}_SIZE_LITERAL,",
                     f"STRFENCE_{kind}_ALIGN_LITERAL)"],
                    "the storage macro must forward only the _LITERAL forms",
                )
                self.assertEqual(
                    defines[f"STRFENCE_{kind}_SIZE"].replace(" ", ""),
                    f"((size_t)STRFENCE_{kind}_SIZE_LITERAL)",
                )
                self.assertEqual(
                    defines[f"STRFENCE_{kind}_ALIGN"].replace(" ", ""),
                    f"((size_t)STRFENCE_{kind}_ALIGN_LITERAL)",
                )
        self.assertNotIn("STRFENCE_ALIGNED(align)", self.HEADER)


def _ci_step(workflow, name):
    return workflow.split(f"      - name: {name}\n")[1].split("      - name:")[0]


class CIWiringTests(unittest.TestCase):
    def setUp(self):
        self.workflow = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")

    def test_ci_runs_the_c_smoke_on_every_platform_through_the_driver(self):
        step = _ci_step(self.workflow, "Test C99/C11 FFI bindings (debug, release, and C smoke)")
        self.assertIn("-EB dev/c_smoke.py --toolchain '${{ matrix.rust }}'", step)
        self.assertIn('if [[ "$RUNNER_OS" == Windows ]]; then\n            py=python\n          fi', step)
        self.assertNotIn('RUNNER_OS" != Windows', step, "the C smoke must no longer be skipped on Windows")
        self.assertIn("cargo +${{ matrix.rust }} test --offline --manifest-path bindings/c/Cargo.toml", step)
        self.assertIn("cargo +${{ matrix.rust }} test --release --offline --manifest-path bindings/c/Cargo.toml", step)

    def test_ci_installs_the_c_bindings_and_consumes_them_on_every_platform(self):
        step = _ci_step(self.workflow, "Install the C bindings and consume them through pkg-config and CMake")
        self.assertIn(
            "-EB dev/install_c_bindings.py --prefix \"$RUNNER_TEMP/strfence-install\" "
            "--toolchain '${{ matrix.rust }}' --skip-build --verify $requirements",
            step,
        )
        self.assertIn("requirements=--require-cmake", step)
        self.assertIn(
            'if [[ "$RUNNER_OS" == Linux ]]; then\n            requirements="$requirements --require-pkg-config"',
            step,
        )
        self.assertNotIn("RUNNER_OS\" != Windows", step)
        # The consumer step needs the release static library the smoke step builds.
        smoke = self.workflow.index("- name: Test C99/C11 FFI bindings (debug, release, and C smoke)\n")
        install = self.workflow.index("- name: Install the C bindings and consume them through pkg-config and CMake\n")
        self.assertLess(smoke, install)

    def test_ci_keeps_end_of_life_python_39_on_the_last_setup_python_v6(self):
        job = self.workflow.split("\n  bindings-python:\n")[1].split("\n  sanitizers:\n")[0]
        # No CPython 3.9 build exists for the newest Ubuntu image, so 3.9 pins Ubuntu 24.04.
        self.assertIn('- os: ubuntu-24.04\n            python: "3.9"\n', job)
        self.assertNotIn('os: [ubuntu-latest]\n        python: ["3.9",', job)
        # Two conditional steps instead of an expression inside `uses:`, which GitHub rejects.
        self.assertIn("- uses: actions/setup-python@ece7cb06caefa5fff74198d8649806c4678c61a1 # v6.3.0\n        if: matrix.python == '3.9'\n", job)
        self.assertIn("- uses: actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0 # v7.1.0\n        if: matrix.python != '3.9'\n", job)
        self.assertNotIn("@${{", job, "expressions inside `uses` break workflow parsing")

    def test_ci_sanitizer_job_is_pinned_and_covers_miri_asan_and_ubsan(self):
        job = self.workflow.split("\n  sanitizers:\n")[1]
        self.assertIn("rustup toolchain install nightly-2026-12-30 --profile minimal --component miri --component rust-src", job)
        self.assertIn("cargo +nightly-2026-12-30 miri test --offline --manifest-path bindings/c/Cargo.toml", job)
        self.assertIn('RUSTFLAGS="-Zsanitizer=address" cargo +nightly-2026-12-30 test --offline --manifest-path bindings/c/Cargo.toml --target x86_64-unknown-linux-gnu', job)
        self.assertIn('--compiler clang --extra-flags "-fsanitize=undefined,float-divide-by-zero -fno-sanitize-recover=all"', job)
        self.assertNotRegex(job, r"\+nightly(?!-)", "every nightly toolchain use must be pinned to a date")

    def test_contributing_documents_the_driver_and_installer(self):
        guide = (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8")
        for command in ("python3 -EB dev/c_smoke.py", "python3 -EB dev/install_c_bindings.py"):
            self.assertTrue(command in guide, f"CONTRIBUTING.md does not mention {command}")
        self.assertNotIn("EXT_SUFFIX", guide, "stage the wheel instead of the shared library")


if __name__ == "__main__":
    unittest.main()
