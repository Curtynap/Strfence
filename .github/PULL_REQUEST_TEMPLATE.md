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
