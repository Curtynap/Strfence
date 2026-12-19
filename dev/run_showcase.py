"""Run Strfence's offline, deterministic end-to-end capability showcase.

Requires Python 3.11+ (for stdlib ``tomllib``) and an offline-capable Rust
toolchain (``cargo`` and ``rustc``). All generated artifacts, raw stdout/stderr
captures, sealed archive receipts, and SHA-256 checksums are written strictly
under ``--output`` without modifying the repository working tree.
"""

import argparse
import gzip
import hashlib
import importlib.util
from io import BytesIO
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile


MIN_PYTHON = (3, 11)
REPO_ROOT = Path(__file__).resolve().parents[1]
DEV_DIR = Path(__file__).resolve().parent


def check_python_version(version_info=None, executable=None, *, has_tomllib=None):
    """Return an actionable error message when Python <3.11 or tomllib is missing."""
    info = sys.version_info if version_info is None else version_info
    if has_tomllib is None:
        has_tomllib = importlib.util.find_spec("tomllib") is not None
    if tuple(info[:2]) >= MIN_PYTHON and has_tomllib:
        return None
    required = ".".join(str(part) for part in MIN_PYTHON)
    detected = ".".join(str(part) for part in info[:3])
    interp = sys.executable if executable is None else executable
    if tuple(info[:2]) < MIN_PYTHON:
        detail = f"detected Python {detected} at {interp}"
    else:
        detail = f"Python {detected} at {interp} lacks stdlib 'tomllib'"
    return (
        f"Strfence capability showcase requires Python {required}+ with stdlib 'tomllib' ({detail}).\n"
        f"Re-run with Python {required} or newer, for example:\n"
        "  python3 -EB dev/run_showcase.py --output /path/to/showcase_out"
    )


def resolve_rust_tool(name, env=None):
    """Locate cargo/rustc honoring CARGO/RUSTC, PATH, and CARGO_HOME/bin."""
    source = os.environ if env is None else env
    path_var = source.get("PATH")
    override = source.get(name.upper())
    if override:
        resolved = shutil.which(override, path=path_var)
    else:
        resolved = shutil.which(name, path=path_var)
        if not resolved and source.get("CARGO_HOME"):
            resolved = shutil.which(name, path=os.path.join(source["CARGO_HOME"], "bin"))
    if not resolved:
        checked = (
            f"{name.upper()}={override!r}, PATH, and CARGO_HOME/bin"
            if override
            else f"{name.upper()}, PATH, and CARGO_HOME/bin"
        )
        raise RuntimeError(
            f"Could not find {name!r} (checked {checked}). "
            "Install Rust or set PATH, CARGO/RUSTC, CARGO_HOME, and RUSTUP_HOME."
        )
    return os.path.abspath(resolved)


def build_rust_env(base_env=None, *, cargo_bin=None, rustc_bin=None):
    """Prepare an offline Rust child environment preserving RUSTUP_HOME and CARGO_HOME."""
    env = dict(os.environ if base_env is None else base_env)
    env["CARGO_NET_OFFLINE"] = "true"
    env["CARGO_TERM_COLOR"] = "never"
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    for tool in (rustc_bin, cargo_bin):
        if not tool:
            continue
        bin_dir = os.path.dirname(os.path.abspath(tool))
        current = env.get("PATH", "")
        parts = current.split(os.pathsep) if current else []
        if not parts or os.path.normcase(os.path.abspath(parts[0])) != os.path.normcase(bin_dir):
            env["PATH"] = bin_dir + (os.pathsep + current if current else "")
    return env


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(256 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_bytes(path, data):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def write_json(path, payload):
    serialized = (json.dumps(payload, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode("utf-8")
    return write_bytes(path, serialized)


def load_dev_module(module_name, filename=None):
    """Load a sibling dev/ module cleanly regardless of hyphenated filenames."""
    target = DEV_DIR / (filename or f"{module_name}.py")
    if str(DEV_DIR) not in sys.path:
        sys.path.insert(0, str(DEV_DIR))
    if filename is None:
        return __import__(module_name)
    spec = importlib.util.spec_from_file_location(module_name, target)
    module = importlib.util.module_from_spec(spec)
    sys.modules[module_name] = module
    spec.loader.exec_module(module)
    return module


def stage_sources(repo, scratch):
    """Share one scratch copy between the renderer and the chunking example."""
    staged = scratch / "strfence-src"
    if staged.exists():
        return staged
    source_files = [
        repo / "Cargo.toml",
        repo / "README.md",
        repo / "examples/diagnostic_preview.rs",
        *sorted(path for path in (repo / "src").rglob("*") if path.is_file()),
    ]
    for src_path in source_files:
        dest = staged / src_path.relative_to(repo)
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src_path, dest)
    if (repo / "Cargo.lock").is_file():
        shutil.copyfile(repo / "Cargo.lock", staged / "Cargo.lock")
    return staged


def build_isolated_renderer(repo, scratch, cargo_bin, env):
    """Build diagnostic_preview in a scratch copy so the repository tree stays untouched."""
    staged = stage_sources(repo, scratch)
    target_dir = scratch / "renderer-target"
    build_env = dict(env, CARGO_TARGET_DIR=str(target_dir), CARGO_BUILD_BUILD_DIR=str(target_dir))
    cmd = [
        cargo_bin, "build", "--offline", "--quiet",
        "--example", "diagnostic_preview",
        "--message-format=json-render-diagnostics",
    ]
    result = subprocess.run(cmd, cwd=staged, env=build_env, capture_output=True, timeout=180)
    if result.returncode != 0:
        raise RuntimeError(f"Failed to build diagnostic_preview (exit {result.returncode}): {result.stderr.decode('utf-8', errors='replace')}")
    executable = None
    for line in result.stdout.splitlines():
        event = json.loads(line)
        if (event.get("reason") == "compiler-artifact"
                and event.get("target", {}).get("name") == "diagnostic_preview"
                and event.get("target", {}).get("kind") == ["example"]):
            executable = Path(event["executable"])
    if executable is None or not executable.is_file():
        raise RuntimeError("Cargo build succeeded but reported no diagnostic_preview executable")
    return executable


def run_chunking_example(repo, scratch, cargo_bin, env):
    """Exercise the actual library, even when the renderer is prebuilt."""
    staged = stage_sources(repo, scratch)
    source = r'''use strfence::{chunk_str, truncate_str, stream::{StreamChunkError, StreamChunker}};

fn main() {
    let input = "café!🦀";
    let prefix = truncate_str(input, 4);
    let whole: Vec<_> = chunk_str(input, 4).unwrap().collect();
    assert_eq!(prefix.text(), "caf");
    assert_eq!(whole, ["caf", "é!", "🦀"]);
    assert_eq!(whole.concat(), input);
    println!("prefix = {}", prefix.text());
    println!("complete = {}", whole.join(" | "));

    let mut buffer = [0; 4];
    let mut stream = StreamChunker::new(&mut buffer).unwrap();
    let mut live = Vec::new();
    for byte in input.as_bytes().chunks(1) {
        stream.push(byte, |part| live.push(part.to_owned())).unwrap();
    }
    stream.finish(|part| live.push(part.to_owned())).unwrap();
    assert_eq!(live, whole);
    println!("live = {}", live.join(" | "));
    println!("reassembled = {}", live.concat());

    let mut stream = StreamChunker::new(&mut buffer).unwrap();
    let mut delivered = Vec::new();
    let result = stream.push(b"abcdefghij\xffignored", |part| delivered.push(part.to_owned()));
    let Err(StreamChunkError::InvalidUtf8(error)) = result else {
        panic!("expected invalid UTF-8");
    };
    assert_eq!(error.valid_up_to(), 10);
    assert_eq!(delivered, ["abcd", "efgh"]);
    let pending = stream.recover().unwrap();
    assert_eq!(pending, "ij");
    println!("delivered = {}", delivered.join(" | "));
    println!("invalid byte offset = {}", error.valid_up_to());
    println!("recovered once = {pending}");
    assert_eq!(stream.recover(), None);
}
'''
    (staged / "examples/showcase_chunks.rs").write_text(source, encoding="utf-8")
    target = str(scratch / "renderer-target")
    result = subprocess.run(
        [cargo_bin, "run", "--quiet", "--offline", "--example", "showcase_chunks"],
        cwd=staged, env=dict(env, CARGO_TARGET_DIR=target, CARGO_BUILD_BUILD_DIR=target),
        capture_output=True, timeout=180,
    )
    if result.returncode or not result.stdout:
        raise RuntimeError(f"Stage 1 chunking example failed (exit {result.returncode})")
    return result.stdout


def encode_batch_frame(payload, cap):
    return struct.pack(">II", len(payload), cap) + payload


def decode_batch_frames(stream_bytes):
    """Decode big-endian u32-length-prefixed batch responses."""
    cursor = 0
    responses = []
    total = len(stream_bytes)
    while cursor < total:
        if cursor + 4 > total:
            raise RuntimeError("Truncated batch response header")
        (length,) = struct.unpack(">I", stream_bytes[cursor:cursor + 4])
        cursor += 4
        if cursor + length > total:
            raise RuntimeError("Truncated batch response body")
        responses.append(stream_bytes[cursor:cursor + length])
        cursor += length
    return responses


def run_stage1_clamp_utf8(renderer, artifacts_dir, scratch):
    """Stage 1: Core strfence::clamp_utf8 via diagnostic_preview single, --batch, and --batch-size-bound."""
    stage_dir = artifacts_dir / "stage1_clamp_utf8"
    stage_dir.mkdir(parents=True, exist_ok=True)

    utf8_sample = "error: café 雪 🦀 mismatch\n".encode("utf-8")
    # Byte layout of utf8_sample:
    # "error: caf" (10) + "é" (2: 10..12) + " " (1: 12) + "雪" (3: 13..16) + " " (1: 16) + "🦀" (4: 17..21) + " mismatch\n" (10: 21..31)
    single_cases = [
        ("single_ascii_fit", ["--max-bytes", "128"], b"error[E0308]: mismatched types\n  --> src/lib.rs:1:12\n", 0, False),
        ("single_utf8_split_2b", ["--max-bytes", "11"], utf8_sample, 0, True),
        ("single_utf8_split_3b", ["--max-bytes", "15"], utf8_sample, 0, True),
        ("single_utf8_split_4b", ["--max-bytes", "19"], utf8_sample, 0, True),
        ("single_zero_cap", ["--max-bytes", "0"], utf8_sample, 0, True),
        ("single_invalid_utf8_past_cap", [], b"a" * 4097 + b"\xff", 1, None),
        ("single_oversized_input", [], b"a" * (1024 * 1024 + 1), 1, None),
    ]
    single_summary = {}
    for name, flags, payload, expected_exit, expected_truncated in single_cases:
        res = subprocess.run([str(renderer), *flags], input=payload, capture_output=True, timeout=30)
        write_bytes(stage_dir / f"{name}.stdout", res.stdout)
        write_bytes(stage_dir / f"{name}.stderr", res.stderr)
        if res.returncode != expected_exit:
            raise RuntimeError(f"Stage 1 case {name}: expected exit {expected_exit}, got {res.returncode}")
        if expected_exit == 0:
            if res.stderr:
                raise RuntimeError(f"Stage 1 case {name}: unexpected stderr {res.stderr!r}")
            expected_flag = f"truncated={str(expected_truncated).lower()}\n".encode("ascii")
            if not res.stdout.endswith(expected_flag):
                raise RuntimeError(f"Stage 1 case {name}: unexpected truncation flag in {res.stdout!r}")
        else:
            if res.stdout:
                raise RuntimeError(f"Stage 1 case {name}: expected empty stdout on failure")
        single_summary[name] = {
            "exit_code": res.returncode,
            "input_bytes": len(payload),
            "stdout_bytes": len(res.stdout),
            "stderr_bytes": len(res.stderr),
        }

    # Verify UTF-8 boundary backoff specifically did not split any scalar.
    expected_prefixes = {
        "single_utf8_split_2b": 'preview="error: caf"\n',
        "single_utf8_split_3b": 'preview="error: café "\n',
        "single_utf8_split_4b": 'preview="error: café 雪 "\n',
        "single_zero_cap": 'preview=""\n',
    }
    for name, prefix_line in expected_prefixes.items():
        actual_text = (stage_dir / f"{name}.stdout").read_text(encoding="utf-8")
        if not actual_text.startswith(prefix_line):
            raise RuntimeError(f"Stage 1 {name}: expected prefix {prefix_line!r}, got {actual_text!r}")
    if (stage_dir / "single_invalid_utf8_past_cap.stderr").read_bytes() != b"invalid UTF-8 at byte offset 4097\n":
        raise RuntimeError("Stage 1 invalid UTF-8 diagnostic mismatch")
    if (stage_dir / "single_oversized_input.stderr").read_bytes() != b"diagnostic exceeds the 1048576-byte input limit\n":
        raise RuntimeError("Stage 1 oversized diagnostic mismatch")

    # 1b: --batch framed session parity with single-shot
    batch_items = [
        ("empty", b"", 0),
        ("utf8_split", "café 雪 🦀\n".encode("utf-8"), 7),
        ("ascii_short", b"error[E0425]: cannot find value `x` in this scope\n", 64),
        ("oversized_preview", b"error: long trace " + b"x" * 65536, 4096),
    ]
    batch_input = b"".join(encode_batch_frame(payload, cap) for _, payload, cap in batch_items)
    batch_res = subprocess.run([str(renderer), "--batch"], input=batch_input, capture_output=True, timeout=30)
    write_bytes(stage_dir / "batch_responses.bin", batch_res.stdout)
    write_bytes(stage_dir / "batch.stderr", batch_res.stderr)
    if batch_res.returncode != 0 or batch_res.stderr:
        raise RuntimeError(f"Stage 1 --batch failed (exit {batch_res.returncode}): {batch_res.stderr!r}")
    decoded_batch = decode_batch_frames(batch_res.stdout)
    if len(decoded_batch) != len(batch_items):
        raise RuntimeError(f"Stage 1 --batch returned {len(decoded_batch)} responses for {len(batch_items)} requests")
    for (label, payload, cap), report in zip(batch_items, decoded_batch):
        ref = subprocess.run([str(renderer), "--max-bytes", str(cap)], input=payload, capture_output=True, timeout=30)
        if ref.returncode != 0 or ref.stdout != report:
            raise RuntimeError(f"Stage 1 --batch item {label!r} disagrees with single-shot output")
    write_bytes(stage_dir / "batch_decoded.txt", b"".join(decoded_batch))

    # 1c: --batch-size-bound direct invariant + step-summary-trial.py end-to-end
    size_bound_items = [
        b"short ascii diagnostic\n",
        "multi-byte café 雪 🦀\n".encode("utf-8"),
        b"error: " + b"y" * 5000 + b"\n",
    ]
    sb_input = b"".join(encode_batch_frame(item, len(item)) for item in size_bound_items)
    sb_res = subprocess.run([str(renderer), "--batch-size-bound"], input=sb_input, capture_output=True, timeout=30)
    write_bytes(stage_dir / "batch_size_bound_responses.bin", sb_res.stdout)
    write_bytes(stage_dir / "batch_size_bound.stderr", sb_res.stderr)
    if sb_res.returncode != 0 or sb_res.stderr:
        raise RuntimeError(f"Stage 1 --batch-size-bound failed (exit {sb_res.returncode}): {sb_res.stderr!r}")
    sb_decoded = decode_batch_frames(sb_res.stdout)
    if len(sb_decoded) != len(size_bound_items):
        raise RuntimeError("Stage 1 --batch-size-bound response count mismatch")
    for item, report in zip(size_bound_items, sb_decoded):
        if len(report) < len(item):
            raise RuntimeError("Stage 1 --batch-size-bound violated len(report) >= len(field)")

    step_summary = load_dev_module("step_summary_trial", "step-summary-trial.py")
    summary_root = scratch / "step-summary"
    originals = summary_root / "originals"
    slots = {
        "slot-01": (
            b"error[E0308]: mismatched types\n",
            json.dumps({"reason": "compiler-message", "message": {"level": "error", "rendered": "error[E0308]: mismatched types\n"}}).encode() + b"\n",
        ),
        "slot-02": (
            b"error: failed to select a version\n",
            b'{"reason":"build-finished","success":false}\n',
        ),
        "slot-03": (
            b"error: oversized diagnostic\n",
            json.dumps({"reason": "compiler-message", "message": {"level": "error", "rendered": "error: " + "é" * 2400 + "\n"}}).encode() + b"\n",
        ),
    }
    for slot_name, (ordinary_bytes, native_bytes) in slots.items():
        slot_dir = originals / slot_name
        slot_dir.mkdir(parents=True, exist_ok=True)
        (slot_dir / "ordinary.log").write_bytes(ordinary_bytes)
        (slot_dir / "native.stdout").write_bytes(native_bytes)
    summary_out = summary_root / "out"
    serialized = step_summary.export_summary(renderer, originals, summary_out, size_bound=True)
    summary_stats = json.loads(serialized)
    if not (summary_stats["fixed"]["fits"] and summary_stats["destination_aware"]["fits"]
            and summary_stats["selector_fallback_slots"] == ["02"]
            and summary_stats["fixed"]["truncated_slots"] == ["03"]
            and summary_stats["destination_aware"]["complete_slots"] == ["01", "03"]):
        raise RuntimeError(f"Stage 1 step-summary-trial produced unexpected stats: {summary_stats}")
    write_bytes(stage_dir / "step_summary_fixed.md", (summary_out / "fixed.md").read_bytes())
    write_bytes(stage_dir / "step_summary_destination_aware.md", (summary_out / "destination-aware.md").read_bytes())
    write_bytes(stage_dir / "step_summary_results.json", (summary_out / "results.json").read_bytes())

    return {
        "passed": True,
        "single_shot_cases": single_summary,
        "batch_frame_count": len(decoded_batch),
        "batch_matches_single_shot": True,
        "batch_size_bound_frame_count": len(sb_decoded),
        "batch_size_bound_invariant_held": True,
        "step_summary_stats": summary_stats,
    }


def run_stage2_cargo_preview(renderer, artifacts_dir, scratch, cargo_bin, env):
    """Stage 2: Cargo diagnostic selection, grouped preview pipeline, and MSRV compatibility."""
    stage_dir = artifacts_dir / "stage2_cargo_preview"
    stage_dir.mkdir(parents=True, exist_ok=True)

    cargo_diagnostic = load_dev_module("cargo_diagnostic")
    qualify = load_dev_module("qualify_grouped_previews")
    compat = load_dev_module("cargo_compatibility")

    crates_root = scratch / "stage2-crates"
    crates_root.mkdir(parents=True, exist_ok=True)
    target_dir = scratch / "stage2-target"
    cargo_env = dict(env, CARGO_TARGET_DIR=str(target_dir), CARGO_BUILD_BUILD_DIR=str(target_dir))

    captures = {}
    rendered_fields = {}
    for name, repeat in (("alpha", 2), ("bravo", 920)):
        pkg = crates_root / name
        (pkg / "src").mkdir(parents=True)
        manifest_text = f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
        (pkg / "Cargo.toml").write_text(manifest_text, encoding="utf-8")
        marker = "é-" + name * repeat
        (pkg / "src/lib.rs").write_text(f'compile_error!("{marker}");\n', encoding="utf-8")
        cmd = [cargo_bin, "check", "--offline", "--color", "never", "--message-format=json"]
        res = subprocess.run(cmd, cwd=pkg, env=cargo_env, capture_output=True, timeout=120)
        if res.returncode != 101:
            raise RuntimeError(f"Stage 2 synthetic crate {name} expected cargo exit 101, got {res.returncode}")
        messages = [json.loads(line) for line in res.stdout.splitlines()]
        if not messages or messages[-1] != {"reason": "build-finished", "success": False}:
            raise RuntimeError(f"Stage 2 synthetic crate {name} missing build-finished failure terminal")
        cap_path = crates_root / f"{name}.jsonl"
        cap_path.write_bytes(res.stdout)
        captures[name] = cap_path

        sel = subprocess.run(
            [sys.executable, "-EB", str(DEV_DIR / "cargo_diagnostic.py"), str(cap_path)],
            capture_output=True,
            timeout=30,
        )
        if sel.returncode != 0 or sel.stderr:
            raise RuntimeError(f"Stage 2 cargo_diagnostic failed on {name}: {sel.stderr!r}")
        write_bytes(stage_dir / f"{name}_selected.diagnostic", sel.stdout)
        rendered_fields[name] = sel.stdout

    if not (len(rendered_fields["alpha"]) < 4096 < len(rendered_fields["bravo"])):
        raise RuntimeError("Stage 2 fixtures did not span both <=4096 and >4096 renderer paths")

    # Exercise real native `cargo check --offline --locked` lockfile mismatch detection
    alpha_pkg = crates_root / "alpha"
    (alpha_pkg / "Cargo.toml").write_text(
        '[package]\nname = "alpha"\nversion = "0.2.0"\nedition = "2021"\n',
        encoding="utf-8",
    )
    locked_res = subprocess.run(
        [cargo_bin, "check", "--offline", "--locked", "--color", "never", "--message-format=json"],
        cwd=alpha_pkg,
        env=cargo_env,
        capture_output=True,
        timeout=120,
    )
    if locked_res.returncode != 101:
        raise RuntimeError(f"Stage 2 native --locked check expected exit 101, got {locked_res.returncode}")
    native_lock_out = crates_root / "native_locked.jsonl"
    native_lock_err = crates_root / "native_locked.stderr"
    native_lock_out.write_bytes(locked_res.stdout)
    native_lock_err.write_bytes(locked_res.stderr)
    native_triage = cargo_diagnostic.select_diagnostic(native_lock_out, native_lock_err)
    if native_triage is None or b"Cargo dependency resolution blocked by --locked" not in native_triage:
        raise RuntimeError("Stage 2 native --locked stderr triage failed")

    # Deterministic canonical lockfile & workspace-dependency triage fixtures for reproducible artifacts
    empty_capture = crates_root / "empty.jsonl"
    empty_capture.write_bytes(b'{"reason":"build-finished","success":false}\n')
    lock_stderr = crates_root / "canonical_locked.stderr"
    lock_stderr.write_bytes(
        b"error: the lock file /workspace/showcase/Cargo.lock needs to be updated "
        b"but --locked was passed to prevent this\n"
    )
    ws_stderr = crates_root / "canonical_workspace.stderr"
    ws_stderr.write_bytes(
        b"error: failed to load manifest for workspace member `/workspace/showcase/crates/app`\n"
        b"referenced by workspace at `/workspace/showcase/Cargo.toml`\n"
        b"Caused by:\n"
        b"  failed to load manifest for dependency `helper`\n"
        b"Caused by:\n"
        b"  failed to read `/workspace/showcase/crates/helper/Cargo.toml`\n"
        b"Caused by:\n"
        b"  No such file or directory (os error 2)\n"
    )
    triage_outputs = {}
    for label, err_path in (("lockfile_triage", lock_stderr), ("workspace_triage", ws_stderr)):
        run = subprocess.run(
            [sys.executable, "-EB", str(DEV_DIR / "cargo_diagnostic.py"), str(empty_capture),
             "--triage-stderr", str(err_path)],
            capture_output=True,
            timeout=30,
        )
        write_bytes(stage_dir / f"{label}.stdout", run.stdout)
        write_bytes(stage_dir / f"{label}.stderr", run.stderr)
        if run.returncode != 0 or run.stderr or not run.stdout:
            raise RuntimeError(f"Stage 2 {label} failed: exit={run.returncode}, stderr={run.stderr!r}")
        triage_outputs[label] = run.stdout

    # Grouped preview_captures.py in BOTH single-field and --batch-preview modes
    split_cap = str(rendered_fields["alpha"].index("é".encode("utf-8")) + 1)
    grouped_inputs = [captures["alpha"], captures["bravo"], empty_capture, captures["alpha"]]
    grouped_expected_fields = [
        rendered_fields["alpha"],
        rendered_fields["bravo"],
        triage_outputs["lockfile_triage"],
        rendered_fields["alpha"],
    ]
    grouped_expected_caps = [split_cap, "256", "48", split_cap]
    grouped_options = [
        "--max-bytes", "48",
        "--capture-max-bytes", str(captures["alpha"]), split_cap,
        "--capture-max-bytes", str(captures["bravo"]), "256",
        "--triage-stderr", str(empty_capture), str(lock_stderr),
    ]
    mode_results = {}
    for mode_name, extra_flags in (("single", []), ("batch", ["--batch-preview"])):
        out_fields = scratch / f"grouped-{mode_name}"
        cmd = [
            sys.executable, "-EB", str(DEV_DIR / "preview_captures.py"),
            "--renderer", str(renderer),
            "--output-dir", str(out_fields),
            *grouped_options,
            *extra_flags,
            "--",
            *(str(p) for p in grouped_inputs),
        ]
        res = subprocess.run(cmd, capture_output=True, timeout=60)
        write_bytes(stage_dir / f"grouped_{mode_name}.stdout", res.stdout)
        write_bytes(stage_dir / f"grouped_{mode_name}.stderr", res.stderr)
        if res.returncode != 0 or res.stderr:
            raise RuntimeError(f"Stage 2 preview_captures {mode_name} failed: {res.stderr!r}")
        mode_results[mode_name] = (res.stdout, out_fields)

    if mode_results["single"][0] != mode_results["batch"][0]:
        raise RuntimeError("Stage 2 preview_captures single and --batch-preview outputs differ")

    # Cross-check against qualify_grouped_previews.expected_report
    expected_reports = [
        qualify.expected_report(field, cap)
        for field, cap in zip(grouped_expected_fields, grouped_expected_caps)
    ]
    if mode_results["single"][0] != b"".join(expected_reports):
        raise RuntimeError("Stage 2 grouped preview stdout disagrees with qualify_grouped_previews.expected_report")

    for index, expected_field in enumerate(grouped_expected_fields, 1):
        fname = f"{index:04d}.diagnostic"
        single_bytes = (mode_results["single"][1] / fname).read_bytes()
        batch_bytes = (mode_results["batch"][1] / fname).read_bytes()
        if single_bytes != expected_field or batch_bytes != expected_field:
            raise RuntimeError(f"Stage 2 saved field {fname} mismatch")
        write_bytes(stage_dir / "grouped_fields" / fname, single_bytes)

    # Exercise cargo_compatibility.py (requires Python 3.11+ tomllib)
    member = b'[package]\nname = "showcase-crate"\n'
    ws_manifest = b'[workspace.package]\nrust-version = "1.85"\n'
    readme_ok = b"# showcase-crate\n## Rust version support\nCurrently, this crate supports all Rust versions starting at Rust 1.85.0.\n"
    readme_conflict = b"# showcase-crate\n## Rust version support\nCurrently, this crate supports all Rust versions starting at Rust 1.88.0.\n"
    compat_cases = {
        "direct_manifest": compat.compatibility_evidence(member + b'rust-version = "1.85"\n'),
        "workspace_inherited": compat.compatibility_evidence(
            member + b"rust-version.workspace = true\n", workspace_manifest=ws_manifest
        ),
        "readme_declared": compat.compatibility_evidence(member, readme=readme_ok),
        "manifest_readme_conflict": compat.compatibility_evidence(
            member + b'rust-version = "1.85"\n', readme=readme_conflict
        ),
    }
    expected_compat_statuses = {
        "direct_manifest": "manifest",
        "workspace_inherited": "workspace",
        "readme_declared": "readme",
        "manifest_readme_conflict": "conflict",
    }
    compat_payload = {}
    for key, ev in compat_cases.items():
        if ev.status != expected_compat_statuses[key]:
            raise RuntimeError(f"Stage 2 cargo_compatibility {key}: expected {expected_compat_statuses[key]}, got {ev.status}")
        compat_payload[key] = {"status": ev.status, "text": ev.text}
    write_json(stage_dir / "cargo_compatibility.json", compat_payload)

    return {
        "passed": True,
        "alpha_diagnostic_bytes": len(rendered_fields["alpha"]),
        "bravo_diagnostic_bytes": len(rendered_fields["bravo"]),
        "native_locked_triage_verified": True,
        "grouped_single_matches_batch": True,
        "grouped_field_count": len(grouped_expected_fields),
        "compatibility_statuses": expected_compat_statuses,
    }


def run_stage3_clippy_pipeline(artifacts_dir, scratch):
    """Stage 3: Clippy JSON capture (--deny-warnings exit codes) and strict JSON decoding."""
    _ = scratch
    stage_dir = artifacts_dir / "stage3_clippy_pipeline"
    stage_dir.mkdir(parents=True, exist_ok=True)

    clippy_json = load_dev_module("clippy_json")

    # 3a: capture_clippy.py --deny-warnings across 4 synthetic streams
    streams = {
        "clean": (
            b'{"reason":"compiler-artifact","target":{"name":"demo"}}\n'
            b'{"reason":"compiler-message","message":{"level":"note","rendered":"note: clean build\\n"}}\n'
            b'{"reason":"build-finished","success":true}\n',
            0,
        ),
        "warning": (
            b'{"reason":"compiler-message","message":{"level":"warning","code":{"code":"clippy::unreadable_literal"},'
            b'"rendered":"warning: long literal lacking separators\\n"}}\n'
            b'{"reason":"build-finished","success":true}\n',
            4,
        ),
        "error": (
            b'{"reason":"compiler-message","message":{"level":"error","code":{"code":"clippy::needless_bool"},'
            b'"rendered":"error: this if-then-else expression returns a bool literal\\n"}}\n'
            b'{"reason":"build-finished","success":false}\n',
            3,
        ),
        "ambiguous": (
            b'{"reason":"compiler-message","message":{"level":"warning","level":"note",'
            b'"rendered":"warning: ambiguous duplicate level key\\n"}}\n'
            b'{"reason":"build-finished","success":true}\n',
            3,
        ),
    }
    capture_summary = {}
    for name, (payload, expected_exit) in streams.items():
        native_out = stage_dir / f"capture_{name}.jsonl"
        res = subprocess.run(
            [sys.executable, "-EB", str(DEV_DIR / "capture_clippy.py"), "--deny-warnings", str(native_out)],
            input=payload,
            capture_output=True,
            timeout=30,
        )
        write_bytes(stage_dir / f"capture_{name}.stdout", res.stdout)
        write_bytes(stage_dir / f"capture_{name}.stderr", res.stderr)
        if res.returncode != expected_exit:
            raise RuntimeError(f"Stage 3 capture_clippy {name}: expected exit {expected_exit}, got {res.returncode}")
        if native_out.read_bytes() != payload:
            raise RuntimeError(f"Stage 3 capture_clippy {name}: native JSONL differed from input stream")
        capture_summary[name] = {
            "exit_code": res.returncode,
            "native_bytes": len(payload),
            "ordinary_stdout_bytes": len(res.stdout),
        }

    # 3b: clippy_json strict decoder accepts valid records and rejects duplicate fields
    decoder = clippy_json.make_record_decoder()
    valid_record = decoder('{"reason":"compiler-message","message":{"level":"warning","code":{"code":"clippy::unreadable_literal"}}}')
    valid_code = valid_record["message"]["code"]["code"]
    if valid_code != "clippy::unreadable_literal":
        raise RuntimeError("Stage 3 clippy_json failed to decode valid record")
    duplicate_rejected = False
    try:
        clippy_json.decode_record('{"reason":"compiler-message","reason":"build-finished"}')
    except ValueError as exc:
        duplicate_rejected = "duplicate field" in str(exc)
    if not duplicate_rejected:
        raise RuntimeError("Stage 3 clippy_json failed to reject duplicate JSON keys")

    nested_duplicate_rejected = False
    try:
        clippy_json.decode_record('{"reason":"compiler-message","message":{"level":"warning","level":"note"}}')
    except ValueError as exc:
        nested_duplicate_rejected = "duplicate field" in str(exc)
    if not nested_duplicate_rejected:
        raise RuntimeError("Stage 3 clippy_json failed to reject nested duplicate JSON keys")

    validation_doc = {
        "duplicate_json_key_rejected": duplicate_rejected,
        "nested_duplicate_json_key_rejected": nested_duplicate_rejected,
        "valid_record_code": valid_code,
    }
    write_json(stage_dir / "clippy_json_validation.json", validation_doc)

    return {
        "passed": True,
        "capture_cases": capture_summary,
        "duplicate_json_key_rejected": duplicate_rejected,
        "nested_duplicate_json_key_rejected": nested_duplicate_rejected,
    }


def write_deterministic_tar_gz(archive_path, members, *, trailing_bytes=b""):
    """Write a deterministic .tar.gz archive (fixed mtime=0, uid/gid=0, sorted members)."""
    tar_buffer = BytesIO()
    with tarfile.open(fileobj=tar_buffer, mode="w:") as tar:
        for name, data in members:
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            info.mtime = 0
            info.uid = 0
            info.gid = 0
            info.uname = ""
            info.gname = ""
            info.mode = 0o644
            tar.addfile(info, BytesIO(data))
    payload = tar_buffer.getvalue() + trailing_bytes
    gz_buffer = BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=gz_buffer, mtime=0, compresslevel=6) as gz:
        gz.write(payload)
    write_bytes(archive_path, gz_buffer.getvalue())


def run_stage4_archive_verification(artifacts_dir, scratch):
    """Stage 4: Create a deterministic sealed archive and verify valid + tamper-rejected cases."""
    stage_dir = artifacts_dir / "stage4_archive"
    stage_dir.mkdir(parents=True, exist_ok=True)

    receipt_files = []
    for sub in ("stage1_clamp_utf8", "stage2_cargo_preview", "stage3_clippy_pipeline"):
        for path in sorted((artifacts_dir / sub).rglob("*")):
            if path.is_file():
                rel = path.relative_to(artifacts_dir).as_posix()
                receipt_files.append((rel, path.read_bytes()))
    receipt_files.sort(key=lambda item: item[0])
    if not receipt_files:
        raise RuntimeError("Stage 4 found no stage 1-3 receipts to seal")

    ledger_map = {rel: sha256_bytes(data) for rel, data in receipt_files}
    ledger_bytes = (json.dumps(ledger_map, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    ledger_sha = sha256_bytes(ledger_bytes)

    write_bytes(stage_dir / "ledger.json", ledger_bytes)
    write_bytes(stage_dir / "ledger.sha256", (ledger_sha + "\n").encode("ascii"))

    valid_archive = stage_dir / "showcase-sealed.tar.gz"
    write_deterministic_tar_gz(valid_archive, [("ledger.json", ledger_bytes), *receipt_files])

    verifier_script = str(DEV_DIR / "verify_benchmark_archive.py")

    def invoke_verifier(label, archive_path, pin, expected_exit, expected_snippet):
        res = subprocess.run(
            [sys.executable, "-EB", verifier_script, str(archive_path), pin],
            capture_output=True,
            timeout=30,
        )
        write_bytes(stage_dir / f"verify_{label}.stdout", res.stdout)
        write_bytes(stage_dir / f"verify_{label}.stderr", res.stderr)
        if res.returncode != expected_exit:
            raise RuntimeError(f"Stage 4 {label}: expected exit {expected_exit}, got {res.returncode}")
        stream = res.stdout if expected_exit == 0 else res.stderr
        if expected_snippet.encode("utf-8") not in stream:
            raise RuntimeError(f"Stage 4 {label}: missing {expected_snippet!r} in {stream!r}")
        return {
            "exit_code": res.returncode,
            "message": stream.decode("utf-8", errors="replace").strip(),
        }

    checks = {}
    checks["valid"] = invoke_verifier(
        "valid", valid_archive, ledger_sha, 0, f"Verified {len(receipt_files)} archived receipts"
    )

    # Tamper tests in scratch (valid archive remains untouched)
    tamper_dir = scratch / "stage4-tamper"
    tamper_dir.mkdir(parents=True, exist_ok=True)

    # 1. Flipped byte in first receipt
    first_name, first_data = receipt_files[0]
    mutated = bytes([first_data[0] ^ 0x01]) + first_data[1:] if first_data else b"X"
    tampered_content = tamper_dir / "tampered_content.tar.gz"
    write_deterministic_tar_gz(
        tampered_content, [("ledger.json", ledger_bytes), (first_name, mutated), *receipt_files[1:]]
    )
    checks["tampered_content"] = invoke_verifier(
        "tampered_content", tampered_content, ledger_sha, 1, "Changed receipt"
    )

    # 2. Extra unlisted member inserted before the last expected receipt
    tampered_extra = tamper_dir / "tampered_extra_member.tar.gz"
    write_deterministic_tar_gz(
        tampered_extra,
        [("ledger.json", ledger_bytes), ("unlisted/rogue.txt", b"unexpected\n"), *receipt_files],
    )
    checks["tampered_extra_member"] = invoke_verifier(
        "tampered_extra_member", tampered_extra, ledger_sha, 1, "Unexpected or duplicate archive member"
    )

    # 3. Nonzero trailing bytes after tar padding
    tampered_trailing = tamper_dir / "tampered_trailing_bytes.tar.gz"
    write_deterministic_tar_gz(
        tampered_trailing, [("ledger.json", ledger_bytes), *receipt_files], trailing_bytes=b"unlisted-tail"
    )
    checks["tampered_trailing_bytes"] = invoke_verifier(
        "tampered_trailing_bytes", tampered_trailing, ledger_sha, 1, "Unexpected data after the last archive receipt"
    )

    # 4. Wrong independent ledger SHA-256 pin
    checks["wrong_pin"] = invoke_verifier(
        "wrong_pin", valid_archive, "0" * 64, 1, "Ledger differs from the supplied SHA-256"
    )

    return {
        "passed": True,
        "sealed_receipt_count": len(receipt_files),
        "ledger_sha256": ledger_sha,
        "archive_sha256": sha256_file(valid_archive),
        "verification_checks": checks,
    }


def collect_artifact_checksums(output_dir):
    artifacts_dir = output_dir / "artifacts"
    checksums = {}
    for path in sorted(artifacts_dir.rglob("*")):
        if path.is_file():
            rel = path.relative_to(output_dir).as_posix()
            checksums[rel] = sha256_file(path)
    return checksums


def run_showcase(output_dir, *, renderer=None, repo=REPO_ROOT, env=None):
    """Execute all 4 showcase stages and write deterministic manifest + checksums into output_dir."""
    output_arg = Path(output_dir)
    if output_arg.is_symlink() or output_arg.exists():
        raise FileExistsError(f"Output directory already exists: {output_arg}")
    output_dir = output_arg.resolve()
    if output_dir.exists():
        raise FileExistsError(f"Output directory already exists: {output_dir}")
    renderer_override = None
    if renderer is not None:
        renderer_override = Path(renderer).resolve()
        if not renderer_override.is_file():
            raise RuntimeError(f"Specified --renderer does not exist: {renderer_override}")

    cargo_bin = resolve_rust_tool("cargo", env)
    rustc_bin = resolve_rust_tool("rustc", env)
    rust_env = build_rust_env(env, cargo_bin=cargo_bin, rustc_bin=rustc_bin)

    cargo_ver = subprocess.run([cargo_bin, "--version"], env=rust_env, capture_output=True, text=True, check=True).stdout.strip()
    rustc_ver = subprocess.run([rustc_bin, "--version"], env=rust_env, capture_output=True, text=True, check=True).stdout.strip()

    output_dir.mkdir(parents=True, exist_ok=False)
    try:
        artifacts_dir = output_dir / "artifacts"
        artifacts_dir.mkdir()

        with tempfile.TemporaryDirectory(prefix="strfence-showcase-") as temp_root:
            scratch = Path(temp_root).resolve()
            if renderer_override is not None:
                renderer_path = renderer_override
            else:
                renderer_path = build_isolated_renderer(repo, scratch, cargo_bin, rust_env)

            stage1 = run_stage1_clamp_utf8(renderer_path, artifacts_dir, scratch)
            chunks = run_chunking_example(repo, scratch, cargo_bin, rust_env)
            write_bytes(artifacts_dir / "stage1_clamp_utf8" / "chunking.txt", chunks)
            stage1["chunking_verified"] = True
            stage2 = run_stage2_cargo_preview(renderer_path, artifacts_dir, scratch, cargo_bin, rust_env)
            stage3 = run_stage3_clippy_pipeline(artifacts_dir, scratch)
            stage4 = run_stage4_archive_verification(artifacts_dir, scratch)

        artifact_checksums = collect_artifact_checksums(output_dir)
        checksum_lines = "".join(f"{digest}  {rel}\n" for rel, digest in artifact_checksums.items()).encode("ascii")
        write_bytes(output_dir / "checksums.sha256", checksum_lines)

        manifest = {
            "schema_version": 1,
            "all_passed": all(stage["passed"] for stage in (stage1, stage2, stage3, stage4)),
            "toolchain": {
                "python_version": ".".join(str(part) for part in sys.version_info[:3]),
                "cargo_version": cargo_ver,
                "rustc_version": rustc_ver,
            },
            "stages": {
                "stage1_clamp_utf8": stage1,
                "stage2_cargo_preview": stage2,
                "stage3_clippy_pipeline": stage3,
                "stage4_archive": stage4,
            },
            "artifact_count": len(artifact_checksums),
            "checksums_sha256": sha256_bytes(checksum_lines),
            "artifacts_sha256": artifact_checksums,
        }
        write_json(output_dir / "manifest.json", manifest)
        return manifest
    except BaseException:
        shutil.rmtree(output_dir, ignore_errors=True)
        raise


def argument_parser():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output",
        required=True,
        type=Path,
        help="new directory for manifest.json, checksums.sha256, and raw stage artifacts",
    )
    parser.add_argument(
        "--renderer",
        type=Path,
        help="optional prebuilt diagnostic_preview executable (otherwise built offline in scratch)",
    )
    return parser


def main(argv=None):
    parser = argument_parser()
    args = parser.parse_args(argv)
    python_error = check_python_version()
    if python_error is not None:
        parser.exit(1, python_error + "\n")
    try:
        manifest = run_showcase(args.output, renderer=args.renderer)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        print(f"Showcase failed: {exc}", file=sys.stderr)
        return 1
    manifest_sha = sha256_file(args.output.resolve() / "manifest.json")
    s4 = manifest["stages"]["stage4_archive"]
    print(
        f"Strfence offline showcase PASSED "
        f"(4/4 stages, {manifest['artifact_count']} artifacts, "
        f"{s4['sealed_receipt_count']} sealed receipts, "
        f"archive_sha256={s4['archive_sha256'][:16]}..., "
        f"manifest_sha256={manifest_sha[:16]}...)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
