"""Check the Markdown that the crate package leaves out as well as the files it ships."""

from pathlib import Path
import re
import tempfile
import unittest


REPO = Path(__file__).resolve().parent.parent
SKIPPED = {".git", ".idea", ".zcode", "target", "node_modules", "__pycache__"}
LINK = re.compile(r"!?\[[^\]]*\]\(([^)\s]+)\)")
REFERENCE = re.compile(r"^\[[^\]]+\]:\s+(\S+)")


def markdown_files(root):
    for path in sorted(root.rglob("*.md")):
        if not SKIPPED.intersection(path.relative_to(root).parts[:-1]):
            yield path


def prose(path):
    """Yield numbered lines outside fenced code blocks."""
    fenced = False
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if line.lstrip().startswith(("```", "~~~")):
            fenced = not fenced
        elif not fenced:
            yield number, line


def anchors(path):
    """Return the heading anchors GitHub generates, numbering repeated headings."""
    seen = {}
    found = set()
    for _, line in prose(path):
        heading = re.match(r"#{1,6}\s+(.*)", line)
        if not heading:
            continue
        text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading.group(1).strip())
        slug = re.sub(r"[^\w\- ]", "", text.lower()).replace(" ", "-")
        count = seen.get(slug, 0)
        seen[slug] = count + 1
        found.add(f"{slug}-{count}" if count else slug)
    return found


def broken_links(root):
    broken = []
    for path in markdown_files(root):
        for number, line in prose(path):
            targets = LINK.findall(line)
            reference = REFERENCE.match(line)
            if reference:
                targets.append(reference.group(1))
            for target in targets:
                if target.startswith(("http://", "https://", "mailto:")):
                    continue
                name, _, anchor = target.partition("#")
                resolved = (path.parent / name).resolve() if name else path
                if not resolved.exists() or (
                    anchor and resolved.suffix == ".md" and anchor not in anchors(resolved)
                ):
                    broken.append(f"{path.relative_to(root).as_posix()}:{number} -> {target}")
    return broken


class DocumentationTests(unittest.TestCase):
    def test_every_relative_link_and_anchor_resolves(self):
        self.assertGreaterEqual(len(list(markdown_files(REPO))), 15)
        self.assertEqual(broken_links(REPO), [])

    def test_missing_files_and_anchors_are_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "guide.md").write_text(
                "# Guide\n\n## Set `up`\n\n## Set up\n", encoding="utf-8")
            (root / "index.md").write_text(
                "[ok](guide.md#set-up) [again](guide.md#set-up-1) [web](https://example.com/x)\n"
                "[gone](missing.md) [bad](guide.md#nowhere)\n"
                "```md\n[ignored](missing.md)\n```\n"
                "[ref]: absent.md\n", encoding="utf-8")
            self.assertEqual(broken_links(root), [
                "index.md:2 -> missing.md",
                "index.md:2 -> guide.md#nowhere",
                "index.md:6 -> absent.md",
            ])

    def test_ai_policy_template_and_guide_agree(self):
        policy = (REPO / "docs/AI_CONTRIBUTIONS.md").read_text(encoding="utf-8")
        template = (REPO / ".github/PULL_REQUEST_TEMPLATE.md").read_text(encoding="utf-8")
        guide = (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8")
        for label in ("ai-generated", "ai-assisted"):
            with self.subTest(label=label):
                self.assertIn(f"| `{label}` |", policy)
                self.assertIn(f"label:{label}", policy)
                self.assertIn(f"] {label[:2].upper()}{label[2:]}:", template)
        self.assertIn("## AI disclosure", template)
        self.assertIn("docs/AI_CONTRIBUTIONS.md", template)
        self.assertIn("(docs/AI_CONTRIBUTIONS.md)", guide)
        for document in (policy, guide):
            self.assertIn("Assisted-by: <tool>", document)

    def test_project_documents_describe_a_public_repository(self):
        for name in ("README.md", "CONTRIBUTING.md", "SECURITY.md", "CODE_OF_CONDUCT.md", "docs/launch.md"):
            text = " ".join((REPO / name).read_text(encoding="utf-8").split()).lower()
            for stale in ("while access is restricted", "private pre-launch",
                          "while the repository is private", "keep the repository private",
                          "project will remain private"):
                with self.subTest(document=name, stale=stale):
                    self.assertNotIn(stale, text)
        self.assertIn("open source", (REPO / "README.md").read_text(encoding="utf-8"))

    def test_core_size_claims_hold(self):
        sources = sorted((REPO / "src").rglob("*.rs"))
        lines = sum(len(path.read_text(encoding="utf-8").splitlines()) for path in sources)
        self.assertLess(lines, 13_000, "update the size claims in the documents below")
        modules = [path for path in sources if path.parent == REPO / "src"]
        self.assertEqual(len(modules), 14, "update the module count in the documents below")
        for name in ("README.md", "CONTRIBUTING.md", "docs/pitch.md"):
            with self.subTest(document=name):
                text = " ".join((REPO / name).read_text(encoding="utf-8").split())
                self.assertRegex(text, r"under 13,000 lines (of safe Rust )?across fourteen")

    def test_install_snippet_offers_the_branch_the_readme_describes(self):
        readme = (REPO / "README.md").read_text(encoding="utf-8")
        install = readme.partition("## Install from Git")[2].partition("\n## ")[0]
        first = install.partition("```toml\n")[2].partition("```")[0]
        self.assertIn('branch = "main"', first)
        self.assertNotIn("tag =", first)

    def test_documents_name_the_current_release(self):
        manifest = (REPO / "Cargo.toml").read_text(encoding="utf-8")
        version = re.search(r'^version = "(.+)"$', manifest, re.MULTILINE)[1]
        changelog = (REPO / "CHANGELOG.md").read_text(encoding="utf-8")
        tag = re.search(r"^## (V\d\S+)", changelog, re.MULTILINE)[1]
        # A tag pads its last number with zeros, which Cargo does not accept.
        self.assertEqual(".".join(str(int(number)) for number in tag[1:].split(".")), version)
        for name, stated in (
            ("README.md", f'tag = "{tag}"'),
            ("README.md", f"`{tag}` (Cargo `{version}`)"),
            ("CONTRIBUTING.md", f"release tag is `{tag}`"),
            ("SECURITY.md", f"supported release is `{tag}` (Cargo version `{version}`)"),
            ("dev/README.md", f"`{tag}` release uses Cargo version `{version}`"),
            ("docs/pitch.md", f"`{tag}` / Cargo `{version}`"),
        ):
            with self.subTest(document=name):
                self.assertIn(stated, " ".join((REPO / name).read_text(encoding="utf-8").split()))

    def test_unsafe_code_claims_name_both_bindings(self):
        guide = (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8")
        self.assertNotIn("the only `unsafe` code", " ".join(guide.split()))
        self.assertIn("`unsafe` code in `bindings/python/src`", " ".join(guide.split()))
        architecture = " ".join((REPO / "docs/architecture.md").read_text(encoding="utf-8").split())
        self.assertIn("target-independent upper bounds", architecture)


if __name__ == "__main__":
    unittest.main()
