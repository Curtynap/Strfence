"""Install the strfence C FFI header and static library into a prefix together with
pkg-config and CMake package metadata, optionally verifying the prefix as a consumer.

    python3 -EB dev/install_c_bindings.py --prefix "$RUNNER_TEMP/strfence-install" \\
        [--libdir lib] [--toolchain 1.85.0] [--skip-build] \\
        [--verify [--require-pkg-config] [--require-cmake]]

Layout produced under ``--prefix``:

    include/strfence.h
    <libdir>/libstrfence_ffi.a            (strfence_ffi.lib on Windows)
    <libdir>/pkgconfig/strfence.pc
    <libdir>/cmake/strfence/strfenceConfig.cmake
    <libdir>/cmake/strfence/strfenceConfigVersion.cmake

Consumers then build with ``pkg-config --cflags --libs strfence`` (with
``PKG_CONFIG_PATH=<prefix>/<libdir>/pkgconfig``) or ``find_package(strfence CONFIG
REQUIRED)`` in CMake (with ``CMAKE_PREFIX_PATH=<prefix>`` for ``lib``/``lib64``
installs, or ``strfence_DIR=<prefix>/<libdir>/cmake/strfence`` for any other
``--libdir``); ``dev/c-consumer`` is the reference CMake consumer. ``--verify`` builds and runs the C smoke test both ways
against the fresh prefix (with whichever of pkg-config or CMake is installed) and
never writes into the repository.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import c_smoke

REPO = c_smoke.REPO
ROOT_MANIFEST = Path("Cargo.toml")
MANIFEST = Path("bindings/c/Cargo.toml")
TEMPLATE_PC = Path("bindings/c/strfence.pc.in")
TEMPLATE_CONFIG = Path("bindings/c/cmake/strfenceConfig.cmake.in")
TEMPLATE_VERSION = Path("bindings/c/cmake/strfenceConfigVersion.cmake.in")
CMAKE_CONSUMER = Path("dev/c-consumer")
EXPECTED_OUTPUT = c_smoke.EXPECTED_OUTPUT


def crate_version(manifest_text):
    """Return the ``[package] version`` of a Cargo manifest."""
    match = re.search(r'^version\s*=\s*"([^"]+)"', manifest_text, re.MULTILINE)
    if not match:
        raise ValueError("manifest has no package version")
    return match.group(1)


def manifest_field(manifest_text, field):
    """Return a quoted ``[package]`` string field or an empty string."""
    match = re.search(rf'^{re.escape(field)}\s*=\s*"([^"]*)"', manifest_text, re.MULTILINE)
    return match.group(1) if match else ""


def render(template_text, mapping):
    """Replace ``@KEY@`` placeholders; fail closed when one is left unresolved."""
    rendered = template_text
    for key, value in mapping.items():
        rendered = rendered.replace(f"@{key}@", value)
    leftovers = sorted(set(re.findall(r"@[A-Z_]+@", rendered)))
    if leftovers:
        raise ValueError(f"unresolved template placeholders: {leftovers}")
    return rendered


def native_link_flags(output):
    """Return the ``Libs.private`` tokens for ``rustc --print native-static-libs`` output."""
    flags = []
    for line in output.splitlines():
        if "native-static-libs" not in line:
            continue
        for token in line.split("native-static-libs", 1)[1].lstrip(" :").split():
            if token.startswith("-l") or re.fullmatch(r"[A-Za-z0-9_.+-]+\.lib", token, re.IGNORECASE):
                if token not in flags:
                    flags.append(token)
    return flags


def pc_requires(private_flags):
    """Return ``Libs.private`` for pkg-config (``-lfoo`` tokens; ``foo.lib`` becomes ``-lfoo``)."""
    out = []
    for token in private_flags:
        name = token[2:] if token.startswith("-l") else token[:-4]
        flag = f"-l{name}"
        if flag.lower() not in {entry.lower() for entry in out}:
            out.append(flag)
    return " ".join(out)


def render_pkgconfig(prefix, libdir, version, description, repository, private_flags):
    return render(
        (REPO / TEMPLATE_PC).read_text(encoding="utf-8"),
        {
            # pkg-config files use forward slashes on every platform.
            "PREFIX": str(prefix).replace("\\", "/"),
            "LIBDIR": Path(libdir).as_posix(),
            "VERSION": version,
            "DESCRIPTION": description,
            "REPOSITORY": repository,
            "PRIVATE_LIBS": pc_requires(private_flags),
        },
    )


def render_cmake(prefix, libdir, library_name, version, private_flags):
    config = render(
        (REPO / TEMPLATE_CONFIG).read_text(encoding="utf-8"),
        {
            "VERSION": version,
            "PREFIX": str(prefix).replace("\\", "/"),
            "LIBRARY_PATH": (Path(prefix) / libdir / library_name).as_posix(),
            # CMake lists are semicolon-separated; a space-separated string is one
            # item, which MSBuild then rejects as a single unknown library name.
            "PRIVATE_LIBS": ";".join(private_flags),
        },
    )
    version_file = render(
        (REPO / TEMPLATE_VERSION).read_text(encoding="utf-8"),
        {"VERSION": version},
    )
    return config, version_file


def install(prefix, libdir="lib", toolchain=None, skip_build=False):
    """Build (unless ``skip_build``) and install the header, library, and metadata. Returns paths."""
    prefix = Path(prefix).resolve()
    manifest_text = (REPO / MANIFEST).read_text(encoding="utf-8")
    version = crate_version(manifest_text)
    description = manifest_field(manifest_text, "description")
    repository = manifest_field(manifest_text, "repository") or manifest_field(
        (REPO / ROOT_MANIFEST).read_text(encoding="utf-8"), "repository"
    )
    if not repository:
        raise ValueError("no repository URL for the pkg-config metadata")

    library = c_smoke.static_library()
    if not skip_build or not (REPO / library).is_file():
        build = subprocess.run(
            ["cargo", "build", "--release", "--offline", "--manifest-path", str(MANIFEST)],
            cwd=REPO,
            env=c_smoke.cargo_env(toolchain),
        )
        if build.returncode:
            raise RuntimeError(f"cargo build failed with status {build.returncode}")

    private_flags = native_link_flags(c_smoke.cargo_native_static_libs_output(str(MANIFEST), toolchain))

    include_dir = prefix / "include"
    lib_dir = prefix / libdir
    pkgconfig_dir = lib_dir / "pkgconfig"
    cmake_dir = lib_dir / "cmake" / "strfence"
    for directory in (include_dir, lib_dir, pkgconfig_dir, cmake_dir):
        directory.mkdir(parents=True, exist_ok=True)

    header = include_dir / "strfence.h"
    shutil.copyfile(REPO / c_smoke.HEADER_DIR / "strfence.h", header)
    installed_lib = lib_dir / library.name
    shutil.copyfile(REPO / library, installed_lib)
    (pkgconfig_dir / "strfence.pc").write_text(
        render_pkgconfig(prefix, libdir, version, description, repository, private_flags),
        encoding="utf-8",
    )
    config, version_file = render_cmake(prefix, libdir, library.name, version, private_flags)
    (cmake_dir / "strfenceConfig.cmake").write_text(config, encoding="utf-8")
    (cmake_dir / "strfenceConfigVersion.cmake").write_text(version_file, encoding="utf-8")
    return {
        "prefix": prefix,
        "libdir": libdir,
        "header": header,
        "library": installed_lib,
        "pkgconfig": pkgconfig_dir / "strfence.pc",
        "cmake_config": cmake_dir / "strfenceConfig.cmake",
        "cmake_version": cmake_dir / "strfenceConfigVersion.cmake",
        "version": version,
    }


def _run(command, cwd, env=None):
    """Run ``command`` and return its stdout; raise with the captured output on failure."""
    command = [str(part) for part in command]
    completed = subprocess.run(command, cwd=cwd, env=env, capture_output=True, text=True)
    if completed.returncode:
        raise RuntimeError(
            f"command failed ({completed.returncode}): {' '.join(command[:3])}\n"
            f"{completed.stdout}{completed.stderr}"
        )
    return completed.stdout


def run_smoke(executable, cwd):
    """Run a freshly built smoke binary and require its success line."""
    output = _run([executable], cwd)
    if EXPECTED_OUTPUT not in output:
        raise RuntimeError(f"{Path(executable).name} ran without reporting '{EXPECTED_OUTPUT}'")


def find_tool(name, required):
    """Return the absolute path of ``name`` on PATH, or ``None`` when absent and not ``required``."""
    path = shutil.which(name)
    if path is None and required:
        raise RuntimeError(f"{name} not found on PATH")
    return path


def find_pkg_config(required):
    """Return a *working* ``pkg-config`` path, or ``None`` when absent, not ``required``.

    Windows runner images ship a broken ``pkg-config.BAT`` shim with Strawberry Perl; a
    tool that fails ``--version`` is treated as missing so the CMake consumer still runs.
    """
    path = find_tool("pkg-config", required)
    if path is None:
        return None
    probe = subprocess.run([path, "--version"], capture_output=True, text=True)
    if probe.returncode == 0:
        return path
    detail = (probe.stderr or probe.stdout).strip().splitlines()
    if required:
        raise RuntimeError(f"pkg-config at {path} is not usable: {detail[-1] if detail else 'exit ' + str(probe.returncode)}")
    sys.stderr.write(f"note: ignoring unusable pkg-config at {path}; skipping the pkg-config consumer\n")
    return None


def pkg_config(pkg_config_exe, pc_dir, *arguments):
    """Return the ``pkg-config`` tokens for ``arguments`` against ``pc_dir``."""
    env = dict(os.environ)
    existing = env.get("PKG_CONFIG_PATH")
    env["PKG_CONFIG_PATH"] = os.pathsep.join([str(pc_dir), *([existing] if existing else [])])
    return _run([pkg_config_exe, *arguments], cwd=REPO, env=env).split()


def verify_pkgconfig_consumer(pkg_config_exe, pc_dir, version, build_dir):
    """Build and run the smoke test from ``pkg-config --cflags`` / ``--static --libs`` alone."""
    pc_dir = Path(pc_dir).resolve()
    build_dir = Path(build_dir)
    build_dir.mkdir(parents=True, exist_ok=True)
    reported = pkg_config(pkg_config_exe, pc_dir, "--modversion", "strfence")
    if reported != [version]:
        raise RuntimeError(f"pkg-config reports version {reported} instead of {version}")
    libdir = pkg_config(pkg_config_exe, pc_dir, "--variable=libdir", "strfence")
    if libdir != [str(pc_dir.parent)]:
        raise RuntimeError(f"pkg-config libdir is {libdir} instead of {pc_dir.parent}")
    cflags = pkg_config(pkg_config_exe, pc_dir, "--cflags", "strfence")
    libs = pkg_config(pkg_config_exe, pc_dir, "--static", "--libs", "strfence")
    executable = build_dir / c_smoke.smoke_executable("pkgconfig_smoke", sys.platform).name
    command = [
        "cc", "-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror",
        *cflags, str(REPO / c_smoke.SMOKE_SOURCE), *libs, f"-o{executable}",
    ]
    _run(command, cwd=build_dir)
    run_smoke(executable, build_dir)
    return "pkg-config consumer (cc $(pkg-config --cflags strfence) ... $(pkg-config --static --libs strfence))"


# CMake searches <prefix>/(lib|lib64|share)/cmake/<name>* by default; any other libdir
# needs the package directory named explicitly through <name>_DIR.
CMAKE_DEFAULT_LIBDIRS = ("lib", "lib64")


def cmake_configure_arguments(cmake, prefix, libdir, build_dir):
    """Return the ``cmake`` configure command that makes the package in ``prefix`` discoverable."""
    arguments = [
        cmake, "-S", str(REPO / CMAKE_CONSUMER), "-B", str(build_dir),
        f"-DCMAKE_PREFIX_PATH={prefix}",
    ]
    if libdir not in CMAKE_DEFAULT_LIBDIRS:
        arguments.append(f"-Dstrfence_DIR={(Path(prefix) / libdir / 'cmake' / 'strfence').as_posix()}")
    return arguments


def verify_cmake_consumer(cmake, prefix, libdir, build_dir):
    """Configure, build, and run ``dev/c-consumer`` against ``prefix`` with ``find_package``."""
    build_dir = Path(build_dir)
    build_dir.mkdir(parents=True, exist_ok=True)
    configure = cmake_configure_arguments(cmake, prefix, libdir, build_dir)
    _run(configure, cwd=build_dir)
    _run([cmake, "--build", str(build_dir), "--config", "Release"], cwd=build_dir)
    built = sorted(path for path in build_dir.rglob("c_smoke*") if path.is_file() and path.suffix in ("", ".exe"))
    if len(built) != 1:
        raise RuntimeError(f"expected exactly one built c_smoke binary, found {built}")
    run_smoke(built[0], build_dir)
    return f"CMake consumer ({CMAKE_CONSUMER.as_posix()}: find_package(strfence CONFIG REQUIRED))"


def verify(prefix, libdir, version, require_pkg_config=False, require_cmake=False):
    """Exercise the installed prefix as a consumer. Returns the list of checks performed."""
    pkg_config_exe = find_pkg_config(require_pkg_config)
    cmake = find_tool("cmake", require_cmake)
    if pkg_config_exe is None and cmake is None:
        raise RuntimeError("--verify found neither pkg-config nor CMake on PATH")
    checks = []
    with tempfile.TemporaryDirectory(prefix="strfence-c-consumer-") as tmp:
        pc_dir = Path(prefix).resolve() / libdir / "pkgconfig"
        if pkg_config_exe is not None:
            checks.append(verify_pkgconfig_consumer(pkg_config_exe, pc_dir, version, Path(tmp) / "pkgconfig"))
        if cmake is not None:
            checks.append(verify_cmake_consumer(cmake, Path(prefix).resolve(), libdir, Path(tmp) / "cmake"))
    return checks


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("--prefix", required=True, type=Path, help="installation prefix")
    parser.add_argument("--libdir", default="lib", help="library directory relative to the prefix")
    parser.add_argument("--toolchain", help="rustup toolchain for the release build")
    parser.add_argument("--skip-build", action="store_true", help="reuse the existing release static library")
    parser.add_argument(
        "--verify",
        action="store_true",
        help="after installing, build and run the C smoke test as a consumer of the prefix",
    )
    parser.add_argument("--require-pkg-config", action="store_true", help="fail when --verify cannot use pkg-config")
    parser.add_argument("--require-cmake", action="store_true", help="fail when --verify cannot use CMake")
    args = parser.parse_args(argv)
    if args.libdir.startswith(("/", "\\")) or ".." in Path(args.libdir).parts:
        parser.error("--libdir must be a relative path inside the prefix")
    if (args.require_pkg_config or args.require_cmake) and not args.verify:
        parser.error("--require-pkg-config and --require-cmake need --verify")
    try:
        installed = install(args.prefix, args.libdir, args.toolchain, args.skip_build)
        checks = (
            verify(
                installed["prefix"],
                installed["libdir"],
                installed["version"],
                require_pkg_config=args.require_pkg_config,
                require_cmake=args.require_cmake,
            )
            if args.verify
            else []
        )
    except (RuntimeError, ValueError) as err:
        print(f"Install failed: {err}", file=sys.stderr)
        return 1
    for key in ("header", "library", "pkgconfig", "cmake_config", "cmake_version"):
        print(f"{key}: {installed[key]}")
    for check in checks:
        print(f"verified: {check}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
