"""Keep the C FFI installer honest: metadata rendering, consumer verification, and CI wiring."""
import io
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest import mock

import c_smoke
import install_c_bindings as installer

REPO = Path(__file__).resolve().parent.parent
MANIFEST_TEXT = (REPO / installer.MANIFEST).read_text(encoding="utf-8")
# `Path("/opt/...").resolve()` is drive-relative on Windows, so the libdir answer follows
# the same resolution the installer performs.
PC_DIR = Path("/opt/strfence/lib/pkgconfig")
PKG_CONFIG_ANSWERS = {
    ("--modversion", "strfence"): ["0.0.401"],
    ("--variable=libdir", "strfence"): [str(PC_DIR.resolve().parent)],
    ("--cflags", "strfence"): ["-I/opt/strfence/include"],
    ("--static", "--libs", "strfence"): ["-L/opt/strfence/lib", "-lstrfence_ffi", "-lSystem", "-lc"],
}


def _cargo_on_path():
    """Return an environment patch that puts Cargo on PATH, or ``None`` when Cargo is unavailable."""
    cargo = shutil.which("cargo")
    if cargo is None:
        cargo_home = os.environ.get("CARGO_HOME")
        if cargo_home:
            candidate = Path(cargo_home) / "bin" / ("cargo.exe" if os.name == "nt" else "cargo")
            cargo = str(candidate) if candidate.is_file() else None
    if cargo is None:
        return None
    bin_dir = str(Path(cargo).resolve().parent)
    return {"PATH": os.pathsep.join([bin_dir, os.environ.get("PATH", "")])}


class RenderTests(unittest.TestCase):
    def test_version_description_and_repository_come_from_the_manifests(self):
        self.assertEqual(installer.crate_version(MANIFEST_TEXT), "0.0.401")
        self.assertEqual(installer.crate_version(MANIFEST_TEXT), installer.crate_version((REPO / "Cargo.toml").read_text(encoding="utf-8")))
        self.assertEqual(installer.manifest_field(MANIFEST_TEXT, "description"), "C99/C11 FFI bindings for strfence.")
        self.assertEqual(installer.manifest_field(MANIFEST_TEXT, "repository"), "")
        self.assertTrue(installer.manifest_field((REPO / "Cargo.toml").read_text(encoding="utf-8"), "repository"))
        with self.assertRaises(ValueError):
            installer.crate_version("no version here")

    def test_render_fails_closed_on_leftover_placeholders(self):
        self.assertEqual(installer.render("a @X@ b", {"X": "1"}), "a 1 b")
        with self.assertRaises(ValueError):
            installer.render("@X@ @Y@", {"X": "1"})

    def test_native_link_flags_accept_gnu_and_msvc_spellings_and_keep_order(self):
        gnu = "note: link args: -L/usr/lib -framework Security\nnote: native-static-libs: -lSystem -lc -lm -lc\n"
        self.assertEqual(installer.native_link_flags(gnu), ["-lSystem", "-lc", "-lm"])
        msvc = "   = note: native-static-libs: kernel32.lib ws2_32.lib bcrypt.lib userenv.lib ws2_32.lib NTDLL.LIB\n"
        self.assertEqual(
            installer.native_link_flags(msvc),
            ["kernel32.lib", "ws2_32.lib", "bcrypt.lib", "userenv.lib", "NTDLL.LIB"],
        )
        self.assertEqual(installer.native_link_flags("nothing to link"), [])
        self.assertEqual(installer.pc_requires(["-lSystem", "-lc"]), "-lSystem -lc")
        self.assertEqual(installer.pc_requires(["kernel32.lib", "WS2_32.lib", "ws2_32.lib"]), "-lkernel32 -lWS2_32")

    def test_pkgconfig_template_renders_consumer_metadata(self):
        text = installer.render_pkgconfig(Path("/opt/strfence"), "lib", "0.0.401", "a description", "https://example.com/x", ["-lSystem", "-lc"])
        for line in (
            "prefix=/opt/strfence",
            "libdir=${prefix}/lib",
            "includedir=${prefix}/include",
            "Name: strfence",
            "Description: a description",
            "URL: https://example.com/x",
            "Version: 0.0.401",
            "Cflags: -I${includedir}",
            "Libs: -L${libdir} -lstrfence_ffi",
            "Libs.private: -lSystem -lc",
        ):
            self.assertIn(line + "\n", text, line)
        nested = installer.render_pkgconfig(Path("C:\\opt\\strfence"), "lib/x86_64-linux-gnu", "0.0.401", "d", "u", [])
        self.assertIn("prefix=C:/opt/strfence\n", nested)
        self.assertIn("libdir=${prefix}/lib/x86_64-linux-gnu\n", nested)
        self.assertIn("Libs.private: \n", nested)

    def test_cmake_templates_render_an_imported_target(self):
        config, version_file = installer.render_cmake(Path("/opt/strfence"), "lib", "libstrfence_ffi.a", "0.0.401", ["-lSystem", "-lc"])
        for fragment in (
            'set(STRFENCE_VERSION "0.0.401")',
            "add_library(strfence::strfence STATIC IMPORTED)",
            'IMPORTED_LOCATION "/opt/strfence/lib/libstrfence_ffi.a"',
            'INTERFACE_INCLUDE_DIRECTORIES "/opt/strfence/include"',
            'INTERFACE_LINK_LIBRARIES "-lSystem;-lc"',
            "set(STRFENCE_FOUND TRUE)",
        ):
            self.assertIn(fragment, config, fragment)
        self.assertIn('set(PACKAGE_VERSION "0.0.401")', version_file)
        self.assertIn("set(PACKAGE_VERSION_COMPATIBLE TRUE)", version_file)
        self.assertNotIn("@", config + version_file)

    def test_cmake_configure_names_the_package_dir_only_for_non_default_libdirs(self):
        default = installer.cmake_configure_arguments("cmake", "/opt/strfence", "lib", "build")
        self.assertIn("-DCMAKE_PREFIX_PATH=/opt/strfence", default)
        self.assertFalse(any(argument.startswith("-Dstrfence_DIR=") for argument in default))
        self.assertEqual(default[1:4], ["-S", str(REPO / installer.CMAKE_CONSUMER), "-B"])
        nested = installer.cmake_configure_arguments("cmake", "/opt/strfence", "lib/x86_64-linux-gnu", "build")
        self.assertIn("-Dstrfence_DIR=/opt/strfence/lib/x86_64-linux-gnu/cmake/strfence", nested)

    def test_consumer_project_uses_find_package_and_keeps_asserts_active(self):
        text = (REPO / installer.CMAKE_CONSUMER / "CMakeLists.txt").read_text(encoding="utf-8")
        for fragment in (
            "find_package(strfence CONFIG REQUIRED)",
            "target_link_libraries(c_smoke PRIVATE strfence::strfence)",
            "DNDEBUG",
            "bindings/c/tests/c_smoke.c",
        ):
            self.assertIn(fragment, text, fragment)

    def test_cli_rejects_escaping_libdirs_and_requirements_without_verify(self):
        for argv in (
            ["--prefix", "/tmp/x", "--libdir", "/usr/lib"],
            ["--prefix", "/tmp/x", "--libdir", "../lib"],
            ["--prefix", "/tmp/x", "--require-cmake"],
            ["--prefix", "/tmp/x", "--require-pkg-config"],
        ):
            with self.subTest(argv=argv), mock.patch("sys.stderr", new_callable=io.StringIO):
                with self.assertRaises(SystemExit):
                    installer.main(argv)


class ConsumerVerificationTests(unittest.TestCase):
    def test_pkgconfig_consumer_is_built_from_pkg_config_output_alone(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(
            installer, "pkg_config", side_effect=lambda exe, pc_dir, *args: list(PKG_CONFIG_ANSWERS[args])
        ) as pkg_config, mock.patch.object(installer, "_run", return_value="") as run, mock.patch.object(installer, "run_smoke") as smoke:
            check = installer.verify_pkgconfig_consumer("pkg-config", PC_DIR, "0.0.401", Path(tmp) / "build")
            command = run.call_args_list[0].args[0]
        self.assertEqual(command[:6], ["cc", "-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
        self.assertEqual(command[6], "-I/opt/strfence/include")
        self.assertEqual(command[7], str(REPO / c_smoke.SMOKE_SOURCE))
        self.assertEqual(command[8:12], ["-L/opt/strfence/lib", "-lstrfence_ffi", "-lSystem", "-lc"])
        self.assertEqual(command[-1], f"-o{Path(tmp) / 'build' / c_smoke.smoke_executable('pkgconfig_smoke')}")
        self.assertEqual(run.call_count, 1, "the smoke binary is only run through run_smoke")
        smoke.assert_called_once()
        self.assertEqual(pkg_config.call_count, 4)
        self.assertTrue(check.startswith("pkg-config consumer"))

    def test_pkgconfig_consumer_fails_on_version_or_libdir_mismatch(self):
        wrong_version = {**PKG_CONFIG_ANSWERS, ("--modversion", "strfence"): ["0.0.3"]}
        wrong_libdir = {**PKG_CONFIG_ANSWERS, ("--variable=libdir", "strfence"): ["/elsewhere/lib"]}
        for answers in (wrong_version, wrong_libdir):
            with self.subTest(answers=answers), tempfile.TemporaryDirectory() as tmp, mock.patch.object(
                installer, "pkg_config", side_effect=lambda exe, pc_dir, *args: list(answers[args])
            ), mock.patch.object(installer, "_run") as run:
                with self.assertRaises(RuntimeError):
                    installer.verify_pkgconfig_consumer("pkg-config", PC_DIR, "0.0.401", Path(tmp))
                run.assert_not_called()

    def test_cmake_consumer_configures_builds_and_runs_the_single_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            build = Path(tmp) / "out"
            (build / "Release").mkdir(parents=True)
            (build / "Release" / "c_smoke.exe").write_bytes(b"")
            with mock.patch.object(installer, "_run", return_value="") as run, mock.patch.object(installer, "run_smoke") as smoke:
                check = installer.verify_cmake_consumer("cmake", "/opt/strfence", "lib", build)
            configure = run.call_args_list[0].args[0]
            self.assertEqual(configure[0], "cmake")
            self.assertIn("-DCMAKE_PREFIX_PATH=/opt/strfence", configure)
            self.assertEqual(run.call_args_list[1].args[0], ["cmake", "--build", str(build), "--config", "Release"])
            smoke.assert_called_once_with(build / "Release" / "c_smoke.exe", build)
            self.assertTrue(check.startswith("CMake consumer"))

    def test_cmake_consumer_refuses_ambiguous_build_outputs(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(installer, "_run", return_value="") as run, mock.patch.object(installer, "run_smoke") as smoke:
            (Path(tmp) / "a").mkdir()
            (Path(tmp) / "b").mkdir()
            (Path(tmp) / "a" / "c_smoke").write_bytes(b"")
            (Path(tmp) / "b" / "c_smoke").write_bytes(b"")
            with self.assertRaises(RuntimeError):
                installer.verify_cmake_consumer("cmake", "/opt/strfence", "lib", Path(tmp) / "out")
            smoke.assert_not_called()

    def test_verify_refuses_to_silently_skip_missing_tools(self):
        with mock.patch.object(installer.shutil, "which", return_value=None):
            with self.assertRaises(RuntimeError):
                installer.verify("/opt/strfence", "lib", "0.0.401")
            with self.assertRaises(RuntimeError):
                installer.verify("/opt/strfence", "lib", "0.0.401", require_cmake=True)
            with self.assertRaises(RuntimeError):
                installer.verify("/opt/strfence", "lib", "0.0.401", require_pkg_config=True)

    def test_verify_ignores_a_broken_pkg_config_and_fails_only_when_required(self):
        broken = mock.Mock(returncode=1, stdout="", stderr="Can't find C:\\Strawberry\\perl\\bin\\pkg-config.BAT on PATH")
        which = mock.Mock(side_effect=lambda name: {"pkg-config": "C:/Strawberry/perl/bin/pkg-config.BAT", "cmake": "/usr/bin/cmake"}.get(name))
        with mock.patch.object(installer.shutil, "which", which), \
                mock.patch.object(installer.subprocess, "run", return_value=broken), \
                mock.patch.object(installer, "verify_cmake_consumer", return_value="CMake consumer") as cmake_consumer, \
                mock.patch.object(installer, "verify_pkgconfig_consumer") as pkgconfig_consumer:
            self.assertEqual(installer.verify("/opt/strfence", "lib", "0.0.401"), ["CMake consumer"])
            with self.assertRaises(RuntimeError) as ctx:
                installer.verify("/opt/strfence", "lib", "0.0.401", require_pkg_config=True)
            self.assertIn("not usable", str(ctx.exception))
        pkgconfig_consumer.assert_not_called()
        cmake_consumer.assert_called_once()
        working = mock.Mock(returncode=0, stdout="3.0.7\n", stderr="")
        with mock.patch.object(installer.shutil, "which", which), \
                mock.patch.object(installer.subprocess, "run", return_value=working), \
                mock.patch.object(installer, "verify_pkgconfig_consumer", return_value="pkg-config consumer") as pkgconfig_consumer, \
                mock.patch.object(installer, "verify_cmake_consumer", return_value="CMake consumer"):
            self.assertEqual(
                installer.verify("/opt/strfence", "lib", "0.0.401"),
                ["pkg-config consumer", "CMake consumer"],
            )
        pkgconfig_consumer.assert_called_once()

    def test_verify_runs_whichever_tool_is_installed(self):
        with mock.patch.object(installer.shutil, "which", side_effect=lambda name: "/usr/bin/" + name if name == "cmake" else None), \
                mock.patch.object(installer, "verify_cmake_consumer", return_value="CMake consumer") as cmake_consumer, \
                mock.patch.object(installer, "verify_pkgconfig_consumer") as pkgconfig_consumer:
            self.assertEqual(installer.verify("/opt/strfence", "lib", "0.0.401"), ["CMake consumer"])
        pkgconfig_consumer.assert_not_called()
        self.assertEqual(cmake_consumer.call_args.args[1:3], (Path("/opt/strfence").resolve(), "lib"))


class CIWiringTests(unittest.TestCase):
    def test_ci_installs_and_consumes_the_c_bindings_after_the_smoke_on_every_platform(self):
        workflow = (REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        step = workflow.split("      - name: Install the C bindings and consume them through pkg-config and CMake\n")[1]
        step = step.split("      - name:")[0]
        self.assertIn("--skip-build --verify $requirements", step)
        self.assertIn("requirements=--require-cmake", step)
        self.assertIn('--require-pkg-config', step)
        self.assertNotIn("RUNNER_OS\" != Windows", step)

    def test_contributing_documents_the_installer(self):
        guide = (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8")
        self.assertIn("python3 -EB dev/install_c_bindings.py", guide)


class InstallTests(unittest.TestCase):
    """Install into a temporary prefix with the real toolchain (requires Cargo)."""

    def setUp(self):
        rust_env = _cargo_on_path()
        if rust_env is None:
            self.skipTest("requires Cargo")
        patcher = mock.patch.dict(os.environ, rust_env)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_install_layout_matches_the_templates_and_the_built_library(self):
        with tempfile.TemporaryDirectory(prefix="strfence-install-") as tmp:
            installed = installer.install(tmp, "lib", skip_build=True)
            prefix = Path(tmp).resolve()
            self.assertEqual(installed["version"], installer.crate_version(MANIFEST_TEXT))
            self.assertEqual(installed["header"].read_bytes(), (REPO / c_smoke.HEADER_DIR / "strfence.h").read_bytes())
            self.assertEqual(installed["library"].read_bytes(), (REPO / c_smoke.static_library()).read_bytes())
            self.assertEqual(installed["library"].name, c_smoke.static_library().name)
            pc_file = installed["pkgconfig"].read_text(encoding="utf-8")
            self.assertIn(f"prefix={str(prefix).replace(os.sep, '/')}\n", pc_file)
            self.assertIn(f"Version: {installed['version']}\n", pc_file)
            self.assertIn("Libs: -L${libdir} -lstrfence_ffi\n", pc_file)
            self.assertNotIn("@", pc_file)
            config = installed["cmake_config"].read_text(encoding="utf-8")
            self.assertIn("add_library(strfence::strfence STATIC IMPORTED)", config)
            self.assertNotIn("@", config)
            self.assertNotIn("@", installed["cmake_version"].read_text(encoding="utf-8"))
            if sys.platform.startswith("win"):
                self.assertNotIn("\\", pc_file)
                self.assertNotIn("\\", config)

    def test_installed_prefix_is_consumed_with_the_available_tools(self):
        # The broken Strawberry Perl `pkg-config.BAT` shim on Windows images is present but unusable.
        tools = [name for name in ("cmake",) if shutil.which(name)] + (
            ["pkg-config"] if installer.find_pkg_config(False) else []
        )
        with tempfile.TemporaryDirectory(prefix="strfence-install-") as tmp:
            installed = installer.install(tmp, "lib", skip_build=True)
            if not tools:
                # --verify fails closed instead of reporting success without a consumer.
                with self.assertRaises(RuntimeError):
                    installer.verify(installed["prefix"], "lib", installed["version"])
                return
            checks = installer.verify(installed["prefix"], "lib", installed["version"])
            self.assertEqual(len(checks), len(tools), checks)
            for check in checks:
                self.assertIn("consumer", check)


if __name__ == "__main__":
    unittest.main()
