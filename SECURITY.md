# Security policy

The supported private release is `V0.0.003` (Cargo version `0.0.3`), which
continues to use metadata-only `Debug` formatting (introduced in `V0.0.002`)
for values containing application text, suffixes, or reused buffers. Earlier
release `V0.0.001` predates metadata-only `Debug` formatting; avoid logging its
debug output for data-bearing values.

## Report a vulnerability

While access is restricted, contact the repository owner through the private
channel you already use for collaboration. At public launch, use **Security →
Report a vulnerability** on GitHub. The form will be enabled at launch.

Keep sensitive details out of issues, pull requests, discussions and CI logs.
Include the affected revision, toolchain, platform, impact and an example
made from synthetic data. The owner will coordinate investigation, fixes
and disclosure with you privately.

For conduct concerns, see the [code of conduct](CODE_OF_CONDUCT.md#enforcement).
