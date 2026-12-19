"""Exercise privacy decisions with synthetic inputs and isolated Git objects."""

from contextlib import redirect_stderr, redirect_stdout
from io import BytesIO, StringIO
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

import privacy


MARKER = "__strfence_" + "hygiene_sentinel__"
PERSONAL = "/" + "Users" + "/example/work"
OTHER = "https://github.com/Curtynap/" + "other-project"
CUSTOM = "person@docs.invalid"


class PrivacyTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name) / "source"
        self.root.mkdir()
        # Keep synthetic objects, identities and private rules separate even
        # when invoked from an existing Git hook.
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.pop("STRFENCE_PRIVACY_TERMS", None)
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                   GIT_AUTHOR_NAME="Example", GIT_COMMITTER_NAME="Example",
                   GIT_AUTHOR_EMAIL="user@users.noreply.github.com", GIT_COMMITTER_EMAIL="test@example.com")
        clean = patch.dict(os.environ, env, clear=True)
        clean.start()
        self.addCleanup(clean.stop)

    def check(self, status, *args, stdin=b""):
        output = StringIO()
        with redirect_stderr(output), redirect_stdout(output), patch("sys.stdin", Mock(buffer=BytesIO(stdin))):
            result = privacy.main(list(map(str, args)), root=self.root)
        text = output.getvalue()
        self.assertEqual(result, status, text)
        for private in (MARKER, PERSONAL, OTHER, CUSTOM, str(self.root)):
            self.assertNotIn(private.lower(), text.lower())
        return text

    def git(self, *args):
        return privacy.git(self.root, *args).decode().strip()

    def commit(self, message="ordinary change"):
        self.git("add", ".")
        self.git("commit", "-qm", message, "--allow-empty")
        return self.git("rev-parse", "HEAD")

    def test_staged_bytes_and_names_do_not_depend_on_working_files(self):
        self.git("init", "-q")
        path = self.root / "safe"
        path.write_text(MARKER, encoding="utf-8")
        self.git("add", "safe")
        path.write_text("clean", encoding="utf-8")
        self.check(0)
        self.assertIn("Git index 'safe'", self.check(1, "--staged"))
        self.git("add", "safe")
        self.check(0, "--staged")
        self.git("mv", "safe", MARKER)
        self.assertIn("redacted entry", self.check(1, "--staged"))

    def test_history_includes_deleted_blobs_messages_renames_and_side_branches(self):
        self.git("init", "-q")
        (self.root / "clean").write_text("clean", encoding="utf-8")
        clean = self.commit()
        self.git("mv", "clean", MARKER)
        (self.root / "removed").write_text(MARKER, encoding="utf-8")
        self.commit("note " + MARKER)
        self.git("rm", "-q", "removed", MARKER)
        tip = self.commit()
        self.git("checkout", "-q", "--detach", clean)
        self.check(0, "--rev", tip)
        report = self.check(1, "--history")
        for label in ("blob ", "tree ", "commit "):
            self.assertIn(label, report)

    def test_nested_tags_and_ref_names_are_scanned_and_redacted(self):
        self.git("init", "-q")
        self.commit("Co-authored-by: Example <" + CUSTOM + ">")
        self.check(0, "--history")
        self.git("branch", MARKER)
        self.assertIn("reference", self.check(1, "--history"))
        self.git("branch", "-D", MARKER)
        self.git("tag", "-a", "inner", "-m", MARKER)
        self.git("tag", "-a", "outer", "-m", "ok", "inner")
        self.git("tag", "-d", "inner")
        self.assertIn("tag ", self.check(1, "--history"))

    def test_no_personal_author_committer_or_tagger_on_any_domain(self):
        self.git("init", "-q")
        self.commit()
        self.check(0, "--history")
        with patch.dict(os.environ, GIT_AUTHOR_EMAIL=CUSTOM):
            self.commit()
        self.assertEqual(self.check(1, "--history").count("personal contact"), 1)
        with patch.dict(os.environ, GIT_COMMITTER_EMAIL=CUSTOM):
            self.commit()
            self.git("tag", "-a", "release", "-m", "ordinary tag")
        report = self.check(1, "--history")
        self.assertEqual(report.count("personal contact"), 3)
        self.assertIn("tag ", report)

    def test_pre_push_checks_each_destination_and_ancestry_and_allows_removal(self):
        self.git("init", "-q")
        clean = self.commit()
        self.commit(MARKER)
        tip = self.commit()
        zeros = "0" * len(tip)
        first = f"HEAD {clean} refs/heads/one {zeros}\n"
        self.check(0, "--pre-push", stdin=first.encode())
        second = f"HEAD {tip} refs/heads/two {clean}\n"
        self.assertIn("commit ", self.check(1, "--pre-push", stdin=(first + second).encode()))
        bad_dst = f"HEAD {clean} refs/heads/{MARKER} {zeros}\n"
        self.assertIn("push reference", self.check(1, "--pre-push", stdin=bad_dst.encode()))
        deletion = f"(delete) {zeros} refs/heads/{MARKER} {tip}\n"
        self.check(0, "--pre-push", stdin=deletion.encode())
        self.assertIn("cannot check", self.check(1, "--pre-push", stdin=MARKER.encode()))

    def test_detached_merge_bot_identities_and_pushes_by_object_id(self):
        self.git("init", "-q")
        base = self.commit()
        self.git("checkout", "-q", "--detach")
        with patch.dict(os.environ,
                        GIT_AUTHOR_EMAIL="41898282+github-actions[bot]@users.noreply.github.com",
                        GIT_COMMITTER_EMAIL="noreply@github.com"):
            bot = self.commit()
            merge = self.git("commit-tree", "HEAD^{tree}", "-p", base, "-p", bot, "-m", "Merge")
            self.git("checkout", "-q", "--detach", merge)
            self.check(0, "--history")
            self.check(0, "--pre-push", stdin=f"{merge} {merge} refs/heads/topic {base}\n".encode())
            self.commit(MARKER)
            tip = self.commit()
            self.assertIn("commit ", self.check(1, "--history"))
            update = f"{tip} {tip} refs/heads/topic {merge}\n".encode()
            self.assertIn("commit ", self.check(1, "--pre-push", stdin=update))

    def test_bare_mirror_does_not_exempt_the_local_tool_namespace(self):
        self.git("init", "-q")
        self.commit()
        self.git("branch", MARKER + "/clean")
        mirror = self.root.parent / "mirror.git"
        self.git("clone", "--mirror", "--quiet", ".", str(mirror))
        with patch.object(privacy, "LOCAL_TOOL_DIGEST", privacy.digest(MARKER.encode())):
            self.check(0, "--history")
            self.assertIn("reference", self.check(1, "--repository", mirror, "--history"))

    def test_only_exact_local_namespace_exempt_and_shallow_history_rejected(self):
        self.git("init", "-q")
        tip = self.commit()
        namespace = b"localtool"
        with patch.object(privacy, "LOCAL_TOOL_DIGEST", privacy.digest(namespace)):
            prefix = b"refs/heads/" + namespace + b"/"
            name = prefix + MARKER.encode()
            self.assertEqual(privacy.ref_name(name, True), b"refs/heads/" + MARKER.encode())
            for ref in (name.upper(), name.replace(b"heads", b"tags"), b"refs/heads/more/" + name):
                self.assertEqual(privacy.ref_name(ref, True), ref)
            self.assertEqual(privacy.ref_name(name, False), name)
        (self.root / ".git" / "shallow").write_bytes(tip.encode() + b"\n")
        self.assertIn("cannot check", self.check(1, "--history"))

    def test_standard_input_and_external_rules(self):
        self.check(1, "--stdin", stdin=("clean\n" + MARKER).encode())
        self.check(1, "--stdin", stdin=("clean\n" + MARKER).encode("utf-16"))
        terms = self.root.parent / "terms"
        terms.write_text("sampleLabel\n", encoding="utf-8")
        with patch.dict(os.environ, STRFENCE_PRIVACY_TERMS=str(terms)):
            result = self.check(1, "--stdin", stdin=b"sample_label")
            self.assertNotIn("sample_label", result)
            self.assertIn("internal identifier", result)
            self.check(0, "--stdin", stdin=b"safe")
            terms.unlink()
            self.check(1, "--stdin")
        terms = self.root / "terms"
        terms.write_text("sampleLabel\n", encoding="utf-8")
        with patch.dict(os.environ, STRFENCE_PRIVACY_TERMS=str(terms)):
            self.assertIn("cannot read", self.check(1, "--stdin"))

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
