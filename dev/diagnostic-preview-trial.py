"""Measure Strfence previews of complete Cargo compiler diagnostics."""

import json
import os
import shutil
import subprocess
import sys
from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory

from cargo_diagnostic import first_rendered_error


def resolve_cargo(env=None):
    """Locate Cargo honoring CARGO, PATH, and CARGO_HOME/bin, returning (exe, child_env)."""
    source = os.environ if env is None else env
    path_var = source.get("PATH")
    override = source.get("CARGO")
    if override:
        resolved = shutil.which(override, path=path_var)
        if not resolved:
            return override, dict(source)
        return resolved, _with_bin_dir(source, os.path.dirname(os.path.abspath(resolved)))
    resolved = shutil.which("cargo", path=path_var)
    if resolved:
        return resolved, dict(source)
    cargo_home = source.get("CARGO_HOME")
    if cargo_home:
        bin_dir = os.path.join(cargo_home, "bin")
        resolved = shutil.which("cargo", path=bin_dir)
        if resolved:
            return resolved, _with_bin_dir(source, os.path.abspath(bin_dir))
    return "cargo", dict(source)


def _with_bin_dir(source, directory):
    updated = dict(source)
    current = updated.get("PATH", "")
    parts = current.split(os.pathsep) if current else []
    if not parts or os.path.normcase(os.path.abspath(parts[0])) != os.path.normcase(os.path.abspath(directory)):
        updated["PATH"] = directory + (os.pathsep + current if current else "")
    return updated


def missing_cargo_message(env=None):
    source = os.environ if env is None else env
    override = source.get("CARGO")
    checked = f"CARGO={override!r}, PATH, and CARGO_HOME/bin" if override else "CARGO, PATH, and CARGO_HOME/bin"
    return (
        f"Could not find 'cargo' (checked {checked}). "
        "Install Rust or set PATH, CARGO, CARGO_HOME, and RUSTUP_HOME to your Rust toolchain."
    )


REPO = Path(__file__).resolve().parents[1]
PROJECT_MANIFEST = '[package]\nname = "preview-trial-{name}"\nversion = "0.0.0"\nedition = "2024"\n'
TYPE_ERROR = 'fn main() { let _: u32 = "café"; }\n'
NOISY_BUILD = """\
fn main() {
    for n in 0..80 {
        println!("cargo:warning=preview trial setup {n:02} with build output before the compiler error");
    }
}
"""
LONG_ERROR = 'compile_error!("replace the unsupported target: ' + 'é' * 2500 + '");\nfn main() {}\n'


def write_project(project, source, build_script=None, *, source_file="main.rs"):
    src = project / "src"
    src.mkdir(parents=True)
    (project / "Cargo.toml").write_text(
        PROJECT_MANIFEST.format(name=project.name),
        encoding="utf-8",
    )
    (src / source_file).write_text(source, encoding="utf-8")
    if build_script is not None:
        (project / "build.rs").write_text(build_script, encoding="utf-8")


def cargo_diagnostic(project, source, build_script):
    write_project(project, source, build_script)
    cargo, child_env = resolve_cargo()
    build_override = ["--config", "profile.dev.build-override.codegen-units=1"] if build_script is not None else []
    check = subprocess.run(
        [
            cargo, *build_override, "check", "--offline", "--color", "never", "--message-format=json",
            "--target-dir", str(project / "target"),
        ],
        cwd=project,
        env=child_env,
        capture_output=True,
    )
    if check.returncode != 101:
        raise RuntimeError(f"Expected cargo check to fail for {project.name}: {check.stderr!r}")
    if build_script is not None:
        warnings = set(check.stderr.splitlines())
        for number in range(80):
            message = f"preview trial setup {number:02} with build output before the compiler error"
            if f"warning: preview-trial-{project.name}@0.0.0: {message}".encode() not in warnings:
                raise RuntimeError(f"The noisy build did not emit {message!r}")

    diagnostic = first_rendered_error(BytesIO(check.stdout))
    if diagnostic is None:
        raise RuntimeError(f"Missing rendered compiler error for {project.name}")
    return diagnostic


def _split_lf_or_crlf_lines(data):
    """Split bytes on LF, accepting a single CR only immediately before LF."""
    parts = data.split(b"\n")
    lines = [part[:-1] if part.endswith(b"\r") else part for part in parts[:-1]]
    if parts[-1]:
        lines.append(parts[-1])
    return lines


def reported_lockfile_matches(triage_stdout, lockfile):
    """Confirm triage output ASCII JSON-quotes an absolute path referring to lockfile."""
    prefix = b"Reported lockfile: "
    matches = [line[len(prefix):] for line in _split_lf_or_crlf_lines(triage_stdout) if line.startswith(prefix)]
    if len(matches) != 1:
        return False
    raw_quoted = matches[0]
    try:
        quoted_text = raw_quoted.decode("ascii")
        reported = json.loads(quoted_text)
    except (UnicodeDecodeError, json.JSONDecodeError):
        return False
    if not isinstance(reported, str) or quoted_text != json.dumps(reported, ensure_ascii=True):
        return False
    expected = Path(lockfile)
    reported_path = Path(reported)
    if not reported_path.is_absolute() or reported_path.name != expected.name:
        return False
    try:
        expected_resolved = expected.resolve(strict=True)
        if not expected_resolved.is_file():
            return False
        if reported_path.resolve(strict=True) == expected_resolved:
            return True
    except (OSError, ValueError):
        pass
    try:
        return expected.is_file() and os.path.samefile(reported_path, expected)
    except (OSError, ValueError):
        return False


def verify_lockfile_fallback(scratch):
    project = scratch / "short"
    dependency = scratch / "lockfile-dependency"
    write_project(dependency, "pub fn value() -> u8 { 7 }\n", source_file="lib.rs")

    # Cargo resolved this dependency-free project before reporting the first type error.
    lockfile = project / "Cargo.lock"
    original_lock = lockfile.read_bytes()
    entries = [line.strip() for line in original_lock.splitlines()
               if line.strip() and not line.lstrip().startswith(b"#")]
    if entries != [b"version = 4", b"[[package]]", b'name = "preview-trial-short"', b'version = "0.0.0"']:
        raise RuntimeError("The short fixture did not produce its expected dependency-free lockfile")
    manifest = project / "Cargo.toml"
    if manifest.read_text(encoding="utf-8") != PROJECT_MANIFEST.format(name="short"):
        raise RuntimeError("The short fixture manifest changed before lockfile triage")
    with manifest.open("a", encoding="utf-8") as output:
        output.write(
            '\n[dependencies]\n'
            'preview-trial-lockfile-dependency = { path = "../lockfile-dependency" }\n'
        )
    (project / "src/main.rs").write_text(
        "fn main() { assert_eq!(preview_trial_lockfile_dependency::value(), 7); }\n",
        encoding="utf-8",
    )

    cargo, child_env = resolve_cargo()
    locked_check = [
        cargo, "check", "--offline", "--locked", "--color", "never", "--message-format=json",
        "--target-dir", str(scratch / "lockfile-target"),
    ]
    failed = subprocess.run(locked_check, cwd=project, env=child_env, capture_output=True)
    if failed.returncode != 101 or b"Cargo.lock" not in failed.stderr or b"--locked" not in failed.stderr:
        raise RuntimeError(f"Expected a locked Cargo resolution failure: {failed.stderr!r}")
    capture = project / "check.jsonl"
    stderr_capture = project / "check.stderr"
    capture.write_bytes(failed.stdout)
    stderr_capture.write_bytes(failed.stderr)
    selector = [sys.executable, "-B", str(REPO / "dev/cargo_diagnostic.py"), str(capture)]
    selection = subprocess.run(selector, capture_output=True)
    if (
        selection.returncode != 1
        or selection.stdout
        or b"no rendered compiler error found" not in selection.stderr
        or b"Inspect the saved Cargo captures." not in selection.stderr
    ):
        raise RuntimeError(f"Expected the saved-capture fallback: {selection.stdout!r}, {selection.stderr!r}")
    triage = subprocess.run(
        [*selector, "--triage-stderr", str(stderr_capture)], capture_output=True, check=True,
    )
    expected_steps = (
        b"Cargo dependency resolution blocked by --locked",
        b"Reconcile and verify: compare the affected Cargo.toml files",
        b"regenerate and review this lockfile only if intentional",
        b"correct an unexpected change in the manifest",
        b"rerun the original Cargo command with --locked",
    )
    if (
        triage.stderr
        or not reported_lockfile_matches(triage.stdout, lockfile)
        or any(step not in triage.stdout for step in expected_steps)
    ):
        raise RuntimeError(f"Missing lockfile evidence or guidance: {triage.stdout!r}, {triage.stderr!r}")
    if lockfile.read_bytes() != original_lock:
        raise RuntimeError("The rejected locked check or triage changed Cargo.lock")

    # This fixture deliberately added the path dependency. Refresh only its lockfile.
    subprocess.run([cargo, "generate-lockfile", "--offline"], cwd=project, env=child_env, capture_output=True, check=True)
    if b'preview-trial-lockfile-dependency' not in lockfile.read_bytes():
        raise RuntimeError("The intended dependency is missing from the refreshed lockfile")
    subprocess.run(locked_check, cwd=project, env=child_env, capture_output=True, check=True)
    if capture.read_bytes() != failed.stdout or stderr_capture.read_bytes() != failed.stderr:
        raise RuntimeError("The failed build's original captures changed")


def measure_preview(original, marker, target_dir):
    cargo, child_env = resolve_cargo()
    run = subprocess.run(
        [
            cargo, "run", "--config", "profile.dev.codegen-units=1", "--offline", "--quiet",
            "--example", "diagnostic_preview",
            "--target-dir", str(target_dir),
        ],
        cwd=REPO,
        # Keep previously cached intermediate files outside this trial.
        env=dict(child_env, CARGO_BUILD_BUILD_DIR=str(target_dir)),
        input=original,
        capture_output=True,
        check=True,
    )
    # These fixtures use printable ASCII, newlines and é. JSON quoting agrees
    # with Rust string debug formatting for this limited set of characters.
    original.decode("utf-8")
    prefix = original[:4096]
    try:
        text = prefix.decode("utf-8")
    except UnicodeDecodeError as error:
        # The complete diagnostic was valid, so only the final scalar can be split.
        text = prefix[:error.start].decode("utf-8")
    truncated = len(original) > 4096
    expected = (
        f"preview={json.dumps(text, ensure_ascii=False)}\n"
        f"original_bytes={len(original)}\n"
        f"truncated={str(truncated).lower()}\n"
    ).encode("utf-8")
    if run.stderr or run.stdout != expected:
        raise RuntimeError(f"Incorrect preview report: {run.stdout!r}, {run.stderr!r}")
    return len(run.stdout), truncated, marker in text


def main():
    cargo, child_env = resolve_cargo()
    if not shutil.which(cargo, path=child_env.get("PATH")):
        print(missing_cargo_message(), file=sys.stderr)
        return 1
    type_error_detail = "expected `u32`, found `&str`"
    cases = [
        ("short", TYPE_ERROR, type_error_detail, None),
        ("noisy", TYPE_ERROR, type_error_detail, NOISY_BUILD),
        ("long", LONG_ERROR, "replace the unsupported target", None),
    ]
    print("case\tdiagnostic bytes\treport bytes\ttruncated\tactionable error visible")
    truncated_count = 0
    with TemporaryDirectory(prefix="strfence-preview-trial-") as directory:
        scratch = Path(directory)
        for name, source, marker, build_script in cases:
            original = cargo_diagnostic(scratch / name, source, build_script)
            report_bytes, truncated, visible = measure_preview(original, marker, scratch / "target")
            print(f"{name}\t{len(original)}\t{report_bytes}\t{truncated}\t{visible}")
            truncated_count += truncated
            if not visible:
                raise RuntimeError(f"Preview lost the actionable error for {name}")
        verify_lockfile_fallback(scratch)
    print("Locked resolution used the saved-capture fallback and opt-in triage guidance.")
    print("The intended lock update passed the same check.")
    print(f"Truncated {truncated_count} of {len(cases)} diagnostics in this trial.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
