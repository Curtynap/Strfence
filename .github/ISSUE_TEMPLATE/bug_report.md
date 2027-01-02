---
name: Bug report
about: Report an issue with truncation, chunking, streaming or tooling
title: "[bug] "
labels: bug
---

Keep security and conduct reports out of issues. See SECURITY.md and
CODE_OF_CONDUCT.md for how to report those.
If an AI tool helped write this report, say so, and only submit it if you have
reproduced the bug yourself.
Use synthetic examples and remove personal paths and credentials.

## Summary

A clear and concise description of the bug.

## Reproduction

Give the byte limit, input bytes, read boundaries and any flush calls. Include a minimal Rust example or CLI command.

```rust
// Minimal reproduction
```

## Expected Behavior

What you expected to happen.

## Actual Behavior

Give the observed result, relevant error fields or exit code. Omit raw logs.

## Environment

- Strfence version or commit SHA:
- Rust toolchain (`rustc --version`):
- Python version (if using `dev/` tools):
- OS and architecture:
