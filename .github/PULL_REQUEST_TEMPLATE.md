## Summary

Briefly describe the change and why it matters. Use synthetic data and omit private logs.

## Checklist

- [ ] Verify truncation, chunk reassembly, stream boundaries and errors for affected APIs.
- [ ] Run `python3 -EB dev/privacy.py --worktree --staged --history` and review any warnings.
- [ ] Core library remains `#![no_std]`, `#![forbid(unsafe_code)]`, zero-dependency, and zero-allocation.
- [ ] `cargo check --lib` and `cargo check --lib --release` pass on both stable Rust and MSRV `1.85.0`.
- [ ] `cargo test --all-features` and `cargo test --release --all-features` pass (plus `diagnostic_preview`, `strfence_bench`, and `dev/path-consumer`).
- [ ] `cargo fmt --all --check` and `cargo clippy --all-targets --all-features -- -D warnings -D clippy::pedantic` pass.
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features` passes.
- [ ] Python tooling suite (`dev/run_tests.py --ci-jobs 4`) and 2-run showcase repeatability (`dev/run_showcase.py`) pass where applicable.
- [ ] Documentation (`README.md`, `docs/architecture.md`, `CHANGELOG.md`) updated if contracts changed.

## AI disclosure

Check one. See the [AI contribution policy](https://github.com/Curtynap/Strfence/blob/main/docs/AI_CONTRIBUTIONS.md).

- [ ] No AI tool generated or assisted this change.
- [ ] AI-assisted: I wrote this change with help from an AI tool.
- [ ] AI-generated: an AI tool produced a substantial part of this change.

If you checked either of the last two:

- **Tools used:**
- **What the AI did:**
- **What I checked myself:**
