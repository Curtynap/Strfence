"""Exercise privacy decisions with synthetic inputs and isolated Git objects."""

from contextlib import redirect_stderr, redirect_stdout
from io import BytesIO, StringIO
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import privacy


MARKER = "__strfence_" + "hygiene_sentinel__"
PERSONAL = "/" + "Users" + "/example/work"
OTHER = "https://github.com/Curtynap/" + "other-project"


class PrivacyTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name) / "source"
        self.root.mkdir()

    def check(self, status, *args):
        output = StringIO()
        with redirect_stderr(output), redirect_stdout(output):
            result = privacy.main(list(map(str, args)), root=self.root)
        text = output.getvalue()
        self.assertEqual(result, status, text)
        for private in (MARKER, PERSONAL, OTHER, str(self.root)):
            self.assertNotIn(private.lower(), text.lower())
        return text

    def test_spelling_and_personal_rules(self):
        for value in (
            MARKER.upper(), "strfence" + "sentinel-1",
            "contact: alice@" + "gmail.com", PERSONAL,
            "C:" + PERSONAL.replace("/", "\\"), "/" + "home" + "/example",
        ):
            self.assertIn("error", dict(privacy.rules(value)))
        for value in (
            "strfence::truncate_utf8", "https://github.com/Curtynap/Strfence.git",
            "https://github.com/mozilla/diversity", "test@example.com", "MIT OR Apache-2.0",
        ):
            self.assertEqual(list(privacy.rules(value)), [])
        for value in ("newTestMarker", "test_marker", "TEST-MARKER", "test marker", "Test.Marker"):
            self.assertIn("testmarker", privacy.spellings(value))

    def test_git_tree_is_independent_of_worktree_and_ignored_files(self):
        # Keep the synthetic index separate even if run from a Git hook.
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        with patch.dict(os.environ, env, clear=True):
            privacy.git(self.root, "init", "-q")
            (self.root / ".gitignore").write_text("/target/\n/.idea/\n", encoding="utf-8")
            tracked = self.root / "tracked"
            tracked.write_text("first\n" + MARKER, encoding="utf-8")
            privacy.git(self.root, "add", ".")
            tree = privacy.git(self.root, "write-tree").strip().decode()
            self.assertIn("'tracked':2", self.check(1))
            tracked.write_text("safe", encoding="utf-8")
            (self.root / "target").mkdir()
            (self.root / "target" / "cache").write_text(MARKER, encoding="utf-8")
            self.check(0)
            self.assertIn("Git tree 'tracked':2", self.check(1, "--rev", tree))

            settings = self.root / ".idea" / "workspace.xml"
            settings.parent.mkdir()
            settings.write_text(PERSONAL, encoding="utf-8")
            self.assertIn("warning: working copy", self.check(0))
            self.assertEqual(settings.read_text(encoding="utf-8"), PERSONAL)
            settings.write_text(MARKER, encoding="utf-8")
            self.assertIn("error: working copy", self.check(1))
            settings.unlink()

            (self.root / "untracked").write_bytes(b"\xff\n" + MARKER.encode())
            (self.root / "wide").write_bytes(MARKER.encode("utf-16"))
            (self.root / MARKER).mkdir()
            (self.root / MARKER / "clean.txt").touch()
            (self.root / (MARKER + ".rs")).touch()
            report = self.check(1)
            self.assertIn("'untracked':2", report)
            self.assertIn("'wide':1", report)
            self.assertEqual(report.count("(path): internal identifier"), 2)

    def test_suspicious_references_warn_without_disclosing_text(self):
        (self.root / "example.md").write_text(OTHER, encoding="utf-8")
        self.assertIn("warning: working copy 'example.md':1", self.check(0))

    def test_symlink_does_not_follow_external_text(self):
        external = self.root.parent / "external"
        external.write_text(MARKER, encoding="utf-8")
        try:
            (self.root / "alias").symlink_to("../external")
        except OSError as exc:
            if os.name != "nt" or getattr(exc, "winerror", None) != 1314:
                raise
            # Some Windows runners cannot create symlinks. Test a tar symlink instead.
            path = self.root / "links.tar"
            with tarfile.open(path, "w") as source:
                info = tarfile.TarInfo("alias")
                info.type = tarfile.SYMTYPE
                info.linkname = "../external"
                source.addfile(info)
            self.check(0, "--archive", path)
        else:
            self.check(0)

    def test_check_every_archive_member_and_redact_paths_and_errors(self):
        members = {
            "package/README.md": MARKER.encode(),
            f"package/{MARKER}.md": b"safe",
            f"package/{MARKER}/text": MARKER.encode(),
            "package/.idea/settings": PERSONAL.encode(),
        }
        crate = self.root / "package.crate"
        with tarfile.open(crate, "w:gz") as source:
            for name, data in members.items():
                info = tarfile.TarInfo(name)
                info.size = len(data)
                source.addfile(info, BytesIO(data))
        zipped = self.root / "source.zip"
        with zipfile.ZipFile(zipped, "w") as source:
            for name, data in members.items():
                source.writestr(name, data)

        text = self.check(1, "--archive", crate, "--archive", zipped)
        for label in ("archive #1", "archive #2"):
            self.assertEqual(text.count("error: " + label), 5)
        self.assertEqual(text.count("(path): internal identifier"), 4)
        self.assertEqual(text.count("personal contact"), 2)
        self.assertIn("cannot check", self.check(1, "--archive", self.root / MARKER))
        self.assertIn("cannot check", self.check(1, "--rev", MARKER))


if __name__ == "__main__":
    unittest.main()
