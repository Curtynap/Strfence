"""Build and run the C99/C11 smoke test against the built ``strfence-ffi`` static library.

POSIX hosts compile with ``cc``. Windows hosts locate MSVC through ``vswhere``,
enter the Visual Studio developer environment, and link the extra system libraries
the Rust ``staticlib`` depends on (reported by ``rustc --print native-static-libs``).

Usage (from the repository root, after ``cargo build --release --manifest-path
bindings/c/Cargo.toml``):

    python3 -EB dev/c_smoke.py
    python3 -EB dev/c_smoke.py --toolchain 1.85.0
    python3 -EB dev/c_smoke.py --compiler clang --extra-flags "-fsanitize=undefined -fno-sanitize-recover=all"
"""

import argparse
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
HEADER_DIR = Path("bindings/c/include")
SMOKE_SOURCE = Path("bindings/c/tests/c_smoke.c")
RELEASE_DIR = Path("bindings/c/target/release")
VSWHERE_RELATIVE = Path("Microsoft Visual Studio/Installer/vswhere.exe")
VCVARS_RELATIVE = Path("VC/Auxiliary/Build/vcvars64.bat")
EXPECTED_OUTPUT = "strfence C smoke test passed"


def is_windows(platform_name=None):
    """Return whether ``platform_name`` (default: this host) is a Windows platform."""
    name = sys.platform if platform_name is None else platform_name
    return name in ("win32", "cygwin") or str(name).startswith("win")


def static_library(platform_name=None):
    """Return the static library path for ``platform_name`` relative to the repository root."""
    return RELEASE_DIR / ("strfence_ffi.lib" if is_windows(platform_name) else "libstrfence_ffi.a")


def smoke_executable(name, platform_name=None):
    """Return the smoke executable file name for ``platform_name`` (``.exe`` on Windows)."""
    return Path(f"{name}.exe" if is_windows(platform_name) else name)


def posix_command(source, library, include_dir, executable, compiler="cc", extra_flags=()):
    """Return the POSIX ``cc`` command that compiles and links the smoke test.

    ``extra_flags`` (for example ``-fsanitize=undefined``) follow the warning flags and
    precede the include path, sources, and libraries.
    """
    return [
        compiler, "-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror",
        *extra_flags,
        f"-I{include_dir}", str(source), str(library), "-lpthread", "-ldl", "-lm",
        f"-o{executable}",
    ]


def parse_native_static_libs(output):
    """Extract the system libraries from ``rustc --print native-static-libs`` output.

    Accepts both GNU-style ``-lfoo`` tokens and MSVC-style ``foo.lib`` tokens while
    ignoring link directories, frameworks, and linker flags.
    """
    libs = []
    for line in output.splitlines():
        if "native-static-libs" not in line:
            continue
        payload = line.split("native-static-libs", 1)[1].lstrip(" :")
        for token in payload.split():
            if token.startswith("-l"):
                name = token[2:]
                libs.append(f"{name}.lib")
            elif re.fullmatch(r"[A-Za-z0-9_.+-]+\.lib", token, re.IGNORECASE):
                libs.append(token)
    # Preserve order while dropping duplicates.
    seen = set()
    ordered = []
    for lib in libs:
        if lib.lower() not in seen:
            seen.add(lib.lower())
            ordered.append(lib)
    return ordered


def cargo_env(toolchain=None):
    """Return an environment selecting ``toolchain`` through ``RUSTUP_TOOLCHAIN``."""
    env = dict(os.environ)
    if toolchain:
        env["RUSTUP_TOOLCHAIN"] = toolchain
    return env


def cargo_native_static_libs_output(manifest, toolchain=None):
    """Return the raw stderr of ``cargo rustc --print native-static-libs`` for ``manifest``."""
    completed = subprocess.run(
        [
            "cargo", "rustc", "--release", "--offline", "--manifest-path", manifest,
            "--", "--print", "native-static-libs",
        ],
        cwd=REPO,
        env=cargo_env(toolchain),
        capture_output=True,
        text=True,
    )
    if completed.returncode:
        sys.stderr.write(completed.stdout)
        sys.stderr.write(completed.stderr)
        raise RuntimeError("cargo rustc --print native-static-libs failed")
    return completed.stderr


def cargo_native_static_libs(manifest, toolchain=None):
    """Return the extra system libraries the staticlib needs on this target."""
    return parse_native_static_libs(cargo_native_static_libs_output(manifest, toolchain))


def vswhere_path(program_files_x86=None):
    """Return the absolute ``vswhere.exe`` path or ``None`` when it is not installed."""
    root = program_files_x86 or os.environ.get("ProgramFiles(x86)")
    if not root:
        return None
    candidate = Path(root) / VSWHERE_RELATIVE
    return candidate if candidate.is_file() else None


def vs_installation_path(vswhere):
    """Return the latest Visual Studio installation path that provides the MSVC toolset."""
    completed = subprocess.run(
        [
            str(vswhere), "-latest", "-products", "*",
            "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property", "installationPath",
        ],
        capture_output=True,
        text=True,
    )
    if completed.returncode or not completed.stdout.strip():
        return None
    return Path(completed.stdout.strip().splitlines()[0])


def msvc_batch(source, library, include_dir, executable, vcvars, native_libs):
    """Return a Windows batch script that enters the MSVC environment and builds the smoke test."""
    link_libs = " ".join([f'"{library}"', *native_libs])
    return "\n".join(
        [
            "@echo off",
            f'call "{vcvars}"',
            "if errorlevel 1 exit /b 1",
            # /MD matches the dynamic CRT that Rust's MSVC staticlib links by default.
            (
                f'cl /nologo /std:c11 /W4 /WX /MD /I"{include_dir}" '
                f'"{source}" {link_libs} /Fe:"{executable}"'
            ),
            "if errorlevel 1 exit /b 1",
        ]
    )


def run_batch(script_text, working_dir):
    """Write ``script_text`` to a temporary .bat file and run it, streaming its output."""
    working_dir = Path(working_dir)
    working_dir.mkdir(parents=True, exist_ok=True)
    batch = working_dir / "build_smoke.bat"
    batch.write_text(script_text, encoding="ascii")
    completed = subprocess.run(["cmd", "/c", str(batch)], cwd=working_dir, text=True)
    return completed.returncode


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--toolchain", help="rustup toolchain used to report native static libraries")
    parser.add_argument("--skip-build", action="store_true", help="do not rebuild the static library")
    parser.add_argument("--compiler", default="cc", help="POSIX C compiler (default: cc)")
    parser.add_argument(
        "--extra-flags",
        default="",
        help="extra compiler and linker flags for the POSIX build, for sanitizer runs",
    )
    args = parser.parse_args(argv)

    library = static_library()
    if not args.skip_build or not (REPO / library).is_file():
        build = subprocess.run(
            ["cargo", "build", "--release", "--offline", "--manifest-path", "bindings/c/Cargo.toml"],
            cwd=REPO,
            env=cargo_env(args.toolchain),
        )
        if build.returncode:
            return build.returncode
    if not (REPO / library).is_file():
        sys.stderr.write(f"missing static library: {library}\n")
        return 1

    # A cleanup failure (transient Windows file locks) must not mask the compiler's diagnostic.
    with tempfile.TemporaryDirectory(prefix="strfence-c-smoke-", ignore_cleanup_errors=True) as tmp:
        exe_dir = Path(tmp)
        executable = exe_dir / smoke_executable("c_smoke")
        if os.name == "nt":
            vswhere = vswhere_path()
            installation = vs_installation_path(vswhere) if vswhere else None
            if installation is None:
                sys.stderr.write("MSVC not found: vswhere.exe or a VC Tools installation is missing\n")
                return 1
            vcvars = installation / VCVARS_RELATIVE
            native_libs = cargo_native_static_libs("bindings/c/Cargo.toml", args.toolchain)
            script = msvc_batch(
                REPO / SMOKE_SOURCE,
                REPO / library,
                REPO / HEADER_DIR,
                executable,
                vcvars,
                native_libs,
            )
            if run_batch(script, exe_dir):
                return 1
        else:
            if shutil.which(args.compiler) is None:
                sys.stderr.write(f"{args.compiler} not found on PATH\n")
                return 1
            command = posix_command(
                REPO / SMOKE_SOURCE,
                REPO / library,
                REPO / HEADER_DIR,
                executable,
                compiler=args.compiler,
                extra_flags=shlex.split(args.extra_flags),
            )
            compiled = subprocess.run(command, cwd=REPO)
            if compiled.returncode:
                return compiled.returncode

        ran = subprocess.run([str(executable)], cwd=exe_dir, capture_output=True, text=True)
        sys.stdout.write(ran.stdout)
        sys.stderr.write(ran.stderr)
        if ran.returncode:
            return ran.returncode
        if EXPECTED_OUTPUT not in ran.stdout:
            sys.stderr.write(f"smoke binary ran without reporting '{EXPECTED_OUTPUT}'\n")
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
