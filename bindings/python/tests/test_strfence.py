"""Comprehensive unit tests for the strfence Python bindings."""

import array
import ast
import inspect
from pathlib import Path
import threading
import unittest

import strfence
import strfence.csv
import strfence.cstr
import strfence.hygiene
import strfence.json
import strfence.preview
import strfence.url
import strfence.utf16
import strfence.xml


CANARY = "CONFIDENTIAL_CANARY_9917"


class TestCoreTruncateAndChunk(unittest.TestCase):
    def test_truncate_str_and_buffers(self):
        for payload in (
            "café!",
            b"caf\xc3\xa9!",
            bytearray(b"caf\xc3\xa9!"),
            memoryview(b"00caf\xc3\xa9!99")[2:8],
            array.array("B", b"caf\xc3\xa9!"),
        ):
            res = strfence.truncate(payload, 4)
            self.assertEqual(res.text, "caf")
            self.assertEqual(res.end, 3)
            self.assertEqual(res.original_len, 6)
            self.assertTrue(res.was_truncated)
            self.assertEqual(res.dropped_bytes, 3)
            self.assertNotIn("caf", repr(res))

        fit = strfence.truncate("café!", 6)
        self.assertEqual(fit.text, "café!")
        self.assertEqual(fit.end, 6)
        self.assertFalse(fit.was_truncated)
        self.assertEqual(fit.dropped_bytes, 0)

        zero = strfence.truncate("café!", 0)
        self.assertEqual(zero.text, "")
        self.assertEqual(zero.end, 0)
        self.assertEqual(zero.original_len, 6)
        self.assertTrue(zero.was_truncated)

    def test_pep393_kinds_and_large_bytes(self):
        # UCS1 ASCII, UCS1 Latin-1, UCS2 BMP, UCS4 supplementary
        for text, cap, expected in [
            ("hello world", 5, "hello"),
            ("café", 4, "caf"),
            ("日本語", 5, "日"),
            ("a🦀b", 4, "a"),
            ("a🦀b", 5, "a🦀"),
        ]:
            self.assertEqual(strfence.truncate(text, cap).text, expected)

        # Large (> 4 KiB) immutable bytes exercises zero-copy borrow + lazy .text
        big = b"a" * 8192 + b"\xc3\xa9"
        res = strfence.truncate(big, 8193)
        self.assertEqual(res.end, 8192)
        self.assertEqual(res.dropped_bytes, 2)
        self.assertEqual(len(res.text), 8192)
        mv = res.slice(big)
        self.assertIsInstance(mv, memoryview)
        self.assertEqual(len(mv), 8192)

        full = strfence.truncate(big, len(big))
        self.assertFalse(full.was_truncated)
        self.assertEqual(full.text, big.decode("utf-8"))

    def test_truncate_for_suffix(self):
        fit = strfence.truncate_for_suffix("hello", 5, 3)
        self.assertEqual(fit.text, "hello")
        self.assertFalse(fit.was_truncated)

        cut = strfence.truncate_for_suffix(b"caf\xc3\xa9 world", 7, 3)
        self.assertEqual(cut.text, "caf")
        self.assertTrue(cut.was_truncated)
        self.assertLessEqual(cut.end + 3, 7)

        tiny = strfence.truncate_for_suffix("hello", 2, 10)
        self.assertEqual(tiny.text, "")
        self.assertTrue(tiny.was_truncated)

    def test_slice_zero_copy_and_mutation_snapshot(self):
        ba = bytearray(b"hello world")
        res = strfence.truncate(ba, 5)
        mv = res.slice(ba)
        self.assertIsInstance(mv, memoryview)
        self.assertEqual(bytes(mv), b"hello")

        # Zero-copy memoryview observes in-place buffer mutation,
        # while res.text preserves the snapshot captured at clamp time.
        ba[0] = ord("H")
        self.assertEqual(bytes(mv), b"Hello")
        self.assertEqual(res.text, "hello")
        mv.release()

        # Sliced memoryview round-trip
        outer = bytearray(b"__caf\xc3\xa9__")
        sub = memoryview(outer)[2:7]
        sres = strfence.truncate(sub, 4)
        self.assertEqual(sres.end, 3)
        self.assertEqual(bytes(sres.slice(sub)), b"caf")
        sub.release()

        with self.assertRaises(ValueError):
            res.slice(b"abc")
        with self.assertRaises(TypeError):
            res.slice("hello")

        zero_res = strfence.truncate(b"hello", 0)
        self.assertEqual(bytes(zero_res.slice(b"hello")), b"")

    def test_chunk_iterator_and_upfront_errors(self):
        self.assertEqual(list(strfence.chunk("", 4)), [])
        self.assertEqual(list(strfence.chunk(b"", 1)), [])
        self.assertEqual(list(strfence.chunk("café!", 4)), ["caf", "é!"])
        self.assertEqual(
            list(strfence.chunk(memoryview(b"xxGo\xf0\x9f\xa6\x80!yy")[2:9], 4)),
            ["Go", "🦀", "!"],
        )

        # Upfront ZeroLimitError (even on empty or invalid bytes)
        with self.assertRaises(strfence.ZeroLimitError):
            strfence.chunk("", 0)
        with self.assertRaises(strfence.ZeroLimitError):
            strfence.chunk(b"\xff", 0)

        # Upfront StrfenceUtf8Error before CharacterTooWideError
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            strfence.chunk(b"\xf0\x9f\xa6\x80\xff", 3)
        self.assertEqual(ctx.exception.valid_up_to, 4)
        self.assertEqual(ctx.exception.error_len, 1)

        # Upfront CharacterTooWideError before yielding anything
        with self.assertRaises(strfence.CharacterTooWideError) as ctx:
            strfence.chunk("Go🦀!", 3)
        self.assertEqual(ctx.exception.offset, 2)
        self.assertEqual(ctx.exception.required, 4)
        self.assertEqual(ctx.exception.limit, 3)
        self.assertNotIn("Go", str(ctx.exception))

        # Iterator snapshot isolation for mutable bytearray
        ba = bytearray(b"abcdef")
        it = strfence.chunk(ba, 2)
        self.assertIn("remaining_bytes=6", repr(it))
        self.assertNotIn("abcdef", repr(it))
        ba[:] = b"XXXXXX"
        self.assertEqual(list(it), ["ab", "cd", "ef"])


class TestValidationErrorsAndBuffers(unittest.TestCase):
    def test_lone_surrogates_rejected_without_leaking_payload(self):
        for bad in ("\ud800", f"{CANARY}\udfff", f"prefix\ud800{CANARY}"):
            with self.subTest(bad_len=len(bad)):
                with self.assertRaises(UnicodeEncodeError) as ctx:
                    strfence.truncate(bad, 4)
                exc = ctx.exception
                self.assertEqual(exc.object, "")
                self.assertNotIn(CANARY, str(exc))
                self.assertNotIn(CANARY, repr(exc))

        for fn in (
            lambda s: strfence.truncate_for_suffix(s, 4, 1),
            lambda s: strfence.chunk(s, 4),
            lambda s: strfence.preview.clamp_lines(s, 4),
            lambda s: strfence.preview.clamp_words(s, 4),
            lambda s: strfence.utf16.utf16_len(s),
            lambda s: strfence.json.clamp_json(s, 4),
            lambda s: strfence.csv.clamp_csv(s, 4),
            lambda s: strfence.url.clamp_url(s, 4),
            lambda s: strfence.xml.clamp_xml(s, 4),
            lambda s: strfence.cstr.clamp_until_nul(s, 4),
            lambda s: strfence.hygiene.contains_bidi_control(s),
        ):
            with self.assertRaises(UnicodeEncodeError):
                fn(f"{CANARY}\ud800")

    def test_utf8_error_valid_up_to_and_error_len_parity(self):
        cases = [
            (f"{CANARY}".encode() + b"\xfftail", len(CANARY), 1),
            (b"ok\xc3", 2, None),
            (b"ok\xc3 ", 2, 1),
            (b"\xed\xa0\x80", 0, 1),
            (b"\xf0\x9f\xa6", 0, None),
            (b"a" * 70_000 + b"\xff", 70_000, 1),
            (b"a" * 70_000 + b"\xf0\x9f", 70_000, None),
        ]
        for payload, exp_up_to, exp_len in cases:
            with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
                strfence.truncate(payload, 2)
            exc = ctx.exception
            self.assertIsInstance(exc, ValueError)
            self.assertEqual(exc.valid_up_to, exp_up_to)
            self.assertEqual(exc.error_len, exp_len)
            self.assertNotIn(CANARY, str(exc))
            self.assertNotIn(CANARY, repr(exc))

    def test_non_contiguous_and_invalid_buffers_rejected(self):
        non_contig = memoryview(b"abcdef")[::2]
        rev = memoryview(b"abcdef")[::-1]
        one_el_strided = memoryview(b"ab")[::2]
        empty_strided = memoryview(b"")[::2]
        two_d = memoryview(b"abcd").cast("B", shape=(2, 2))
        zero_d = memoryview(b"a").cast("B", shape=())
        int_view = array.array("i", [1, 2, 3])
        signed_view = memoryview(b"abcd").cast("b")

        for bad_buf in (
            non_contig,
            rev,
            one_el_strided,
            empty_strided,
            two_d,
            zero_d,
            int_view,
            signed_view,
        ):
            with self.subTest(bad_buf=repr(bad_buf)):
                with self.assertRaises(BufferError):
                    strfence.truncate(bad_buf, 2)

        released = memoryview(b"hello")
        released.release()
        with self.assertRaises(ValueError):
            strfence.truncate(released, 2)

        for wrong in (123, None, [1, 2]):
            with self.assertRaises(TypeError):
                strfence.truncate(wrong, 2)


class TestStreaming(unittest.TestCase):
    def test_utf8_stream_validator_arbitrary_splits(self):
        payload = "ok 🦀 café 日本語!".encode("utf-8")
        for split in (1, 2, 3, 5, 7):
            v = strfence.Utf8StreamValidator()
            for i in range(0, len(payload), split):
                v.push(memoryview(payload)[i : i + split])
            self.assertEqual(v.total_bytes, len(payload))
            self.assertEqual(v.finish(), len(payload))
            with self.assertRaises(strfence.StreamFinishedError):
                v.push(b"x")
            with self.assertRaises(strfence.StreamFinishedError):
                v.finish()

        # Split invalid sequence and verify fail-closed latching
        v = strfence.Utf8StreamValidator()
        v.push(b"abc")
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            v.push(b"de\xffgh")
        self.assertEqual(ctx.exception.valid_up_to, 5)
        self.assertEqual(ctx.exception.error_len, 1)
        self.assertEqual(v.total_bytes, 3)
        with self.assertRaises(strfence.StrfenceUtf8Error):
            v.push(b"more")
        with self.assertRaises(strfence.StrfenceUtf8Error):
            v.finish()

        # Incomplete EOF
        v2 = strfence.Utf8StreamValidator()
        v2.push(b"ok\xc3")
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx2:
            v2.finish()
        self.assertEqual(ctx2.exception.valid_up_to, 2)
        self.assertIsNone(ctx2.exception.error_len)
        with self.assertRaises(strfence.StrfenceUtf8Error):
            v2.finish()

    def test_stream_clamper(self):
        c = strfence.StreamClamper(4)
        c.push(b"caf")
        c.push("é world".encode("utf-8"))
        self.assertEqual(c.total_bytes, 11)
        res = c.finish()
        self.assertEqual(res.text, "caf")
        self.assertEqual(res.end, 3)
        self.assertEqual(res.original_len, 11)
        self.assertTrue(res.was_truncated)
        self.assertEqual(res.dropped_bytes, 8)
        self.assertNotIn("caf", repr(c))

        with self.assertRaises(strfence.StreamFinishedError):
            c.finish()

        # Rejects str input
        c2 = strfence.StreamClamper(4)
        with self.assertRaises(TypeError):
            c2.push("abc")

        # Zero capacity + split scalar right at cap boundary
        c0 = strfence.StreamClamper(0)
        c0.push(b"abc")
        r0 = c0.finish()
        self.assertEqual((r0.text, r0.end, r0.original_len, r0.was_truncated), ("", 0, 3, True))

        c_split = strfence.StreamClamper(4)
        c_split.push(b"caf\xc3")
        c_split.push(b"\xa9!")
        r_split = c_split.finish()
        self.assertEqual((r_split.text, r_split.end, r_split.original_len, r_split.dropped_bytes), ("caf", 3, 6, 3))

    def test_stream_chunker_splits_and_recover(self):
        with self.assertRaises(strfence.BufferTooSmallError) as small_ctx:
            strfence.StreamChunker(3)
        self.assertEqual(small_ctx.exception.provided, 3)

        payload = "café!🦀ok".encode("utf-8")
        for step in (1, 2, 3, 4, 7):
            sc = strfence.StreamChunker(4)
            out = []
            for i in range(0, len(payload), step):
                out.extend(sc.push(payload[i : i + step]))
            out.extend(sc.finish())
            self.assertEqual("".join(out), "café!🦀ok")
            self.assertTrue(all(len(p.encode("utf-8")) <= 4 for p in out))
            self.assertEqual(sc.total_bytes, len(payload))

        # Flush preserves partial scalar in carry buffer
        sc = strfence.StreamChunker(4)
        self.assertEqual(sc.push(b"ab\xc3"), [])
        self.assertEqual(sc.flush(), ["ab"])
        self.assertEqual(sc.push(b"\xa9!"), [])
        self.assertEqual(sc.finish(), ["é!"])
        with self.assertRaises(strfence.StreamFinishedError):
            sc.finish()

        # Error + one-time recover() matching strfence::stream::StreamChunker
        sc_err = strfence.StreamChunker(4)
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx:
            sc_err.push(b"abcdef\xff")
        self.assertEqual(ctx.exception.valid_up_to, 6)
        self.assertEqual(ctx.exception.error_len, 1)
        self.assertEqual(ctx.exception.chunks, ["abcd"])
        self.assertEqual(sc_err.recover(), "ef")
        self.assertIsNone(sc_err.recover())
        with self.assertRaises(strfence.StrfenceUtf8Error):
            sc_err.flush()

        # Incomplete EOF on finish allows one-time recover()
        sc_eof = strfence.StreamChunker(4)
        self.assertEqual(sc_eof.push(b"ef\xc3"), [])
        with self.assertRaises(strfence.StrfenceUtf8Error) as ctx_eof:
            sc_eof.finish()
        self.assertEqual(ctx_eof.exception.valid_up_to, 2)
        self.assertIsNone(ctx_eof.exception.error_len)
        self.assertEqual(sc_eof.recover(), "ef")
        self.assertIsNone(sc_eof.recover())

        # Empty pushes and recover() before failure / after finish
        sc_clean = strfence.StreamChunker(4)
        self.assertIsNone(sc_clean.recover())
        self.assertEqual(sc_clean.push(b""), [])
        self.assertEqual(sc_clean.flush(), [])
        self.assertEqual(sc_clean.push(b"\xf0\x9f"), [])
        self.assertEqual(sc_clean.flush(), [])
        self.assertEqual(sc_clean.push(b"\xa6\x80"), ["🦀"])
        self.assertEqual(sc_clean.finish(), [])
        self.assertIsNone(sc_clean.recover())


class TestPreviewAndUtf16(unittest.TestCase):
    def test_preview_lines_max_lines_and_words(self):
        self.assertEqual(
            strfence.preview.clamp_lines("alpha\r\nbeta\r\ngamma", 9).text, "alpha"
        )
        self.assertEqual(
            strfence.preview.clamp_lines(b"alpha\r\nbeta", 6).text, "alpha"
        )
        self.assertEqual(
            strfence.preview.clamp_lines_for_suffix("one\ntwo\nthree", 10, 4).text,
            "one",
        )
        self.assertFalse(
            strfence.preview.clamp_lines_for_suffix("one\ntwo", 7, 4).was_truncated
        )

        self.assertEqual(
            strfence.preview.clamp_max_lines("a\r\nb\r\nc", 2, 100).text, "a\r\nb"
        )
        self.assertEqual(
            strfence.preview.clamp_max_lines(b"alpha\nbeta\ngamma", 10, 8).text,
            "alpha",
        )

        self.assertEqual(
            strfence.preview.clamp_words("café latte espresso", 10).text, "café"
        )
        self.assertEqual(
            strfence.preview.clamp_words_for_suffix(b"hello world!", 10, 3).text,
            "hello",
        )

    def test_utf16(self):
        self.assertEqual(strfence.utf16.utf16_len("aé€🦀"), 5)
        self.assertEqual(strfence.utf16.utf16_len(b"a\xc3\xa9\xe2\x82\xac\xf0\x9f\xa6\x80"), 5)

        res = strfence.utf16.clamp_utf16("a🦀b", 2)
        self.assertEqual(res.text, "a")
        self.assertEqual(res.utf16_len, 1)
        self.assertEqual(res.end, 1)
        self.assertTrue(res.was_truncated)

        suf = strfence.utf16.clamp_utf16_for_suffix(b"a\xf0\x9f\xa6\x80bc", 3, 1)
        self.assertEqual(suf.text, "a")
        self.assertEqual(suf.utf16_len, 1)
        self.assertTrue(suf.was_truncated)


class TestWireBudgetsAndWriters(unittest.TestCase):
    def test_json(self):
        self.assertEqual(strfence.json.json_escaped_len('a"b\nc\x00'), 13)
        res = strfence.json.clamp_json(b"a\x00b", 6)
        self.assertEqual(res.text, "a")
        self.assertEqual(res.escaped_len, 1)
        self.assertTrue(res.was_truncated)

        suf = strfence.json.clamp_json_for_suffix('a"bc', 4, 3)
        self.assertEqual(suf.text, "a")
        self.assertEqual(suf.escaped_len, 1)

        dst = bytearray(6)
        w = strfence.json.write_json_into(dst, 'a"🦀')
        self.assertEqual(w.written_bytes, 3)
        self.assertEqual(w.raw_prefix_len, 2)
        self.assertTrue(w.was_truncated)
        self.assertEqual(bytes(w.slice(dst)), b'a\\"')

    def test_csv(self):
        self.assertFalse(strfence.csv.needs_csv_quoting("café 123"))
        self.assertTrue(strfence.csv.needs_csv_quoting(b"a,b"))
        self.assertEqual(strfence.csv.csv_field_len('a"b'), 6)

        res = strfence.csv.clamp_csv("a,b", 3)
        self.assertEqual(res.text, "a")
        self.assertEqual(res.encoded_len, 1)
        self.assertFalse(res.needs_quoting)

        suf = strfence.csv.clamp_csv_for_suffix(b"a,bcdef", 8, 3)
        self.assertEqual(suf.text, "a,b")
        self.assertEqual(suf.encoded_len, 5)
        self.assertTrue(suf.needs_quoting)

        dst = bytearray(5)
        w = strfence.csv.write_csv_into(dst, 'a"b')
        self.assertEqual(bytes(w.slice(dst)), b'"a"""')
        self.assertTrue(w.quoted)
        self.assertEqual(w.raw_prefix_len, 2)

    def test_url(self):
        self.assertEqual(strfence.url.percent_encoded_len("a é"), 10)
        res = strfence.url.clamp_url(b"a\xf0\x9f\xa6\x80", 12)
        self.assertEqual(res.text, "a")
        self.assertEqual(res.encoded_len, 1)

        suf = strfence.url.clamp_url_for_suffix("a bc", 5, 3)
        self.assertEqual(suf.text, "a")
        self.assertEqual(suf.encoded_len, 1)

        dst = bytearray(8)
        w = strfence.url.write_url_into(dst, "a é")
        self.assertEqual(bytes(w.slice(dst)), b"a%20")
        self.assertEqual(w.raw_prefix_len, 2)

    def test_xml(self):
        self.assertEqual(strfence.xml.xml_escaped_len("&<>\"'"), 24)
        res = strfence.xml.clamp_xml("a&b", 5)
        self.assertEqual(res.text, "a")
        self.assertEqual(res.escaped_len, 1)

        suf = strfence.xml.clamp_xml_for_suffix(b"a<bc", 6, 3)
        self.assertEqual(suf.text, "a")
        self.assertEqual(suf.escaped_len, 1)

        dst = bytearray(8)
        w = strfence.xml.write_xml_into(dst, "a&🦀")
        self.assertEqual(bytes(w.slice(dst)), b"a&amp;")
        self.assertEqual(w.raw_prefix_len, 2)

    def test_cstr(self):
        res = strfence.cstr.clamp_until_nul("café\x00tail", 16)
        self.assertEqual(res.text, "café")
        self.assertEqual(res.end, 5)
        self.assertTrue(res.was_truncated)

        dst = bytearray(b"\xaa" * 5)
        w = strfence.cstr.write_cstr_prefix(dst, "café")
        self.assertEqual(w.written_bytes, 3)
        self.assertTrue(w.nul_terminated)
        self.assertFalse(w.truncated_at_nul)
        self.assertEqual(bytes(dst[:4]), b"caf\x00")

        dst2 = bytearray(5)
        w2 = strfence.cstr.write_cstr_prefix(dst2, b"ab\x00cd")
        self.assertEqual(w2.written_bytes, 2)
        self.assertTrue(w2.truncated_at_nul)
        self.assertEqual(bytes(dst2[:3]), b"ab\x00")

        dst3 = bytearray(6)
        w3 = strfence.cstr.write_nul_sanitized(dst3, "a\x00bc", nul_terminate=True)
        self.assertEqual(w3.written_bytes, 5)
        self.assertTrue(w3.had_nul)
        self.assertTrue(w3.nul_terminated)
        self.assertEqual(bytes(w3.slice(dst3)), "a\ufffdb".encode("utf-8"))
        self.assertEqual(dst3[5], 0)

        dst4 = bytearray(5)
        w4 = strfence.cstr.write_nul_sanitized(dst4, "a\x00b", False)
        self.assertEqual(w4.written_bytes, 5)
        self.assertFalse(w4.nul_terminated)
        self.assertFalse(w4.was_truncated)
        self.assertEqual(bytes(dst4), "a\ufffdb".encode("utf-8"))

    def test_writer_overlapping_and_readonly_buffers(self):
        # Overlapping src and dst in the same bytearray
        buf = bytearray(b'a"b\x00\x00\x00')
        mv_src = memoryview(buf)[:3]
        w = strfence.json.write_json_into(buf, mv_src)
        self.assertEqual(bytes(w.slice(buf)), b'a\\"b')
        self.assertFalse(w.was_truncated)
        mv_src.release()

        # Self-aliasing truncation preserves original_len
        buf2 = bytearray(b'a"bcdef')
        w2 = strfence.json.write_json_into(memoryview(buf2)[:4], buf2)
        self.assertEqual(w2.original_len, 7)
        self.assertEqual(w2.written_bytes, 4)
        self.assertEqual(bytes(buf2[:4]), b'a\\"b')

        # Read-only destinations rejected cleanly
        with self.assertRaises(BufferError):
            strfence.json.write_json_into(b"1234", "a")
        with self.assertRaises(BufferError):
            strfence.cstr.write_cstr_prefix(memoryview(bytearray(4)).toreadonly(), "a")

        # 0-byte and 1-byte destination boundaries + invalid UTF-8 beyond dst len
        empty_dst = bytearray(0)
        self.assertFalse(strfence.cstr.write_cstr_prefix(empty_dst, "abc").nul_terminated)
        self.assertFalse(strfence.cstr.write_nul_sanitized(empty_dst, "abc", True).nul_terminated)
        self.assertEqual(strfence.json.write_json_into(empty_dst, "abc").written_bytes, 0)

        one_dst = bytearray(b"\x55")
        c1 = strfence.cstr.write_cstr_prefix(one_dst, "\x00abc")
        self.assertEqual((c1.written_bytes, c1.nul_terminated, c1.truncated_at_nul), (0, True, True))
        self.assertEqual(bytes(one_dst), b"\x00")

        for writer in (
            strfence.json.write_json_into,
            strfence.csv.write_csv_into,
            strfence.url.write_url_into,
            strfence.xml.write_xml_into,
            strfence.cstr.write_cstr_prefix,
            strfence.cstr.write_nul_sanitized,
        ):
            with self.assertRaises(strfence.StrfenceUtf8Error) as werr:
                writer(bytearray(4), b"abcd\xff")
            self.assertEqual((werr.exception.valid_up_to, werr.exception.error_len), (4, 1))


class TestHygiene(unittest.TestCase):
    def test_hygiene_checks(self):
        self.assertFalse(strfence.hygiene.contains_bidi_control("clean ascii\n"))
        self.assertIsNone(strfence.hygiene.first_bidi_control("clean ascii\n"))
        self.assertTrue(strfence.hygiene.contains_bidi_control("bad \u202etext"))
        self.assertEqual(
            strfence.hygiene.first_bidi_control(b"bad \xe2\x80\xaetext"),
            (4, "\u202e"),
        )

        self.assertFalse(
            strfence.hygiene.contains_unsafe_display_control("line 1\n\tline 2\r\n")
        )
        self.assertEqual(
            strfence.hygiene.first_unsafe_display_control("red \x1b[31m"),
            (4, "\x1b"),
        )

        self.assertFalse(strfence.hygiene.contains_line_separator_control("ok\n"))
        self.assertEqual(
            strfence.hygiene.first_line_separator_control("ok\u2028spoof"),
            (2, "\u2028"),
        )

        self.assertFalse(strfence.hygiene.contains_bare_cr("ok\r\nnext\n"))
        self.assertTrue(strfence.hygiene.contains_bare_cr("ok\rFAKE"))
        self.assertEqual(strfence.hygiene.first_bare_cr(b"double\r\r\n"), 6)


class TestReprPrivacyGilAndPyiParity(unittest.TestCase):
    def test_metadata_only_repr_across_all_types(self):
        dst = bytearray(32)
        objects = [
            strfence.truncate(CANARY, 12),
            strfence.json.clamp_json(CANARY, 12),
            strfence.csv.clamp_csv(f"{CANARY},x", 12),
            strfence.url.clamp_url(f"{CANARY} ", 12),
            strfence.xml.clamp_xml(f"{CANARY}&", 12),
            strfence.utf16.clamp_utf16(CANARY, 12),
            strfence.json.write_json_into(dst, CANARY),
            strfence.csv.write_csv_into(dst, CANARY),
            strfence.url.write_url_into(dst, CANARY),
            strfence.xml.write_xml_into(dst, CANARY),
            strfence.cstr.write_cstr_prefix(dst, CANARY),
            strfence.cstr.write_nul_sanitized(dst, CANARY),
            strfence.chunk(CANARY, 8),
        ]

        validator = strfence.Utf8StreamValidator()
        validator.push(CANARY.encode("utf-8"))
        clamper = strfence.StreamClamper(16)
        clamper.push(CANARY.encode("utf-8"))
        chunker = strfence.StreamChunker(8)
        chunker.push(CANARY.encode("utf-8"))
        objects.extend([validator, clamper, chunker, clamper.finish()])

        for obj in objects:
            r = repr(obj)
            self.assertNotIn(CANARY, r)
            self.assertNotIn("CONFIDENTIAL", r)

    def test_gil_released_during_large_buffer_validation(self):
        payload = b"a" * 2_000_000
        ticks = 0
        stop = threading.Event()

        def spinner():
            nonlocal ticks
            while not stop.is_set():
                ticks += 1

        t = threading.Thread(target=spinner)
        t.start()
        try:
            for _ in range(10):
                res = strfence.truncate(payload, 16)
                self.assertEqual(res.end, 16)
        finally:
            stop.set()
            t.join()
        self.assertGreater(ticks, 0)

    def test_pyi_stub_parity(self):
        pyi_path = Path(strfence.__file__).with_suffix(".pyi")
        tree = ast.parse(pyi_path.read_text(encoding="utf-8"))

        top_defs = {}
        for node in tree.body:
            if isinstance(node, (ast.FunctionDef, ast.ClassDef)):
                top_defs[node.name] = node
            elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
                top_defs[node.target.id] = node

        for name in strfence.__all__:
            self.assertIn(name, top_defs, f"missing {name} in __init__.pyi")

        for fname in ("truncate", "truncate_for_suffix", "chunk"):
            stub_args = [a.arg for a in top_defs[fname].args.args]
            rt_args = list(inspect.signature(getattr(strfence, fname)).parameters.keys())
            self.assertEqual(stub_args, rt_args, fname)

        for exc_name, base_cls in (
            ("StrfenceError", ValueError),
            ("StrfenceUtf8Error", strfence.StrfenceError),
            ("ChunkError", strfence.StrfenceError),
            ("ZeroLimitError", strfence.ChunkError),
            ("CharacterTooWideError", strfence.ChunkError),
            ("BufferTooSmallError", strfence.StrfenceError),
            ("StreamFinishedError", strfence.StrfenceError),
        ):
            self.assertTrue(issubclass(getattr(strfence, exc_name), base_cls), exc_name)

        submodules = (
            "preview",
            "utf16",
            "json",
            "csv",
            "url",
            "xml",
            "cstr",
            "hygiene",
        )
        for sub_name in submodules:
            sub_mod = getattr(strfence, sub_name)
            stub_cls = top_defs[sub_name]
            self.assertIsInstance(stub_cls, ast.ClassDef)
            stub_methods = {
                n.name: n
                for n in stub_cls.body
                if isinstance(n, ast.FunctionDef)
            }
            runtime_funcs = {
                k: v
                for k, v in vars(sub_mod).items()
                if not k.startswith("_")
            }
            self.assertEqual(set(stub_methods), set(runtime_funcs), sub_name)
            for fname, rfunc in runtime_funcs.items():
                stub_args = [a.arg for a in stub_methods[fname].args.args]
                rt_args = list(inspect.signature(rfunc).parameters.keys())
                self.assertEqual(stub_args, rt_args, f"{sub_name}.{fname}")

        for cls_name in (
            "ClampResult",
            "EscapedClampResult",
            "CsvClampResult",
            "UrlClampResult",
            "Utf16ClampResult",
            "EscapedWriteResult",
            "CsvWriteResult",
            "UrlWriteResult",
            "CStrWriteResult",
            "NulSanitizedWriteResult",
            "ChunkIterator",
            "Utf8StreamValidator",
            "StreamClamper",
            "StreamChunker",
        ):
            stub_cls = top_defs[cls_name]
            rt_cls = getattr(strfence, cls_name)
            stub_members = {
                n.name
                for n in stub_cls.body
                if isinstance(n, ast.FunctionDef) and n.name != "__init__"
            }
            rt_members = {
                k
                for k in vars(rt_cls)
                if not k.startswith("_") or k in ("__iter__", "__next__", "__repr__", "__eq__")
            }
            self.assertTrue(
                stub_members.issubset(rt_members),
                f"{cls_name}: stub members {stub_members - rt_members} missing at runtime",
            )


if __name__ == "__main__":
    unittest.main()
