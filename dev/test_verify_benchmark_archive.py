import gzip
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import verify_benchmark_archive
from verify_benchmark_archive import load_ledger, verify


def sha(data):
    return hashlib.sha256(data).hexdigest()


class BenchmarkArchiveTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.path = Path(work.name) / "trial.tar.gz"

    def write(self, ledger, receipts):
        with tarfile.open(self.path, "w:gz") as archive:
            for name, data in [("ledger.json", ledger), *receipts]:
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, BytesIO(data))
        return sha(ledger)

    def test_verifies_large_receipt_without_extracting_or_executing_it(self):
        content = b"# retained script\n" * 32000
        ledger = json.dumps({"scripts/runner.py": sha(content)}).encode()
        pin = self.write(ledger, [("scripts/runner.py", content)])
        self.assertEqual(verify(self.path, pin), 1)
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def test_prior_receipt_headers_are_released_during_verification(self):
        receipts = [(f"runs/{i}/result", str(i).encode()) for i in range(64)]
        ledger = json.dumps({name: sha(data) for name, data in receipts}).encode()
        pin = self.write(ledger, receipts)
        next_member = tarfile.TarFile.next

        # 1. Force full tarfile fallback by bypassing the fast header parser.
        peak = 0
        calls = 0

        def observe(reader):
            nonlocal peak, calls
            member = next_member(reader)
            calls += 1
            peak = max(peak, len(reader.members))
            return member

        with patch.object(verify_benchmark_archive, "_try_fast_header", return_value=False), \
                patch.object(tarfile.TarFile, "next", observe):
            self.assertEqual(verify(self.path, pin), len(receipts))
        self.assertGreaterEqual(calls, len(receipts))
        self.assertGreaterEqual(peak, 1)
        self.assertLessEqual(peak, 2)  # The ledger and the first receipt can overlap.

        # 2. Exercise natural tarfile fallback via a PAX global header (typeflag 'g').
        pax_path = self.path.with_name("pax-global.tar.gz")
        with tarfile.open(pax_path, "w:gz", format=tarfile.PAX_FORMAT, pax_headers={"comment": "global"}) as archive:
            for name, data in [("ledger.json", ledger), *receipts]:
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, BytesIO(data))
        peak = 0
        calls = 0
        with patch.object(tarfile.TarFile, "next", observe):
            self.assertEqual(verify(pax_path, pin), len(receipts))
        self.assertGreaterEqual(calls, len(receipts))
        self.assertGreaterEqual(peak, 1)
        self.assertLessEqual(peak, 2)

    def test_changes_omissions_and_duplicates_fail(self):
        content = b"original"
        ledger = json.dumps({"row": sha(content)}).encode()
        for receipts in [[], [("row", b"altered")], [("row", content)] * 2, [("extra", content)]]:
            with self.subTest(receipts=receipts):
                pin = self.write(ledger, receipts)
                with self.assertRaises(ValueError):
                    verify(self.path, pin)

    def test_cli_checks_gzip_completion_after_the_last_receipt(self):
        data = b"complete receipt"
        ledger = json.dumps({"row": sha(data)}).encode()
        pin = self.write(ledger, [("row", data)])
        original = self.path.read_bytes()
        tar = gzip.decompress(original)
        with tarfile.open(fileobj=BytesIO(tar), mode="r:") as archive:
            last = archive.getmember("row")
            payload_end = last.offset_data + last.size
        # A gzip member boundary can fall inside a tar member or its header.
        split = gzip.compress(tar[:513]) + gzip.compress(tar[513:])
        variants = {
            "original": (original, 0),
            "split": (split, 0),
            "missing trailer": (original[:-8], 1),
            "wrong CRC": (original[:-8] + bytes([original[-8] ^ 1]) + original[-7:], 1),
            "wrong size": (original[:-4] + bytes([original[-4] ^ 1]) + original[-3:], 1),
            "second member truncated": (split[:-4], 1),
            "short final member padding": (gzip.compress(tar[:payload_end + 1]), 1),
            "corrupt final member padding": (gzip.compress(tar[:payload_end] + b"x" + tar[payload_end + 1:]), 1),
            "nonzero data after tar padding": (gzip.compress(tar + b"unlisted data"), 1),
        }
        tool = Path(__file__).with_name("verify_benchmark_archive.py")
        for name, (payload, status) in variants.items():
            with self.subTest(name=name):
                self.path.write_bytes(payload)
                run = subprocess.run([sys.executable, "-B", str(tool), str(self.path), pin], capture_output=True)
                self.assertEqual(run.returncode, status, run.stderr)
                if status:
                    self.assertEqual(run.stdout, b"")
                    self.assertIn(b"Archive verification failed", run.stderr)
                else:
                    expected_stdout = f"Verified 1 archived receipts{os.linesep}".encode("ascii")
                    self.assertEqual(run.stdout, expected_stdout)
                    self.assertEqual(run.stderr, b"")

    def test_loads_pinned_ledger_from_loose_file_or_first_archive_member(self):
        entries = {"row": sha(b"original")}
        ledger = json.dumps(entries).encode()
        pin = self.write(ledger, [("row", b"changed")])
        loose = self.path.with_suffix(".json")
        loose.write_bytes(ledger)
        tar = gzip.decompress(self.path.read_bytes())
        split = self.path.with_name("split.tar.gz")
        split.write_bytes(gzip.compress(tar[:513]) + gzip.compress(tar[513:]))
        for source in (loose, self.path, split):
            with self.subTest(source=source):
                self.assertEqual(load_ledger(source, pin), entries)
                with self.assertRaisesRegex(ValueError, "Ledger differs"):
                    load_ledger(source, sha(b"another ledger"))
        with self.assertRaisesRegex(ValueError, "Changed receipt"):
            verify(self.path, pin)

    def test_refuses_empty_and_ambiguous_ledgers_even_with_matching_pin(self):
        item = f'"row":"{sha(b"original")}"'.encode()
        for ledger in [b"{}", b"{" + item + b"," + item + b"}"]:
            with self.subTest(ledger=ledger):
                pin = self.write(ledger, [("row", b"original")])
                with self.assertRaises(ValueError):
                    verify(self.path, pin)

    def test_cli_fails_when_a_consistent_replacement_has_a_different_ledger(self):
        old = sha(json.dumps({"row": sha(b"old")}).encode())
        self.write(json.dumps({"row": sha(b"new")}).encode(), [("row", b"new")])
        tool = Path(__file__).with_name("verify_benchmark_archive.py")
        run = subprocess.run([sys.executable, "-B", str(tool), str(self.path), old], capture_output=True)
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"Ledger differs", run.stderr)

    def test_verifies_pax_gnu_longname_and_sparse_fallback_formats(self):
        long_name = "deep/" + "/".join(f"segment_{i:02d}" for i in range(20)) + "/receipt.json"
        long_data = b"long receipt payload\n"
        long_ledger = json.dumps({long_name: sha(long_data)}).encode()
        for fmt in (tarfile.PAX_FORMAT, tarfile.GNU_FORMAT):
            with self.subTest(fmt=fmt):
                with tarfile.open(self.path, "w:gz", format=fmt) as archive:
                    for name, data in (("ledger.json", long_ledger), (long_name, long_data)):
                        member = tarfile.TarInfo(name)
                        member.size = len(data)
                        archive.addfile(member, BytesIO(data))
                self.assertEqual(verify(self.path, sha(long_ledger)), 1)

        # Sparse PAX member followed by an ordinary regular receipt exercises the tarfile fallback.
        sparse_logical = b"A" * 512 + b"\x00" * 4096 + b"B" * 200
        follow_data = b"after sparse\n"
        sparse_ledger = json.dumps({"sparse.bin": sha(sparse_logical), "after.txt": sha(follow_data)}).encode()
        stored = sparse_logical[:512] + sparse_logical[4608:]
        with tarfile.open(self.path, "w:gz", format=tarfile.PAX_FORMAT) as archive:
            for name, data, pax in (
                ("ledger.json", sparse_ledger, None),
                ("sparse.bin", stored, {
                    "GNU.sparse.name": "sparse.bin",
                    "GNU.sparse.size": str(len(sparse_logical)),
                    "GNU.sparse.map": f"0,512,4608,{len(sparse_logical) - 4608}",
                }),
                ("after.txt", follow_data, None),
            ):
                member = tarfile.TarInfo(name)
                member.size = len(data)
                if pax:
                    member.pax_headers = pax
                archive.addfile(member, BytesIO(data))
        self.assertEqual(verify(self.path, sha(sparse_ledger)), 2)

    def test_rejects_links_traversal_bad_checksums_and_trailing_gzip_garbage(self):
        data = b"payload"
        ledger = json.dumps({"a": sha(data), "b": sha(data)}).encode()
        pin = sha(ledger)
        for kind, ttype, target in (("symlink", tarfile.SYMTYPE, "a"), ("hardlink", tarfile.LNKTYPE, "a"), ("dir", tarfile.DIRTYPE, "")):
            with self.subTest(kind=kind):
                with tarfile.open(self.path, "w:gz") as archive:
                    for name, body in (("ledger.json", ledger), ("a", data)):
                        m = tarfile.TarInfo(name)
                        m.size = len(body)
                        archive.addfile(m, BytesIO(body))
                    bad = tarfile.TarInfo("b")
                    bad.type = ttype
                    bad.linkname = target
                    archive.addfile(bad)
                with self.assertRaises(ValueError):
                    verify(self.path, pin)

        for bad_path in ("../escape", "/abs/path", "a//b", "./a", "a/", "ledger.json"):
            with self.subTest(bad_path=bad_path):
                bad_ledger = json.dumps({bad_path: sha(data)}).encode()
                self.write(bad_ledger, [("a", data)])
                with self.assertRaises(ValueError):
                    verify(self.path, sha(bad_ledger))

        single_ledger = json.dumps({"row": sha(data)}).encode()
        single_pin = self.write(single_ledger, [("row", data)])
        original_gz = self.path.read_bytes()
        original_tar = gzip.decompress(original_gz)

        # Valid concatenated gzip members with empty members and inter-member NUL padding.
        padded_split = (
            gzip.compress(b"") + gzip.compress(original_tar[:513]) + b"\x00" * 16
            + gzip.compress(original_tar[513:]) + b"\x00" * 32
        )
        self.path.write_bytes(padded_split)
        self.assertEqual(verify(self.path, single_pin), 1)

        # Corrupt tar header checksum and trailing non-NUL gzip garbage must fail cleanly.
        corrupt_tar = bytearray(original_tar)
        corrupt_tar[10] ^= 0xFF
        tool = Path(__file__).with_name("verify_benchmark_archive.py")
        for label, payload in (
            ("corrupt_header_checksum", gzip.compress(bytes(corrupt_tar))),
            ("trailing_gzip_garbage", original_gz + b"\x00\x00garbage"),
            ("trailing_truncated_member", original_gz + b"\x00\x1f"),
            ("leading_nul_non_gzip", b"\x00" * 32 + original_gz),
        ):
            with self.subTest(label=label):
                self.path.write_bytes(payload)
                run = subprocess.run([sys.executable, "-B", str(tool), str(self.path), single_pin], capture_output=True)
                self.assertEqual(run.returncode, 1)
                self.assertEqual(run.stdout, b"")
                self.assertIn(b"Archive verification failed", run.stderr)

    def test_pax_padding_empty_receipts_global_header_and_final_sparse_member(self):
        # Empty (0-byte) receipts verify identically across USTAR, PAX, and PAX global-header archives.
        empty_ledger = json.dumps({"empty.txt": sha(b"")}).encode()
        empty_pin = sha(empty_ledger)
        for fmt, global_pax in ((tarfile.USTAR_FORMAT, {}), (tarfile.PAX_FORMAT, {}), (tarfile.PAX_FORMAT, {"comment": "g"})):
            with self.subTest(fmt=fmt, global_pax=global_pax):
                with tarfile.open(self.path, "w:gz", format=fmt, pax_headers=global_pax) as archive:
                    for name, body in (("ledger.json", empty_ledger), ("empty.txt", b"")):
                        m = tarfile.TarInfo(name)
                        m.size = len(body)
                        archive.addfile(m, BytesIO(body))
                self.assertEqual(verify(self.path, empty_pin), 1)

        # Final sparse receipt with trailing hole verifies and rejects corrupt final-block padding.
        sparse_logical = b"A" * 100 + b"\x00" * 4096
        sparse_ledger = json.dumps({"final.bin": sha(sparse_logical)}).encode()
        sparse_pin = sha(sparse_ledger)
        with tarfile.open(self.path, "w:gz", format=tarfile.PAX_FORMAT) as archive:
            for name, body, pax in (
                ("ledger.json", sparse_ledger, None),
                ("final.bin", b"A" * 100, {
                    "GNU.sparse.name": "final.bin",
                    "GNU.sparse.size": str(len(sparse_logical)),
                    "GNU.sparse.map": "0,100",
                }),
            ):
                m = tarfile.TarInfo(name)
                m.size = len(body)
                if pax:
                    m.pax_headers = pax
                archive.addfile(m, BytesIO(body))
        self.assertEqual(verify(self.path, sparse_pin), 1)

        # Non-zero garbage immediately after pax_len in PAX header padding must fall back to tarfile and fail closed.
        long_name = "deep/" + "/".join(f"seg_{i:02d}" for i in range(18)) + "/item.json"
        payload = b"ok\n"
        pax_ledger = json.dumps({long_name: sha(payload)}).encode()
        pax_pin = sha(pax_ledger)
        with tarfile.open(self.path, "w:gz", format=tarfile.PAX_FORMAT) as archive:
            for name, body in (("ledger.json", pax_ledger), (long_name, payload)):
                m = tarfile.TarInfo(name)
                m.size = len(body)
                archive.addfile(m, BytesIO(body))
        raw_tar = bytearray(gzip.decompress(self.path.read_bytes()))
        # Ledger header (0..512) + ledger data block (512..1024) + PAX 'x' header (1024..1536) + PAX data (1536..2048).
        self.assertEqual(raw_tar[1024 + 156], ord("x"))
        pax_len = int(raw_tar[1024 + 124:1024 + 136].split(b"\0", 1)[0], 8)
        self.assertLess(pax_len, 512)
        raw_tar[1536 + pax_len] = ord("!")
        self.path.write_bytes(gzip.compress(bytes(raw_tar)))
        with self.assertRaises((ValueError, tarfile.TarError)):
            verify(self.path, pax_pin)


if __name__ == "__main__":
    unittest.main()
