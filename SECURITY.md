# Security policy

The supported release is `V0.0.00401` (Cargo version `0.0.401`), which
continues to use metadata-only `Debug` formatting (introduced in `V0.0.002`)
for values containing application text, suffixes, or reused buffers. Earlier
release `V0.0.001` predates metadata-only `Debug` formatting; avoid logging its
debug output for data-bearing values.

## Report a vulnerability

On GitHub, open the repository's **Security** tab and choose **Report a
vulnerability**. Only the maintainers can see that report.

If the button is not there, open an issue titled "Private security report" that
says only that you have something to report. Leave out the affected API, the
impact and any example. The owner will add you to a private draft advisory,
where you can share the details.

In the private report, include the affected revision, toolchain, platform,
impact and an example made from synthetic data. Keep those details out of
issues, pull requests and CI logs. The owner will work with you privately on
the investigation, the fix and the disclosure.

For conduct concerns, see the [code of conduct](CODE_OF_CONDUCT.md#enforcement).
