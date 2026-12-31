# Publication checklist

Source visibility, GitHub Releases and Cargo registry publication are separate
decisions. Keep the repository private until the owner authorizes a launch.
The following checks do not change visibility.

## Before opening access

1. Provide a confidential contact and an independent escalation route for
   conduct concerns. Test both from an outside account and update
   [the conduct policy](../CODE_OF_CONDUCT.md#enforcement). Until then,
   outside conduct reporting is closed and launch is blocked.
2. Prepare a separate repository with private visibility. Include only
   reviewed branches and tags. Retain their approved history. Do not copy local Git administration
   files, remote-tracking branches, build directories, diagnostic captures,
   Actions history or release assets. Review every intended release
   separately. Use a fresh clone to check which refs and objects it serves.
3. Verify the repository URL in the manifest and installation examples.
   Keep the project dual licensed under MIT or Apache 2.0. Review third-party
   attribution, including the code of conduct credits. Check both license
   files in the package even if a hosting service displays a single license.
4. Run the [contributor checks](../CONTRIBUTING.md#verify-a-change) and
   [release checks](../CONTRIBUTING.md#release-checks) on the exact candidate.
   From a trusted checkout, run `python3 -EB dev/privacy.py --repository PATH --history`
   on a full mirror of the proposed destination. Check source archives,
   package members, release notes, issue history, retained logs and uploads.
   Review warnings, verify known obsolete objects are inaccessible from the
   destination and confirm no outside contact details are exposed.
5. Configure checks and protections in the destination. The
   [integration rules](../dev/rulesets/integration.json) require all eleven
   successful GitHub Actions checks (the four Rust test matrix jobs, the
   Python bindings jobs for CPython 3.9, 3.14, and free-threaded 3.14 on
   Linux plus 3.14 on macOS and Windows, "Privacy and history", and "Format
   and lint") and block deletion and force pushes. The nightly sanitizer
   job is advisory and deliberately not required.
   The [release tag rules](../dev/rulesets/releases.json) block updates and
   deletion for both tag spellings. Import them as repository rulesets,
   check the actual job names and verify enforcement on the destination.
   These settings do not travel in a Git clone.
6. Review the README, support policy, changelog and package version as a
   group. Pin the exact candidate intended for public use. The first
   release predates the debug privacy fixes. Preserve the two older tags.
   Keep `publish = false` until the owner separately approves registry use.

## At an authorized launch

- Enable [private vulnerability reporting](https://docs.github.com/en/code-security/how-tos/report-and-fix-vulnerabilities/configure-vulnerability-reporting/configure-for-a-repository)
  in GitHub. Verify the **Security → Report a vulnerability** route from
  an outside account and update [SECURITY.md](../SECURITY.md).
- Confirm the README describes public access. Test installation without
  credentials from a clean consumer using the exact reviewed version.
- Recheck branch and tag rules, Actions permissions, visible logs, release
  listings, and the SHA-256 digest of each downloadable asset. Keep raw
  diagnostics private. Only share the reviewed release summary.
