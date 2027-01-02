# Release checklist

The source repository is public and accepts contributions. GitHub Releases and
publication to crates.io or PyPI are separate decisions that the owner makes.
Nothing on this page publishes a package.

## Before announcing a release

1. Publish a confidential contact for conduct concerns, test it from an outside
   account, and name it in
   [the conduct policy](../CODE_OF_CONDUCT.md#enforcement). Until then, that
   policy sends reports to GitHub, which also covers reports that involve the
   owner.
2. Check what the public repository serves. Use a fresh clone to review its
   branches, tags and objects, and review Actions logs and release assets
   separately. Keep local Git administration files, build directories and
   diagnostic captures out of all of them.
3. Verify the repository URL in the manifest and installation examples.
   Keep the project dual licensed under MIT or Apache 2.0. Review third-party
   attribution, including the code of conduct credits. Check both license
   files in the package even if a hosting service displays a single license.
4. Run the [contributor checks](../CONTRIBUTING.md#verify-a-change) and
   [release checks](../CONTRIBUTING.md#release-checks) on the exact candidate.
   From a trusted checkout, run `python3 -EB dev/privacy.py --repository PATH --history`
   on a full mirror of the repository. Check source archives,
   package members, release notes, issue history, retained logs and uploads.
   Review warnings, and verify that known obsolete objects are inaccessible.
   Confirm that the only contact details exposed are ones meant to be public.
5. Configure checks and protections on the repository. The
   [integration rules](../dev/rulesets/integration.json) require all eleven
   successful GitHub Actions checks (the four Rust test matrix jobs, the
   Python bindings jobs for CPython 3.9, 3.14, and free-threaded 3.14 on
   Linux plus 3.14 on macOS and Windows, "Privacy and history", and "Format
   and lint") and block deletion and force pushes. The nightly sanitizer
   job is advisory and deliberately not required.
   The [release tag rules](../dev/rulesets/releases.json) block updates and
   deletion for both tag spellings. Import them as repository rulesets,
   check the actual job names and verify enforcement. These settings do not
   travel in a Git clone, so a fork or mirror has to import them again.
6. Review the README, support policy, changelog and package version as a
   group. Pin the exact candidate intended for public use. The first
   release predates the debug privacy fixes. Preserve the two older tags.
   Keep `publish = false` until the owner separately approves registry use.

## At an authorized registry release

- Enable [private vulnerability reporting](https://docs.github.com/en/code-security/how-tos/report-and-fix-vulnerabilities/configure-vulnerability-reporting/configure-for-a-repository)
  in GitHub. Verify the **Security → Report a vulnerability** route from
  an outside account and update [SECURITY.md](../SECURITY.md).
- Update the README's installation section for the registry. Test installation
  without credentials from a clean consumer using the exact reviewed version.
- Recheck branch and tag rules, Actions permissions, visible logs, release
  listings, and the SHA-256 digest of each downloadable asset. Keep raw
  diagnostics private. Only share the reviewed release summary.
