import unittest

import cargo_compatibility as policy


class CompatibilityTests(unittest.TestCase):
    def setUp(self):
        self.member = b'[package]\nname = "example"\n'

    def test_ordinary_fallback_when_toml_parser_is_unavailable(self):
        from unittest.mock import patch
        with patch.object(policy, "tomllib", None):
            result = policy.compatibility_evidence(self.member)
            self.assertIsNone(policy._table(self.member))
            with self.assertRaisesRegex(RuntimeError, r"Python 3\.11\+.*tomllib"):
                policy.require_toml_parser()
        self.assertEqual((result.status, result.text), ("parser-unavailable", None))

    def test_parser_unavailable_diagnostic_describes_python_requirement(self):
        old = policy.parser_unavailable_message((3, 9, 6), "/usr/bin/python3")
        self.assertIn("Python 3.11+", old)
        self.assertIn("3.9.6", old)
        self.assertIn("/usr/bin/python3", old)
        self.assertIn("tomllib", old)
        missing_mod = policy.parser_unavailable_message((3, 12, 1), "/opt/python3")
        self.assertIn("lacks stdlib 'tomllib'", missing_mod)


@unittest.skipIf(policy.tomllib is None, policy.parser_unavailable_message())
class ParsedCompatibilityTests(unittest.TestCase):
    member = b'[package]\nname = "example"\n'
    direct = member + b'rust-version = "1.60"\n'
    inherited = member + b'rust-version.workspace = true\n'
    parent = b'[workspace.package]\nrust-version = "1.65"\n'
    claim = b'# example\n## Rust version support\nCurrently, this crate supports all Rust versions starting at Rust 1.60.0.\n'

    def test_manifest_and_inherited_values_have_distinct_origins(self):
        for manifest, workspace, origin, value in (
            (self.direct, self.parent, "manifest", "1.60"),
            (self.inherited, self.parent, "workspace", "1.65"),
            (self.inherited + self.parent, None, "workspace", "1.65"),
        ):
            with self.subTest(origin=origin):
                evidence = policy.compatibility_evidence(manifest, workspace_manifest=workspace)
                self.assertEqual(evidence.status, origin)
                self.assertIn(value, evidence.text)
        self.assertIsNone(policy.compatibility_evidence(self.member, workspace_manifest=self.parent).text)
        self.assertIsNone(policy.compatibility_evidence(self.inherited, readme=self.claim).text)

    def test_equal_version_components_and_disabled_readme(self):
        self.assertEqual(policy.compatibility_evidence(self.direct, readme=self.claim).status, "manifest")
        self.assertEqual(policy.compatibility_evidence(self.member, readme=self.claim).status, "readme")
        self.assertEqual(policy.compatibility_evidence(self.member + b'readme = false\n', readme=self.claim).status, "missing")
        changed = self.claim.replace(b'1.60.0', b'1.61')
        evidence = policy.compatibility_evidence(self.direct, readme=changed)
        self.assertEqual((evidence.status, evidence.text), ("conflict", None))

    def test_declaration_on_another_level_can_contradict_a_manifest(self):
        def text(v):
            return (b'Library\n=======\n### Minimum Rust version policy\n\n'
                    b"This crate's minimum supported `rustc` version is `" + v + b"`.\n\n"
                    b'In minor releases the policy may change.\n')
        agreeing = policy.compatibility_evidence(self.direct, readme=text(b'1.60.0'))
        self.assertEqual(agreeing.status, "manifest")
        conflicting = policy.compatibility_evidence(self.direct, readme=text(b'1.88.0'))
        self.assertEqual((conflicting.status, conflicting.text), ("conflict", None))

    def test_conflicting_readme_declarations_without_a_manifest_floor(self):
        text = self.claim + (b"\n## Release notes\nThis crate's minimum supported `rustc` "
                             b"version is `1.88.0`.\n")
        result = policy.compatibility_evidence(self.member, readme=text)
        self.assertEqual((result.status, result.text), ("conflict", None))
        wrapped = text.replace(b"`rustc` version", b"`rustc`\nversion")
        self.assertIsNone(policy.compatibility_evidence(self.member, readme=wrapped).text)

    def test_conditional_prose_and_markdown_examples_cannot_create_a_floor(self):
        for readme in (
            b'~~~markdown\n## MSRV\nMSRV: 1.88\n~~~\n',
            b'<!--\n## MSRV\nMSRV: 1.88\n-->\n',
            b'> ## MSRV\n> MSRV: 1.88\n',
            b'## Feature flags\n### MSRV\nMSRV: 1.88\n',
            self.claim + b'\nThis applies only to Windows builds.\n',
            self.claim + self.claim,
            self.claim.replace(b'1.60.0', b'1.60-beta'),
        ):
            with self.subTest(readme=readme):
                self.assertIsNone(policy.compatibility_evidence(self.member, readme=readme).text)

    def test_invalid_metadata_cannot_fall_through_to_readme(self):
        for manifest in (b'\xff', b'[package', b'x = 1', b'[workspace]\n',
                         self.member + b'rust-version = ">=1.60"\n',
                         self.member + b'rust-version = 1.60\n',
                         self.member + b'rust-version.workspace = 1\n',
                         self.member + b'rust-version = "01.60"\n',
                         self.member + b'rust-version = "18446744073709551616"\n',
                         self.member + b' ' * policy.MAX_DOCUMENT_BYTES):
            with self.subTest(manifest=manifest[:50]):
                self.assertIsNone(policy.compatibility_evidence(manifest, readme=self.claim).text)


if __name__ == "__main__":
    unittest.main()
