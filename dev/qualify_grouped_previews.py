"""Qualify grouped preview delivery with native Cargo failures. See --help."""
import argparse
import json
import os
from pathlib import Path, PureWindowsPath
import platform
import shutil
import struct
import subprocess
import sys
import tempfile


class QualificationError(Exception):
    pass


def require(condition, detail):
    if not condition:
        raise QualificationError(detail)


def resolve_tool(name, env):
    """Locate a Rust tool honoring CARGO/RUSTC, PATH, and CARGO_HOME/bin."""
    path_var = env.get("PATH")
    override = env.get(name.upper())
    if override:
        resolved = shutil.which(override, path=path_var)
    else:
        resolved = shutil.which(name, path=path_var)
        if not resolved and env.get("CARGO_HOME"):
            resolved = shutil.which(name, path=os.path.join(env["CARGO_HOME"], "bin"))
    if not resolved:
        checked = f"{name.upper()}={override!r}, PATH, and CARGO_HOME/bin" if override else f"{name.upper()}, PATH, and CARGO_HOME/bin"
        raise QualificationError(
            f"Could not find {name!r} (checked {checked}). "
            "Install Rust or set PATH, CARGO, CARGO_HOME, and RUSTUP_HOME."
        )
    bin_dir = os.path.dirname(os.path.abspath(resolved))
    current = env.get("PATH", "")
    parts = current.split(os.pathsep) if current else []
    if not parts or os.path.normcase(os.path.abspath(parts[0])) != os.path.normcase(bin_dir):
        env["PATH"] = bin_dir + (os.pathsep + current if current else "")
    return resolved


def run(command, cwd, receipts, name, env):
    result = subprocess.run(command, cwd=cwd, env=env, capture_output=True, timeout=90)
    (receipts / (name + ".stdout")).write_bytes(result.stdout)
    (receipts / (name + ".stderr")).write_bytes(result.stderr)
    (receipts / (name + ".exit")).write_text(str(result.returncode) + "\n", encoding="ascii")
    return result


def _matches_planted_failure(message, marker):
    spans = message.get("spans")
    if not isinstance(spans, list) or not spans or not isinstance(spans[0], dict):
        return False
    file_name = spans[0].get("file_name")
    return (
        message.get("message") == marker
        and isinstance(file_name, str)
        and PureWindowsPath(file_name).as_posix() == "src/lib.rs"
    )


def _stage_checkout(checkout, staged):
    """Copy minimal crate and preview CLI files so qualification never mutates `checkout`."""
    staged.mkdir(parents=True, exist_ok=True)
    for rel in (
        "Cargo.toml",
        "Cargo.lock",
        "README.md",
        "build.rs",
        ".cargo/config.toml",
        "examples/diagnostic_preview.rs",
        "dev/preview_captures.py",
        "dev/build_preview_captures.py",
        "dev/cargo_diagnostic.py",
    ):
        src_path = checkout / rel
        if src_path.is_file():
            dest = staged / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src_path, dest)
    src_dir = checkout / "src"
    if src_dir.is_dir():
        for src_path in sorted(p for p in src_dir.rglob("*") if p.is_file()):
            dest = staged / src_path.relative_to(checkout)
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src_path, dest)
    return staged


def cargo_failures(root, receipts, env, cargo_bin="cargo"):
    fields = []
    fallbacks = []
    for name in ("alpha", "bravo"):
        package = root / name
        (package / "src").mkdir(parents=True)
        manifest = package / "Cargo.toml"
        toml = f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
        manifest.write_bytes(toml.encode())
        marker = "é-" + name * (2 if name == "alpha" else 920)
        (package / "src/lib.rs").write_bytes(f'compile_error!("{marker}");\n'.encode())
        command = [cargo_bin, "check", "--offline", "--color", "never", "--message-format=json"]
        error = run(command, package, receipts, name, env)
        messages = [json.loads(line) for line in error.stdout.splitlines()]
        require(error.returncode == 101 and messages[-1] == {"reason": "build-finished", "success": False},
                f"{name} did not produce a completed Cargo failure")
        message = next(m["message"] for m in messages if m["reason"] == "compiler-message"
                       and m["message"]["level"] == "error")
        require(_matches_planted_failure(message, marker),
                f"{name} first error differs from the planted compiler failure")
        fields.append(message["rendered"].encode())
        manifest.write_bytes(toml.replace("0.1.0", "0.2.0").encode())
        lock = run([*command, "--locked"], package, receipts, name + "-locked", env)
        path = str(package / "Cargo.lock")
        require(lock.returncode == 101 and path.encode() in lock.stderr and b"--locked" in lock.stderr,
                f"{name} did not fail on its own stale lockfile")
        require(not any(json.loads(row).get("reason") == "compiler-message" for row in lock.stdout.splitlines()),
                "lockfile control produced a competing compiler diagnostic")
        # The independently known absolute path is part of the generated fixture.
        fallbacks.append(("Cargo dependency resolution blocked by --locked\nReported lockfile: "
                          + json.dumps(path, ensure_ascii=True) + "\n\n"
                          "Reconcile and verify: compare the affected Cargo.toml files and this Cargo.lock with the intended "
                          "dependency change, regenerate and review this lockfile only if intentional or correct an unexpected "
                          "change in the manifest, then rerun the original Cargo command with --locked to verify.\n").encode())
    require(len(fields[0]) < 4096 < len(fields[1]), "fixture did not exercise both renderer sizes")
    return fields, fallbacks


def compare_group(result, saved, fields, reports, errors):
    require(result.returncode == int(bool(errors)), "unexpected group exit")
    require(result.stdout == b"".join(reports), "wrong reports or occurrence order")
    require(result.stderr == b"".join(errors), "wrong renderer error or extra stderr")
    names = [f"{number:04}.diagnostic" for number in range(1, len(fields) + 1)]
    require(sorted(p.name for p in saved.iterdir()) == names, "wrong saved occurrence inventory")
    for name, field in zip(names, fields):
        require((saved / name).read_bytes() == field, f"{name} belongs to a different capture or is incomplete")


def expected_report(field, cap):
    # Rust Debug and JSON string escaping agree for this fixture's alphabet.
    text = field.decode("utf-8")
    require(all(" " <= ch <= "~" or ch in "é\t\n\r" for ch in text),
            "unexpected fixture character in the independent report check")
    prefix = field[:int(cap)].decode("utf-8", errors="ignore")
    truncated = str(len(prefix) != len(text)).lower()
    return (f"preview={json.dumps(prefix, ensure_ascii=False)}\n"
            f"original_bytes={len(field)}\ntruncated={truncated}\n").encode()


def qualify(checkout, root, receipts, env, case_parent):
    cargo_bin = resolve_tool("cargo", env)
    rustc_bin = resolve_tool("rustc", env)
    rust = run([rustc_bin, "-vV"], root, receipts, "rustc", env)
    cargo = run([cargo_bin, "-Vv"], root, receipts, "cargo", env)
    require(not (rust.returncode or cargo.returncode), "missing native toolchain")
    if sys.platform == "win32":
        supported_hosts = (b"host: x86_64-pc-windows-msvc", b"host: aarch64-pc-windows-msvc")
        require(all(any(host in r.stdout for host in supported_hosts) for r in (rust, cargo)),
                "requires native 64-bit Windows MSVC (x86_64 or aarch64)")
    fields, locks = cargo_failures(root, receipts, env, cargo_bin=cargo_bin)
    staged = _stage_checkout(checkout, root / "checkout")
    locked = ["--locked"] if (staged / "Cargo.lock").is_file() else []
    build = run([cargo_bin, "build", *locked, "--offline", "--quiet", "--example", "diagnostic_preview",
                 "--message-format=json-render-diagnostics"], staged, receipts, "build", env)
    require(build.returncode == 0, "could not build the reference renderer")
    artifacts = [r for r in map(json.loads, build.stdout.splitlines()) if r.get("reason") == "compiler-artifact"
                 and r["target"]["name"] == "diagnostic_preview" and r["target"]["kind"] == ["example"]]
    require(len(artifacts) == 1 and artifacts[0].get("fresh") is False and artifacts[0].get("executable"),
            "Cargo must compile the reference renderer in the isolated target")
    executable = Path(artifacts[0]["executable"])
    require(executable.is_file(), "missing reference renderer")
    prepared = [sys.executable, "-B", staged / "dev/preview_captures.py", "--renderer", executable]
    built = [sys.executable, "-B", staged / "dev/build_preview_captures.py"]

    def group(name, cli, inputs, expected, caps, options):
        reports, errors = [], []
        for number, (field, cap) in enumerate(zip(expected, caps), 1):
            error = b"--max-bytes requires a non-negative integer that fits usize\n" if cap == "bad" else b""
            report = b"" if error else expected_report(field, cap)
            ref = subprocess.run([executable, "--max-bytes", cap], input=field, capture_output=True, timeout=10)
            if (ref.returncode, ref.stdout, ref.stderr) != (int(bool(error)), report, error):
                label = receipts / f"{name}-reference-{number:04d}"
                label.with_suffix(".stdout").write_bytes(ref.stdout)
                label.with_suffix(".expected").write_bytes(report)
                label.with_suffix(".stderr").write_bytes(ref.stderr)
                label.with_suffix(".exit").write_text(str(ref.returncode) + "\n", encoding="ascii")
                raise QualificationError(f"{name} reference {number} disagrees with the independent report for cap {cap}")
            reports.append(report)
            errors.append(error)
        destination = receipts / (name + "-fields")
        result = run([*cli, "--output-dir", destination, *options, "--", *inputs], root, receipts, name, env)
        compare_group(result, destination, expected, reports, [e for e in errors if e])

    def rejected(name, inputs, options, option):
        destination = receipts / (name + "-fields")
        result = run([*prepared, "--output-dir", destination, *options, "--", *inputs], root, receipts, name, env)
        require(result.returncode == 2 and not result.stdout and not destination.exists()
                and f"each {option} must identify a distinct input capture".encode() in result.stderr,
                f"{name} accepted or misidentified an invalid capture binding")

    a, b = (receipts / (name + ".stdout") for name in ("alpha", "bravo"))
    lock = receipts / "alpha-locked.stdout"
    bad = root / "invalid cap.jsonl"
    shutil.copyfile(a, bad)
    split = root / "split scalar.jsonl"
    shutil.copyfile(a, split)
    split_cap = str(fields[0].index("é".encode()) + 1)
    options = ["--max-bytes", "32", "--capture-max-bytes", a, "0", "--capture-max-bytes", b, "+4294967296",
               "--capture-max-bytes", bad, "bad", "--capture-max-bytes", split, split_cap,
               "--triage-stderr", lock, receipts / "alpha-locked.stderr"]
    for label, cli in (("prepared", prepared), ("build-entry", built)):
        for mode, flags in (("single", []), ("framed", ["--batch-preview"])):
            group(label + "-" + mode, cli, [a, b, bad, lock, split, a],
                  [fields[0], fields[1], fields[0], locks[0], fields[0], fields[0]],
                  ["0", "+4294967296", "bad", "32", split_cap, "0"], options + flags)

    # Exclusive creation detects the actual directory behavior without changing its settings.
    with tempfile.TemporaryDirectory(dir=case_parent or root) as directory:
        upper, lower = (Path(directory) / name for name in ("Case.jsonl", "case.jsonl"))
        upper.write_bytes((receipts / "alpha-locked.stdout").read_bytes())
        try:
            with lower.open("xb") as stream:
                stream.write((receipts / "bravo-locked.stdout").read_bytes())
        except FileExistsError:
            require(upper.samefile(lower), "the alternate spelling must address the original capture")
            # WindowsPath folds case on the ordinary Windows volume.
            if sys.platform == "win32":
                group("case-alias", prepared, [upper, lower], [locks[0], locks[0]], ["7", "7"],
                      ["--capture-max-bytes", lower, "7", "--triage-stderr", upper, receipts / "alpha-locked.stderr"])
                rejected("alias-duplicate", [upper, lower], ["--capture-max-bytes", upper, "7",
                         "--capture-max-bytes", lower, "9"], "--capture-max-bytes")
            return "unavailable on this directory"
        require(not upper.samefile(lower), "two distinct capture files required")
        group("case-sensitive", prepared, [upper, lower, upper], [locks[0], locks[1], locks[0]], ["0", "128", "0"],
              ["--batch-preview", "--capture-max-bytes", upper, "0", "--capture-max-bytes", lower, "128",
               "--triage-stderr", upper, receipts / "alpha-locked.stderr",
               "--triage-stderr", lower, receipts / "bravo-locked.stderr"])
        rejected("unenrolled-spelling", [upper], ["--capture-max-bytes", lower, "5"], "--capture-max-bytes")
        return "passed"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", type=Path, help="new directory for raw output, exit codes and all saved fields")
    parser.add_argument("--rehearse", action="store_true", help="allow a non-Windows correctness rehearsal")
    parser.add_argument("--case-parent", type=Path, help="existing parent for a temporary case-sensitive directory")
    parser.add_argument("--require-case-pair", action="store_true", help="fail if the case-sensitive probe is unavailable")
    args = parser.parse_args()
    if (sys.platform != "win32" and not args.rehearse) or struct.calcsize("P") != 8:
        parser.error("requires native 64-bit Windows or an explicit 64-bit rehearsal")
    receipts = args.receipts.resolve()
    receipts.mkdir(mode=0o700)
    summary = {"platform": sys.platform, "architecture": platform.machine(), "python": sys.version, "qualified": False}
    try:
        with tempfile.TemporaryDirectory(prefix="Strfence é ") as temp:
            root = Path(temp).resolve()
            env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_TERM_COLOR="never",
                       CARGO_TARGET_DIR=str(root / "target"), CARGO_BUILD_BUILD_DIR=str(root / "target"))
            result = qualify(Path(__file__).resolve().parents[1], root, receipts, env, args.case_parent)
            summary["case_sensitive_pair"] = result
            require(not args.require_case_pair or result == "passed", result)
            summary["qualified"] = True
    except (QualificationError, OSError, ValueError, KeyError, IndexError, StopIteration, subprocess.SubprocessError) as error:
        summary["failure"] = str(error)
    output = json.dumps(summary, indent=2) + "\n"
    (receipts / "result.json").write_text(output, encoding="utf-8")
    print(output, end="")
    return int(not summary["qualified"])


if __name__ == "__main__":
    sys.exit(main())
