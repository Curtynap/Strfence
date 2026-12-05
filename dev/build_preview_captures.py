"""Build the checkout's renderer while the grouped Cargo preview CLI loads."""
import os
import shutil
import subprocess
import sys


def resolve_cargo(env=None):
    """Locate Cargo honoring CARGO, PATH, and CARGO_HOME/bin, returning (exe, child_env)."""
    source = os.environ if env is None else env
    path_var = source.get("PATH") if env is None else source.get("PATH", "")
    override = source.get("CARGO")
    if override:
        resolved = shutil.which(override, path=path_var)
        if not resolved:
            return override, None
        bin_dir = os.path.dirname(os.path.abspath(resolved))
        return resolved, _prepend_path(source, bin_dir)
    resolved = shutil.which("cargo", path=path_var)
    if resolved:
        return resolved, None
    cargo_home = source.get("CARGO_HOME")
    if cargo_home:
        bin_dir = os.path.join(cargo_home, "bin")
        resolved = shutil.which("cargo", path=bin_dir)
        if resolved:
            return resolved, _prepend_path(source, os.path.abspath(bin_dir))
    return "cargo", None


def _prepend_path(source, directory):
    current = source.get("PATH", "")
    parts = current.split(os.pathsep) if current else []
    if parts and os.path.normcase(os.path.abspath(parts[0])) == os.path.normcase(os.path.abspath(directory)):
        return dict(source)
    updated = dict(source)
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


def read_executable(lines, source):
    """Require one matching artifact followed by a successful terminal Cargo message."""
    import json

    executable = None
    finished = False
    for line in lines:
        event = json.loads(line)
        if finished or not isinstance(event, dict) or not isinstance(event.get("reason"), str) or not event["reason"]:
            raise ValueError("unexpected Cargo message")
        if event.get("reason") == "build-finished":
            if event.get("success") is not True:
                raise ValueError("Cargo reported an unsuccessful build")
            finished = True
        if event.get("reason") == "compiler-artifact":
            target = event.get("target")
            if not isinstance(target, dict):
                raise ValueError("missing Cargo artifact target")
            if (target.get("kind") == ["example"] and target.get("name") == "diagnostic_preview"
                    and isinstance(target.get("src_path"), str) and os.path.normcase(target["src_path"]) == os.path.normcase(source)):
                path = event.get("executable")
                if executable is not None or not isinstance(path, str) or "\0" in path or not os.path.isabs(path):
                    raise ValueError("invalid or duplicate diagnostic_preview artifact")
                executable = path
    if not finished or executable is None:
        raise ValueError("Cargo did not confirm an executable diagnostic_preview artifact")
    return executable


def main():
    checkout = os.path.dirname(os.path.dirname(os.path.realpath(__file__)))
    source = os.path.join(checkout, "examples", "diagnostic_preview.rs")
    args = sys.argv[1:]
    options = args[:args.index("--")] if "--" in args else args
    if "-h" in options or "--help" in options:
        from preview_captures import preview_parser
        preview_parser(build=True).parse_args()

    cargo, child_env = resolve_cargo()
    popen_kwargs = {"cwd": checkout, "stdout": subprocess.PIPE}
    if child_env is not None:
        popen_kwargs["env"] = child_env
    try:
        with subprocess.Popen([cargo, "build", "--quiet", "--example", "diagnostic_preview",
                               "--message-format=json-render-diagnostics"], **popen_kwargs) as build:
            try:
                from pathlib import Path
                from preview_captures import main as preview
                try:
                    executable = read_executable(build.stdout, source)
                    receipt_error = None
                except (ValueError, RecursionError) as error:
                    receipt_error = error
                    # Drain remaining Cargo output so its actual exit status stays observable.
                    for _ in build.stdout:
                        pass
                status = build.wait()
            except BaseException:
                build.kill()
                raise
    except FileNotFoundError:
        print(missing_cargo_message(), file=sys.stderr)
        return 1
    except OSError as error:
        print(error, file=sys.stderr)
        return 1
    if status:
        return status if status > 0 else 128 - status
    if receipt_error is not None:
        print(f"Invalid Cargo build receipt: {receipt_error}", file=sys.stderr)
        return 1
    if not os.path.isfile(executable) or not os.access(executable, os.X_OK):
        print("Cargo's reported diagnostic_preview executable is unavailable", file=sys.stderr)
        return 1
    return preview(built_renderer=Path(executable))


if __name__ == "__main__":
    raise SystemExit(main())
